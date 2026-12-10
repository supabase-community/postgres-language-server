use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::Behavior;
use pgls_catalog::typing::Decision;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{
    CreateFunctionStmt, DefElem, PLpgSqlGetdiagKind, PLpgSqlStmt, p_lpg_sql_stmt::Node,
};
use pgls_query::{NodeEnum, QualifiedName};
use pgls_resolve::contains_volatile_functions;
use pgls_text_size::{TextRange, TextSize};

declare_lint_rule! {
    /// A `VOLATILE` PL/pgSQL function that could be declared `STABLE`.
    ///
    /// Functions are `VOLATILE` unless they declare otherwise, and Postgres calls a `VOLATILE`
    /// function for every row and never in an index scan. A function that only reads, and calls
    /// no volatile function, can be declared `STABLE`: then Postgres can call it once for an
    /// index scan, like in `where created_at > last_import()`, and its queries share one snapshot
    /// ([Function Volatility Categories](https://www.postgresql.org/docs/current/xfunc-volatility.html)).
    ///
    /// The rule reports a `VOLATILE` function when every query and expression of its body only
    /// calls functions and operators that aren't volatile, as the database has them, and only
    /// reads tables. It reports nothing when the function runs dynamic SQL, writes, raises a
    /// notice, reads `PG_CONTEXT`, calls a procedure, reads a view, or calls a function whose
    /// volatility isn't certain, and nothing for procedures and functions that return `void` or
    /// a trigger. It doesn't tell whether the function could be `IMMUTABLE`.
    ///
    /// A `STABLE` function sees the snapshot of the statement that calls it, not the changes
    /// that statement makes. Check that the callers don't rely on them before you change it.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table users (id int, name text);
    /// create function first_user_name() returns text language plpgsql as $$
    /// begin
    ///   return (select name from users order by id limit 1);
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table users (id int, name text);
    /// create function first_user_name() returns text stable language plpgsql as $$
    /// begin
    ///   return (select name from users order by id limit 1);
    /// end
    /// $$;
    /// ```
    ///
    pub PreferLowerVolatility {
        version: "next",
        name: "preferLowerVolatility",
        severity: Severity::Information,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("volatility-too-high")],
    }
}

impl LinterRule for PreferLowerVolatility {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        // `DO` blocks and procedures have no volatility.
        let NodeEnum::CreateFunctionStmt(create) = ctx.stmt() else {
            return Vec::new();
        };
        if create.is_procedure
            || Behavior::of_options(&create.options).is_some_and(|v| v != Behavior::Volatile)
            || Self::returns_nothing(create)
        {
            return Vec::new();
        }
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        if !function.statements().all(Self::is_stable_statement) {
            return Vec::new();
        }
        // The queries and expressions of the body, as the analyser parsed them for the rules
        // that run on each. One of them that wasn't found or doesn't parse is unknown.
        let body: Vec<_> = plpgsql
            .body_statements()
            .iter()
            .filter(|stmt| stmt.is_plpgsql())
            .collect();
        if body.len() != function.expressions().count() {
            return Vec::new();
        }
        let search_path = ctx.session().search_path();
        let is_stable = body.iter().all(|stmt| match &*stmt.root {
            // plpgsql_check's pragmas change nothing.
            NodeEnum::SelectStmt(select) if select.is_plpgsql_check_pragma(true) => true,
            root => {
                contains_volatile_functions(root, ctx.catalog(), search_path)
                    == Decision::Known(false)
            }
        });
        if !is_stable {
            return Vec::new();
        }

        let function_name = QualifiedName::of(&create.funcname)
            .map(|name| name.name)
            .unwrap_or_default();
        // Where the volatility is declared or would be, which costs no scan of the body.
        let span = Self::option_keyword_range(create, ctx.sql(), "volatility", "volatile")
            .or_else(|| Self::option_keyword_range(create, ctx.sql(), "language", "language"))
            .or_else(|| plpgsql.body_range());
        vec![
            LinterDiagnostic::new(
                rule_category!(),
                span,
                markup! {
                    <Emphasis>{function_name}</Emphasis>" only reads the database and calls nothing volatile, so it could be STABLE."
                },
            )
            .detail(
                None,
                "Postgres calls a VOLATILE function for every row, and never to compute the value of an index scan.",
            )
            .note(
                "Declare it STABLE if its callers don't need it to see the changes of the statement that calls it, and check the functions that call it too.",
            ),
        ]
    }
}

impl PreferLowerVolatility {
    /// Whether the function returns `void` or is a trigger function, whose volatility doesn't
    /// matter.
    fn returns_nothing(create: &CreateFunctionStmt) -> bool {
        create
            .return_type
            .as_ref()
            .and_then(QualifiedName::of_type_name)
            .and_then(QualifiedName::builtin)
            .is_some_and(|name| matches!(name, "void" | "trigger" | "event_trigger"))
    }

    /// Whether the statement itself, without its expressions, could run in a `STABLE` function:
    /// not dynamic SQL, transaction control, a procedure call, a notice or a read of the call
    /// stack.
    fn is_stable_statement(stmt: &PLpgSqlStmt) -> bool {
        if stmt.dynamic_query().is_some() {
            return false;
        }
        match &stmt.node {
            Some(Node::StmtRaise(raise)) => raise.raises_error(),
            // `GET DIAGNOSTICS ... = PG_CONTEXT` reads the call stack, which plpgsql_check counts
            // as volatile.
            Some(Node::StmtGetdiag(getdiag)) => {
                getdiag.is_stacked
                    || getdiag
                        .diag_items
                        .iter()
                        .all(|item| item.kind() != PLpgSqlGetdiagKind::PlpgsqlGetdiagContext)
            }
            Some(Node::StmtCommit(_) | Node::StmtRollback(_) | Node::StmtCall(_)) => false,
            _ => true,
        }
    }

    /// Where the keyword of the option `name` of the function is, like the `VOLATILE` of
    /// `volatility` or the `LANGUAGE` of `language`, if the function has the option and the
    /// keyword is at its location.
    fn option_keyword_range(
        create: &CreateFunctionStmt,
        sql: Option<&str>,
        name: &str,
        keyword: &str,
    ) -> Option<TextRange> {
        let option = DefElem::find(&create.options, name)?;
        let start = TextSize::from(u32::try_from(option.location).ok()?);
        let range = TextRange::at(start, TextSize::of(keyword));
        sql?.get(std::ops::Range::<usize>::from(range))?
            .eq_ignore_ascii_case(keyword)
            .then_some(range)
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts_with_bodies("performance", "preferLowerVolatility", sql)
    }

    /// The finding is where the function declares its volatility, or where it would.
    #[test]
    fn points_at_the_volatility_or_the_language() {
        assert_eq!(
            spans(
                "create function one() returns int Volatile language plpgsql as $$
                begin return 1; end $$"
            ),
            ["Volatile"]
        );
        assert_eq!(
            spans("create function one() returns int LANGUAGE plpgsql as 'begin return 1; end'"),
            ["LANGUAGE"]
        );
    }
}
