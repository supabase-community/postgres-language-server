use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlDynamicQuery, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_query::protobuf::PLpgSqlExpr;

declare_lint_rule! {
    /// A PL/pgSQL `EXECUTE` of a string constant without parameters, which can be a plain SQL statement.
    ///
    /// `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and `OPEN ... FOR EXECUTE` parse
    /// and plan their SQL each time they run ([`exec_stmt_dynexecute`]), while PL/pgSQL prepares a
    /// plain SQL statement once and can reuse its plan ([`exec_prepare_plan`]). SQL that is a
    /// string constant and reads no `$n` parameters is the same every time, so it can be written
    /// as a plain statement, which is also checked and type-checked like the rest of the function.
    ///
    /// Keep `EXECUTE` where its SQL names a column or a table like a variable of the function,
    /// which a plain statement would read as the variable, or where the SQL must be planned again
    /// at each run. A `SELECT INTO` isn't reported: as a plain statement, it stores the row in
    /// variables instead of creating a table.
    ///
    /// [`exec_stmt_dynexecute`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4440
    /// [`exec_prepare_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4173
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function clear_queue() returns void language plpgsql as $$
    /// begin
    ///   execute 'delete from queue where done';
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function clear_queue() returns void language plpgsql as $$
    /// begin
    ///   delete from queue where done;
    /// end
    /// $$;
    /// ```
    ///
    pub NoConstantExecute {
        version: "next",
        name: "noConstantExecute",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("execute-constant")],
    }
}

impl LinterRule for NoConstantExecute {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let mut diagnostics = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            let Some(query) = stmt.dynamic_query() else {
                continue;
            };
            // The statements that PL/pgSQL adds are on line 0.
            let parameters = plpgsql
                .dynamic_value(index)
                .and_then(PLpgSqlExpr::dynamic_sql_parameters);
            if stmt.lineno() <= 0 || !parameters.is_some_and(|n| n.is_empty()) {
                continue;
            }
            // A plain `SELECT INTO` stores the row in variables instead of creating a table.
            let creates_table = |query: &PlpgsqlDynamicQuery| matches!(&query.root, NodeEnum::SelectStmt(select) if select.into_clause_of_query().is_some());
            if plpgsql
                .dynamic_queries()
                .get(index)
                .is_some_and(|queries| queries.iter().any(creates_table))
            {
                continue;
            }
            let location = plpgsql
                .locations()
                .and_then(|locations| locations.statements.get(index));
            let span = location
                .and_then(|location| location.expression(query))
                .map(|query| query.range)
                .or_else(|| location.and_then(|location| location.range))
                .or_else(|| plpgsql.body_range());
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! { "This SQL is a constant, which doesn't need EXECUTE." },
                )
                .note("Write the SQL as a plain statement, which PL/pgSQL plans once."),
            );
        }
        diagnostics
    }
}
