use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{ResTarget, p_lpg_sql_datum, p_lpg_sql_stmt};
use pgls_query::{NodeRef, QualifiedName};

declare_lint_rule! {
    /// `SELECT expr INTO variable` without a `FROM` in a PL/pgSQL function or `DO` block, where an assignment `variable := expr` does the same.
    ///
    /// PL/pgSQL runs a `SELECT ... INTO` as a query through SPI, while it evaluates the value of
    /// a simple assignment directly ([`exec_eval_simple_expr`]), which is much faster. The rule
    /// reports a `SELECT` of a single expression without any clause into a single variable.
    ///
    /// Unlike `SELECT ... INTO`, an assignment doesn't set `FOUND` and `ROW_COUNT`: keep the
    /// `SELECT` where the code after it reads them. Expressions that call a function that returns a
    /// set, like `unnest`, are not reported: the `SELECT` takes the first row, while an assignment
    /// fails if there are several. Without a database, the
    /// rule only knows this of the built-in functions.
    ///
    /// [`exec_eval_simple_expr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6019
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function twice(a int) returns int language plpgsql as $$
    /// declare result int;
    /// begin
    ///   select a * 2 into result;
    ///   return result;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function twice(a int) returns int language plpgsql as $$
    /// declare result int;
    /// begin
    ///   result := a * 2;
    ///   return result;
    /// end
    /// $$;
    /// ```
    ///
    pub PreferAssignment {
        version: "next",
        name: "preferAssignment",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("select-into-assign")],
    }
}

impl LinterRule for PreferAssignment {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            let Some(p_lpg_sql_stmt::Node::StmtExecsql(execsql)) = &stmt.node else {
                continue;
            };
            if !execsql.into {
                continue;
            }
            // PL/pgSQL collects the variables of an `INTO` list in a row, and assigns a record
            // as a whole.
            let target = usize::try_from(execsql.target_dno)
                .ok()
                .and_then(|dno| function.datums.get(dno));
            let Some(p_lpg_sql_datum::Node::Row(row)) =
                target.and_then(|datum| datum.node.as_ref())
            else {
                continue;
            };
            let [field] = row.fields.as_slice() else {
                continue;
            };
            let Some(select) = execsql.sqlstmt.as_ref().and_then(|expr| expr.select()) else {
                continue;
            };
            if select
                .single_expression()
                .is_none_or(|target| may_return_set(ctx, target))
            {
                continue;
            }
            let span = plpgsql.statement_range(index);
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! {
                        "This "<Emphasis>"SELECT INTO"</Emphasis>" runs a query to assign "<Emphasis>{field.name}</Emphasis>"."
                    },
                )
                .note(
                    "An assignment `variable := expression` evaluates the expression without a query, unless the code after it reads FOUND.",
                ),
            );
        }
        diagnostics
    }
}

/// The built-in functions that return a set and make sense in an expression of one value, for when
/// the catalog doesn't have them.
const SET_RETURNING_BUILTINS: &[&str] = &[
    "generate_series",
    "generate_subscripts",
    "json_array_elements",
    "json_array_elements_text",
    "json_each",
    "json_each_text",
    "json_object_keys",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "jsonb_each",
    "jsonb_each_text",
    "jsonb_object_keys",
    "jsonb_path_query",
    "jsonb_path_query_tz",
    "regexp_matches",
    "regexp_split_to_table",
    "string_to_table",
    "unnest",
];

/// Whether the expression calls a function with an overload that returns a set.
fn may_return_set(ctx: &LinterRuleContext<PreferAssignment>, target: &ResTarget) -> bool {
    let Some(value) = target.val.as_deref().and_then(|value| value.node.as_ref()) else {
        return false;
    };
    value.iter().any(|node| {
        let NodeRef::FuncCall(call) = node else {
            return false;
        };
        QualifiedName::of(&call.funcname).is_some_and(|name| {
            let is_builtin = name
                .builtin()
                .is_some_and(|name| SET_RETURNING_BUILTINS.contains(&name));
            is_builtin
                || ctx
                    .catalog()
                    .functions(name.schema, name.name, ctx.session().search_path())
                    .found()
                    .is_some_and(|overloads| overloads.iter().any(|function| function.returns_set))
        })
    })
}
