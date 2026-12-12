use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{
    NodeEnum,
    protobuf::{PLpgSqlStmt, p_lpg_sql_stmt::Node},
};
use pgls_text_size::TextRange;
use std::borrow::Cow;

declare_lint_rule! {
    /// `INTO` on an `INSERT`, `UPDATE`, `DELETE` or `MERGE` without `RETURNING`, `RETURN QUERY` or a cursor over a statement that returns no rows, or `EXECUTE` of a `SELECT INTO`.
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
    /// A cursor can't be opened over such a statement either: `OPEN`, also of a bound cursor, and
    /// a `FOR` loop over a query or a cursor fail with "cannot open INSERT query as cursor"
    /// ([`SPI_cursor_open_internal`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L1612)),
    /// also for the constant string of `OPEN ... FOR EXECUTE` and `FOR ... IN EXECUTE`, and so
    /// does `INTO` on the constant string of an `EXECUTE`
    /// ([`exec_stmt_dynexecute`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4553)).
    /// The query of a bound cursor is checked where an `OPEN` or a `FOR` loop opens the cursor.
    ///
    /// Utility statements return no rows either, except `EXPLAIN`, `SHOW`, and `CALL`, `FETCH`
    /// and `EXECUTE` depending on what they run
    /// ([`UtilityReturnsTuples`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2044)).
    /// So a cursor and `RETURN QUERY` can't run a transaction command, `COPY` or DDL, or a
    /// `CALL` of a procedure without output parameters, whose result type isn't `record` (with
    /// the catalog, when every procedure of its name has none). A cursor can't be opened over a
    /// constant string with several statements or none ("cannot open multi-query plan as
    /// cursor"). `RETURN QUERY EXECUTE` runs each statement of the string, which must all return
    /// rows, and fails on one without a statement, like `''` ("empty query does not return
    /// tuples"). The `INTO` of an `EXECUTE` takes the rows of the last one.
    ///
    /// `EXECUTE` fails on a `SELECT INTO` as the last statement of the string, which sets its
    /// result: "EXECUTE of SELECT ... INTO is not implemented"
    /// ([`exec_stmt_dynexecute`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4505)).
    /// Use `EXECUTE ... INTO` to store the row in variables, or `CREATE TABLE ... AS`.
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
        plpgsql
            .function()
            .statements()
            .enumerate()
            .filter_map(|(index, stmt)| match &stmt.node {
                Some(Node::StmtExecsql(execsql)) if execsql.into => {
                    Self::into_without_rows(plpgsql, index)
                }
                Some(Node::StmtDynexecute(execute)) => {
                    Self::execute_without_rows(plpgsql, index, execute.into)
                }
                Some(Node::StmtReturnQuery(_)) => {
                    Self::return_query_without_rows(ctx, plpgsql, index, stmt)
                }
                Some(Node::StmtOpen(_)) => {
                    Self::cursor_without_rows(ctx, plpgsql, index, stmt, "OPEN")
                }
                Some(Node::StmtFors(_) | Node::StmtForc(_) | Node::StmtDynfors(_)) => {
                    Self::cursor_without_rows(ctx, plpgsql, index, stmt, "FOR loop")
                }
                _ => None,
            })
            .collect()
    }
}

impl NoIntoWithoutReturning {
    /// The command of a statement that returns no rows: `SELECT INTO`, or an `INSERT`, `UPDATE`,
    /// `DELETE` or `MERGE` without `RETURNING`.
    fn command_without_rows(root: &NodeEnum) -> Option<&'static str> {
        let (command, returning) = match root {
            NodeEnum::SelectStmt(select) if select.into_clause_of_query().is_some() => {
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

    /// The command of a statement that a cursor or `RETURN QUERY` can't run: one of
    /// [`Self::command_without_rows`], or the command tag of a utility statement without a
    /// result, see [`NodeEnum::utility_returns_tuples`], also of a `CALL` of a procedure without
    /// output arguments, see [`Catalog::call_returns_tuples`](pgls_catalog::Catalog::call_returns_tuples).
    fn command_without_tuples(
        ctx: &LinterRuleContext<Self>,
        root: &NodeEnum,
    ) -> Option<Cow<'static, str>> {
        match (root.utility_returns_tuples(), root) {
            (None, _) => Self::command_without_rows(root).map(Cow::Borrowed),
            (Some(true), NodeEnum::CallStmt(call))
                if ctx
                    .catalog()
                    .call_returns_tuples(call, ctx.session().search_path())
                    == Some(false) =>
            {
                root.command_tag()
            }
            (Some(true), _) => None,
            (Some(false), _) => root.command_tag(),
        }
    }

    /// The SQL statement that the statement at `index` of the function runs,
    /// [`PlpgsqlFunctionContext::queries`], with where to report it: the statement, or else the
    /// single statement of its constant dynamic SQL, [`PlpgsqlFunctionContext::dynamic_query`],
    /// in the string.
    fn query<'p>(
        plpgsql: &'p PlpgsqlFunctionContext<'_>,
        index: usize,
    ) -> Option<(&'p NodeEnum, Option<TextRange>)> {
        match plpgsql.queries().get(index).and_then(Option::as_ref) {
            Some(root) => Some((root, plpgsql.statement_range(index))),
            None => {
                let query = plpgsql.dynamic_query(index)?;
                Some((&query.root, Some(query.range)))
            }
        }
    }

    /// The finding of the statement of an `INTO` that returns no rows. PL/pgSQL takes the `INTO`
    /// of a `SELECT`.
    fn into_without_rows(
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
    ) -> Option<LinterDiagnostic> {
        let (root, range) = Self::query(plpgsql, index)?;
        match Self::command_without_rows(root)? {
            "SELECT INTO" => None,
            command => Some(Self::into_diagnostic(command, range)),
        }
    }

    /// The finding of an `EXECUTE` of a constant string whose last statement, which sets its
    /// result ([`_SPI_execute_plan`]), is a `SELECT INTO`, or returns no rows for its `INTO`
    /// ([`exec_stmt_dynexecute`]).
    ///
    /// [`_SPI_execute_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2773
    /// [`exec_stmt_dynexecute`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4505
    fn execute_without_rows(
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        into: bool,
    ) -> Option<LinterDiagnostic> {
        let last = plpgsql.dynamic_queries().get(index)?.last()?;
        match Self::command_without_rows(&last.root)? {
            "SELECT INTO" => Some(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(last.range),
                    markup! { "EXECUTE can't run a SELECT INTO." },
                )
                .detail(
                    None,
                    "Postgres fails with \"EXECUTE of SELECT ... INTO is not implemented\" when it runs it.",
                )
                .note("Use EXECUTE ... INTO to store the row in variables, or CREATE TABLE ... AS to create a table."),
            ),
            command if into => Some(Self::into_diagnostic(command, Some(last.range))),
            _ => None,
        }
    }

    /// Whether `stmt`, the statement at `index`, runs dynamic SQL whose query is a string
    /// constant without a statement, see [`PLpgSqlExpr::is_empty_query`]. Only parsed when the
    /// string has no statement in [`PlpgsqlFunctionContext::dynamic_queries`].
    ///
    /// [`PLpgSqlExpr::is_empty_query`]: pgls_query::protobuf::PLpgSqlExpr::is_empty_query
    fn runs_empty_query(
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        stmt: &PLpgSqlStmt,
    ) -> bool {
        plpgsql
            .dynamic_queries()
            .get(index)
            .is_some_and(Vec::is_empty)
            && stmt
                .dynamic_query()
                .is_some_and(|query| query.is_empty_query())
    }

    fn into_diagnostic(command: &str, range: Option<TextRange>) -> LinterDiagnostic {
        LinterDiagnostic::new(
            rule_category!(),
            range,
            markup! { "This "{command}" has INTO but no RETURNING." },
        )
        .detail(
            None,
            "Without RETURNING it returns no rows, so PL/pgSQL fails when it runs it.",
        )
        .note("Add RETURNING with the values to store, or use GET DIAGNOSTICS for the number of rows.")
    }

    /// The finding of an `OPEN` or a `FOR` loop, `cursor`, the statement `stmt` at `index`, over
    /// a statement that a cursor can't run, see [`Self::command_without_tuples`], or over
    /// constant dynamic SQL with several statements or none ([`SPI_cursor_open_internal`]).
    ///
    /// [`SPI_cursor_open_internal`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L1594
    fn cursor_without_rows(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        stmt: &PLpgSqlStmt,
        cursor: &str,
    ) -> Option<LinterDiagnostic> {
        if Self::runs_empty_query(plpgsql, index, stmt) {
            return Some(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { "This "{cursor}" opens a cursor over a string without a statement." },
                )
                .detail(
                    None,
                    "Postgres fails with \"cannot open multi-query plan as cursor\" when it runs it.",
                )
                .note("Open the cursor over a query."),
            );
        }
        if let Some([first, .., last]) = plpgsql.dynamic_queries().get(index).map(Vec::as_slice) {
            return Some(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(first.range.cover(last.range)),
                    markup! { "This "{cursor}" opens a cursor over several statements." },
                )
                .detail(
                    None,
                    "Postgres fails with \"cannot open multi-query plan as cursor\" when it runs it.",
                )
                .note("Open the cursor over a single query, and run the other statements on their own."),
            );
        }
        let (root, range) = Self::query(plpgsql, index)?;
        let command = Self::command_without_tuples(ctx, root)?;
        let note = match command.as_ref() {
            "INSERT" | "UPDATE" | "DELETE" | "MERGE" => {
                "Add RETURNING with the values to loop over, or run the statement on its own."
            }
            _ => "Open the cursor over a query, and run the statement on its own.",
        };
        Some(
            LinterDiagnostic::new(
                rule_category!(),
                range,
                markup! { "This "{cursor}" opens a cursor over a statement that returns no rows." },
            )
            .detail(
                None,
                format!(
                    "Postgres fails with \"cannot open {command} query as cursor\" when it runs it."
                ),
            )
            .note(note),
        )
    }

    /// The finding of a `RETURN QUERY`, the statement `stmt` at `index`, of a statement that
    /// returns no rows, see [`Self::command_without_tuples`], or of a `RETURN QUERY EXECUTE` of
    /// a string constant with one or without a statement: Postgres needs rows from each of its
    /// statements, and at least one ([`_SPI_execute_plan`]).
    ///
    /// [`_SPI_execute_plan`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2487
    fn return_query_without_rows(
        ctx: &LinterRuleContext<Self>,
        plpgsql: &PlpgsqlFunctionContext<'_>,
        index: usize,
        stmt: &PLpgSqlStmt,
    ) -> Option<LinterDiagnostic> {
        if Self::runs_empty_query(plpgsql, index, stmt) {
            return Some(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { "This RETURN QUERY EXECUTE runs a string without a statement." },
                )
                .detail(
                    None,
                    "Postgres fails with \"empty query does not return tuples\" when it runs it.",
                )
                .note("Return the rows of a query."),
            );
        }
        let (command, range) = match plpgsql.queries().get(index).and_then(Option::as_ref) {
            Some(root) => (
                Self::command_without_tuples(ctx, root)?,
                plpgsql.statement_range(index),
            ),
            None => plpgsql
                .dynamic_queries()
                .get(index)?
                .iter()
                .find_map(|query| {
                    Some((
                        Self::command_without_tuples(ctx, &query.root)?,
                        Some(query.range),
                    ))
                })?,
        };
        Some(
            LinterDiagnostic::new(
                rule_category!(),
                range,
                markup! { "This RETURN QUERY runs a statement that returns no rows." },
            )
            .detail(
                None,
                format!("Postgres fails with \"{command} query does not return tuples\" when it runs it."),
            )
            .note("Return the rows of a query, and run the statement on its own."),
        )
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noIntoWithoutReturning", sql)
    }

    /// A cursor over several statements is reported on all of them, a `SELECT INTO` and the
    /// statement of an `INTO` on the last one, and `RETURN QUERY EXECUTE` on the first statement
    /// without rows.
    #[test]
    fn points_at_the_statements_in_the_string() {
        assert_eq!(
            spans(
                "create function f() returns setof int language plpgsql as $$
                declare c refcursor; r record;
                begin
                  open c for execute 'select 1; select 2';
                  execute 'select 1; select 2 into t';
                  execute 'select 1; insert into t values (1)' into r;
                  return query execute 'select 1; vacuum; analyze';
                end $$"
            ),
            [
                "select 1; select 2",
                "select 2 into t",
                "insert into t values (1)",
                "vacuum;"
            ]
        );
    }
}
