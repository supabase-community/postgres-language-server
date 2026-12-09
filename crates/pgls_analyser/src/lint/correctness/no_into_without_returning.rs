use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::p_lpg_sql_stmt::Node};

declare_lint_rule! {
    /// `INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`.
    ///
    /// In PL/pgSQL, `INTO` stores the first row that a statement returns in variables. An
    /// `INSERT`, `UPDATE`, `DELETE` or `MERGE` only returns rows with `RETURNING`, so with `INTO`
    /// and without `RETURNING` PL/pgSQL fails when it runs the statement
    /// ([`exec_stmt_execsql`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4360)).
    /// Postgres accepts the function, so the mistake only shows when the statement runs.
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
                let Some(Node::StmtExecsql(execsql)) = &stmt.node else {
                    return None;
                };
                if !execsql.into {
                    return None;
                }
                let (command, returning) = match queries.get(index)?.as_ref()? {
                    NodeEnum::InsertStmt(stmt) => ("INSERT", &stmt.returning_clause),
                    NodeEnum::UpdateStmt(stmt) => ("UPDATE", &stmt.returning_clause),
                    NodeEnum::DeleteStmt(stmt) => ("DELETE", &stmt.returning_clause),
                    NodeEnum::MergeStmt(stmt) => ("MERGE", &stmt.returning_clause),
                    _ => return None,
                };
                if returning.is_some() {
                    return None;
                }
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
