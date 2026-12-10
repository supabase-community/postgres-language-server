use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{
    NodeEnum,
    protobuf::{PLpgSqlStmt, p_lpg_sql_stmt::Node},
};

declare_lint_rule! {
    /// `INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`, or `RETURN QUERY` of a statement that returns no rows.
    ///
    /// In PL/pgSQL, `INTO` stores the first row that a statement returns in variables. An
    /// `INSERT`, `UPDATE`, `DELETE` or `MERGE` only returns rows with `RETURNING`, so with `INTO`
    /// and without `RETURNING` PL/pgSQL fails when it runs the statement
    /// ([`exec_stmt_execsql`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4360)).
    /// Postgres accepts the function, so the mistake only shows when the statement runs.
    ///
    /// `RETURN QUERY` fails the same way for a statement that returns no rows: a `SELECT INTO`,
    /// which creates a table, or an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`
    /// ([`exec_stmt_return_query`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3544)),
    /// also for the constant string of a `RETURN QUERY EXECUTE`.
    ///
    /// To count the rows that the statement changed, use `GET DIAGNOSTICS ... = ROW_COUNT`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function add_order(customer int) returns int language plpgsql as $$
    /// declare
    ///   new_id int;
    /// begin
    ///   insert into orders (customer_id) values (customer) into new_id;
    ///   return new_id;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function add_order(customer int) returns int language plpgsql as $$
    /// declare
    ///   new_id int;
    /// begin
    ///   insert into orders (customer_id) values (customer) returning id into new_id;
    ///   return new_id;
    /// end
    /// $$;
    /// ```
    ///
    pub NoIntoWithoutReturning {
        version: "next",
        name: "noIntoWithoutReturning",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("into-without-data")],
    }
}

impl LinterRule for NoIntoWithoutReturning {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let queries = plpgsql.queries();
        plpgsql
            .function()
            .statements()
            .enumerate()
            .filter_map(|(index, stmt)| {
                let execsql = match &stmt.node {
                    Some(Node::StmtExecsql(execsql)) => execsql,
                    Some(Node::StmtReturnQuery(_)) => {
                        return Self::return_query_without_rows(plpgsql, index, stmt);
                    }
                    _ => return None,
                };
                if !execsql.into {
                    return None;
                }
                let command = Self::command_without_rows(queries.get(index)?.as_ref()?)
                    .filter(|command| *command != "SELECT INTO")?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.statement_range(index),
                        markup! { "This "{command}" has INTO but no RETURNING." },
                    )
                    .detail(
                        None,
                        "Without RETURNING it returns no rows, so PL/pgSQL fails when it runs it.",
                    )
                    .note("Add RETURNING with the values to store, or use GET DIAGNOSTICS for the number of rows."),
                )
            })
            .collect()
    }
}

impl NoIntoWithoutReturning {
    /// The command of a statement that returns no rows: `SELECT INTO`, or an `INSERT`, `UPDATE`,
    /// `DELETE` or `MERGE` without `RETURNING`.
    fn command_without_rows(root: &NodeEnum) -> Option<&'static str> {
        let (command, returning) = match root {
            NodeEnum::SelectStmt(select) if select.into_clause.is_some() => {
                return Some("SELECT INTO");
            }
            NodeEnum::InsertStmt(stmt) => ("INSERT", &stmt.returning_clause),
            NodeEnum::UpdateStmt(stmt) => ("UPDATE", &stmt.returning_clause),
            NodeEnum::DeleteStmt(stmt) => ("DELETE", &stmt.returning_clause),
            NodeEnum::MergeStmt(stmt) => ("MERGE", &stmt.returning_clause),
            _ => return None,
        };
        returning.is_none().then_some(command)
    }

    /// The finding of a `RETURN QUERY` of a statement that returns no rows, or of a
    /// `RETURN QUERY EXECUTE` of a string constant that is one.
    fn return_query_without_rows(
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        stmt: &PLpgSqlStmt,
    ) -> Option<LinterDiagnostic> {
        let dynamic;
        let root = match plpgsql.queries().get(index).and_then(Option::as_ref) {
            Some(root) => root,
            None => {
                let sql = stmt.dynamic_query()?.string_constant()?;
                dynamic = pgls_query::parse(&sql).ok()?.into_root()?;
                &dynamic
            }
        };
        let command = Self::command_without_rows(root)?;
        Some(
            LinterDiagnostic::new(
                rule_category!(),
                plpgsql.statement_range(index),
                markup! { "This RETURN QUERY runs a "{command}", which returns no rows." },
            )
            .detail(
                None,
                format!("Postgres fails with \"{command} query does not return tuples\" when it runs it."),
            )
            .note("Return the rows of a query, and run the statement on its own."),
        )
    }
}
