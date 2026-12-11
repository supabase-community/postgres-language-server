use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::Behavior;
use pgls_catalog::TypeId;
use pgls_catalog::typing::Decision;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{
    AExprKind, CreateFunctionStmt, DefElem, PLpgSqlFunction, PLpgSqlGetdiagKind, PLpgSqlStmt,
    p_lpg_sql_datum, p_lpg_sql_stmt::Node,
};
use pgls_query::{NodeEnum, NodeRef, QualifiedName};
use pgls_resolve::{Reference, ResolveParams, contains_volatile_functions};
use pgls_text_size::{TextRange, TextSize};
use pgls_walk::AnalysableStatement;

declare_lint_rule! {
    /// A PL/pgSQL function that could be declared `STABLE` or `IMMUTABLE`.
    ///
    /// Functions are `VOLATILE` unless they declare otherwise, and Postgres calls a `VOLATILE`
    /// function for every row and never in an index scan. A function that only reads, and calls
    /// no volatile function, can be declared `STABLE`: then Postgres can call it once for an
    /// index scan, like in `where created_at > last_import()`, and its queries share one snapshot
    /// ([Function Volatility Categories](https://www.postgresql.org/docs/current/xfunc-volatility.html)).
    /// A function that reads no table and only calls `IMMUTABLE` functions and operators can be
    /// declared `IMMUTABLE`: then Postgres computes a call with constant arguments once, while
    /// planning, and it can be used in an index expression.
    ///
    /// The rule reports a `VOLATILE` function when every query and expression of its body only
    /// calls functions and operators that aren't volatile, as the database has them, and only
    /// reads tables. It reports nothing when the function runs dynamic SQL, writes, raises a
    /// notice, reads `PG_CONTEXT`, calls a procedure, reads a view, or calls a function whose
    /// volatility isn't certain, and nothing for procedures and functions that return `void` or
    /// a trigger. It reports a `VOLATILE` or `STABLE` function as one that could be `IMMUTABLE`
    /// only when its body reads no table, every function and operator it calls is certain and
    /// `IMMUTABLE`, it casts only literals, and no value of it has a type that Postgres may
    /// convert with a function that isn't `IMMUTABLE`, like `timestamptz`, `date` or `regclass`.
    ///
    /// The volatility is the one the file leaves the function with, like for
    /// `noWriteInStableFunction`: a later `ALTER FUNCTION` changes it, and a later
    /// `CREATE OR REPLACE` replaces the function, so only that statement is checked.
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
        if create.is_procedure || Self::returns_nothing(create) {
            return Vec::new();
        }
        // A later `ALTER FUNCTION` changes the volatility; a later `CREATE OR REPLACE` replaces
        // it.
        let Some(later) = ctx.later_function_actions(create) else {
            return Vec::new();
        };
        let declared = Behavior::of_function(create, &later);
        if declared == Behavior::Immutable {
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
        // that run on each. One of them that wasn't found or doesn't parse is unknown. The
        // arguments of a cursor are one statement each.
        let body: Vec<_> = plpgsql
            .body_statements()
            .iter()
            .filter(|stmt| stmt.is_plpgsql())
            .collect();
        let arguments: usize = function
            .statements()
            .filter_map(|stmt| Some(function.cursor_parameters(stmt)?.len().saturating_sub(1)))
            .sum();
        if body.len() != function.expressions().count() + arguments {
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
        let immutable = Self::could_be_immutable(ctx, function, &body);
        if declared == Behavior::Stable && !immutable {
            return Vec::new();
        }

        let function_name = QualifiedName::of(&create.funcname)
            .map(|name| name.name)
            .unwrap_or_default();
        // Where the volatility is declared or would be, which costs no scan of the body.
        let span = Self::option_keyword_range(create, ctx.sql(), "volatility", declared.keyword())
            .or_else(|| Self::option_keyword_range(create, ctx.sql(), "language", "language"))
            .or_else(|| plpgsql.body_range());
        let diagnostic = if immutable {
            LinterDiagnostic::new(
                rule_category!(),
                span,
                markup! {
                    <Emphasis>{function_name}</Emphasis>" reads no table and only calls IMMUTABLE functions, so it could be IMMUTABLE."
                },
            )
            .detail(
                None,
                "Postgres computes a call of an IMMUTABLE function with constant arguments once, while planning, and accepts it in index expressions.",
            )
            .note(
                "Declare it IMMUTABLE if its result only depends on its arguments, and check the functions that call it too.",
            )
        } else {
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
            )
        };
        vec![diagnostic]
    }
}

impl PreferLowerVolatility {
    /// Whether the function could be `IMMUTABLE`, like [`contain_mutable_functions`] on each
    /// query of its body: every function and operator that `body`, the queries and expressions
    /// of `function`, calls is certain and `IMMUTABLE`, and passes every argument (a default may
    /// call anything). It reads no table, casts only literals, and no value of it, its
    /// variables, its result and the parameters and results of what it calls, has a type that
    /// Postgres may convert with a function that isn't `IMMUTABLE` ([`TypeId::may_cast_mutably`]).
    /// Expressions that aren't modelled, like `CURRENT_DATE`, a subquery compared with an
    /// operator or `CASE x WHEN`, make it unknown, and the answer `false`.
    ///
    /// Cost: a resolution of each query of the body.
    ///
    /// [`contain_mutable_functions`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/optimizer/util/clauses.c#L370
    fn could_be_immutable(
        ctx: &LinterRuleContext<Self>,
        function: &PLpgSqlFunction,
        body: &[&AnalysableStatement],
    ) -> bool {
        // The types of the variables and the result, which assignments and `RETURN` convert to.
        let builtin = |oid: u32| TypeId::Snapshot(i64::from(oid));
        let datum_types_are_immutable = function.datums.iter().all(|datum| match &datum.node {
            Some(p_lpg_sql_datum::Node::Var(var)) => var
                .datatype
                .as_ref()
                .is_some_and(|datatype| !builtin(datatype.typoid).may_cast_mutably()),
            // Records and rows convert their fields to the types of their targets.
            Some(p_lpg_sql_datum::Node::Rec(_) | p_lpg_sql_datum::Node::Row(_)) => false,
            _ => true,
        });
        if !datum_types_are_immutable || builtin(function.fn_rettype).may_cast_mutably() {
            return false;
        }
        let search_path = ctx.session().search_path();
        fn immutable_types<'t>(mut types: impl Iterator<Item = Option<&'t TypeId>>) -> bool {
            types.all(|ty| ty.is_some_and(|ty| !ty.may_cast_mutably()))
        }
        body.iter().all(|stmt| {
            let root = &*stmt.root;
            if let NodeEnum::SelectStmt(select) = root
                && select.is_plpgsql_check_pragma(true)
            {
                return true;
            }
            let resolution = pgls_resolve::resolve(ResolveParams {
                stmt: root,
                catalog: ctx.catalog(),
                search_path,
                function: stmt.function.as_ref(),
                // Trigger functions return nothing, so they aren't checked.
                transition_tables: None,
                sql: stmt.sql.as_deref(),
                collect_references: true,
                collect_lookups: false,
            });
            let reference_at = |location: i32| {
                resolution.references.iter().find(|reference| match reference {
                    Reference::Function { location: at, .. }
                    | Reference::Operator { location: at, .. } => *at == location,
                    _ => false,
                })
            };
            root.iter().all(|node| match node {
                NodeRef::FuncCall(call) => match reference_at(call.location) {
                    Some(Reference::Function { function, .. }) => {
                        let arguments = call.args.len();
                        let passes_all_arguments = match function.max_args {
                            Some(max) => arguments == max,
                            None => false,
                        };
                        function.volatility == Some(Behavior::Immutable)
                            && passes_all_arguments
                            && !call.func_variadic
                            && function.signature.as_ref().is_some_and(|signature| {
                                immutable_types(
                                    signature
                                        .arguments
                                        .iter()
                                        .map(|argument| argument.ty.as_ref())
                                        .chain([signature.return_type.as_ref()]),
                                )
                            })
                    }
                    _ => false,
                },
                // `BETWEEN` applies two operators, and only the first has a reference.
                NodeRef::AExpr(expr) => {
                    expr.kind() == AExprKind::AexprOp
                        && matches!(
                            reference_at(expr.location),
                            Some(Reference::Operator { operator, .. })
                                if operator.volatility == Some(Behavior::Immutable)
                                    && immutable_types(
                                        operator
                                            .left
                                            .iter()
                                            .chain(&operator.right)
                                            .map(Some)
                                            .chain([operator.result.as_ref()])
                                    )
                        )
                }
                // Postgres converts a literal while parsing, with the input function of the type,
                // which isn't `IMMUTABLE` for the types that may cast mutably, like `date`.
                NodeRef::TypeCast(cast) => {
                    matches!(
                        cast.arg.as_deref().and_then(|arg| arg.node.as_ref()),
                        Some(NodeEnum::AConst(_))
                    ) && cast.type_name.as_ref().is_some_and(|type_name| {
                        resolution.references.iter().any(|reference| {
                            matches!(
                                reference,
                                Reference::Type { location, type_info, .. }
                                    if *location == type_name.location
                                        && type_info.id.as_ref().is_some_and(|id| !id.may_cast_mutably())
                            )
                        })
                    })
                }
                NodeRef::SelectStmt(select) => {
                    select.from_clause.is_empty()
                        && select.locking_clause.is_empty()
                        && select.into_clause.is_none()
                        && select.with_clause.is_none()
                        && select.window_clause.is_empty()
                }
                NodeRef::SubLink(link) => link.oper_name.is_empty(),
                NodeRef::CaseExpr(case) => case.arg.is_none(),
                NodeRef::AConst(_)
                | NodeRef::ColumnRef(_)
                | NodeRef::ParamRef(_)
                | NodeRef::ResTarget(_)
                | NodeRef::BoolExpr(_)
                | NodeRef::NullTest(_)
                | NodeRef::BooleanTest(_)
                | NodeRef::CaseWhen(_)
                | NodeRef::AArrayExpr(_)
                | NodeRef::CoalesceExpr(_)
                | NodeRef::MinMaxExpr(_)
                | NodeRef::AIndirection(_)
                | NodeRef::AIndices(_)
                | NodeRef::AStar(_)
                | NodeRef::String(_)
                | NodeRef::List(_)
                | NodeRef::Integer(_)
                | NodeRef::TypeName(_) => true,
                _ => false,
            })
        })
    }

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
