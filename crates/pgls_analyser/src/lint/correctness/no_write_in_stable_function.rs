use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::Behavior;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::SelectStmt};

declare_lint_rule! {
    /// A statement that writes in a `STABLE` or `IMMUTABLE` PL/pgSQL function.
    ///
    /// A `STABLE` or `IMMUTABLE` function promises not to change the database, so PL/pgSQL runs
    /// its statements read-only and fails when it runs one that isn't
    /// ([`_SPI_execute_plan`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2653),
    /// [`CommandIsReadOnly`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L94)):
    ///
    /// - `INSERT`, `UPDATE`, `DELETE` and `MERGE`, also in `FOR ... IN` and `RETURN QUERY`,
    /// - a `SELECT` with a data-modifying `WITH`,
    /// - a `SELECT ... FOR UPDATE` or `FOR SHARE` that locks rows of a table,
    /// - any other statement that isn't a query, like `CREATE`, `SET`, `LOCK` or `CALL`.
    ///
    /// It checks the query of a bound cursor where an `OPEN` or a `FOR` loop opens the cursor
    /// ([`SPI_cursor_open_internal`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L1744)),
    /// and the statements of dynamic SQL whose query is a constant string, like
    /// `EXECUTE 'INSERT ...'`.
    ///
    /// The volatility is the one the file leaves the function with: an `ALTER FUNCTION` after it,
    /// matched by name and argument types, changes it too, also under the name that a later
    /// `RENAME TO` or `SET SCHEMA` gives it, and a `CREATE OR REPLACE` after it replaces the
    /// function, so only that statement is checked. Statements after a `DROP FUNCTION` of it or
    /// a `DROP SCHEMA ... CASCADE` of its schema are of another function. A statement for a
    /// procedure, like `ALTER PROCEDURE`, doesn't change a function, nor the reverse.
    ///
    /// Postgres accepts the function, so the mistake only shows when the statement runs. Other
    /// dynamic SQL and the functions that the statements call aren't checked.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function next_ticket() returns int stable language plpgsql as $$
    /// declare
    ///   ticket int;
    /// begin
    ///   update counters set value = value + 1 where name = 'ticket' returning value into ticket;
    ///   return ticket;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function next_ticket() returns int volatile language plpgsql as $$
    /// declare
    ///   ticket int;
    /// begin
    ///   update counters set value = value + 1 where name = 'ticket' returning value into ticket;
    ///   return ticket;
    /// end
    /// $$;
    /// ```
    ///
    pub NoWriteInStableFunction {
        version: "next",
        name: "noWriteInStableFunction",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("write-in-readonly")],
    }
}

impl LinterRule for NoWriteInStableFunction {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let NodeEnum::CreateFunctionStmt(create) = ctx.stmt() else {
            return Vec::new();
        };
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let queries = plpgsql
            .queries()
            .iter()
            .enumerate()
            .filter_map(|(index, query)| Some((query.as_ref()?, plpgsql.statement_range(index))));
        let dynamic = plpgsql
            .dynamic_queries()
            .iter()
            .flatten()
            .map(|query| (&query.root, Some(query.range)));
        let writes: Vec<_> = queries
            .chain(dynamic)
            .filter_map(|(query, range)| Some((range, Self::write(query)?)))
            .collect();
        if writes.is_empty() {
            return Vec::new();
        }
        // A later `ALTER FUNCTION` changes the volatility; a later `CREATE OR REPLACE` replaces
        // it.
        let Some(later) = ctx.later_function_actions(create) else {
            return Vec::new();
        };
        // Procedures are volatile.
        let volatility = Behavior::of_function(create, &later);
        if volatility == Behavior::Volatile {
            return Vec::new();
        }
        let volatility = volatility.keyword();
        writes
            .into_iter()
            .map(|(range, what)| {
                LinterDiagnostic::new(
                    rule_category!(),
                    range,
                    markup! { {what}" can't run in a function declared "{volatility}"." },
                )
                .detail(
                    None,
                    "PL/pgSQL runs the statements of a STABLE or IMMUTABLE function read-only, and fails when it runs one that writes.",
                )
                .note("Declare the function VOLATILE, or move the statement out of it.")
            })
            .collect()
    }
}

impl NoWriteInStableFunction {
    /// What the statement `root` writes, if it isn't read-only, as the subject of the finding.
    fn write(root: &NodeEnum) -> Option<&'static str> {
        Some(match root {
            NodeEnum::InsertStmt(_) => "INSERT",
            NodeEnum::UpdateStmt(_) => "UPDATE",
            NodeEnum::DeleteStmt(_) => "DELETE",
            NodeEnum::MergeStmt(_) => "MERGE",
            NodeEnum::SelectStmt(select) => {
                if Self::has_data_modifying_cte(select) {
                    "A SELECT with a data-modifying WITH"
                } else if Self::locks_rows(select) {
                    "A SELECT that locks rows"
                } else {
                    return None;
                }
            }
            // Postgres treats every statement that isn't a query as one that writes.
            _ => "A statement that isn't a query",
        })
    }

    /// Whether a CTE of the `SELECT` is an `INSERT`, `UPDATE`, `DELETE` or `MERGE`.
    fn has_data_modifying_cte(select: &SelectStmt) -> bool {
        select
            .with_clause
            .iter()
            .flat_map(|with| &with.ctes)
            .any(|cte| {
                let Some(NodeEnum::CommonTableExpr(cte)) = &cte.node else {
                    return false;
                };
                matches!(
                    cte.ctequery
                        .as_deref()
                        .and_then(|query| query.node.as_ref()),
                    Some(
                        NodeEnum::InsertStmt(_)
                            | NodeEnum::UpdateStmt(_)
                            | NodeEnum::DeleteStmt(_)
                            | NodeEnum::MergeStmt(_)
                    )
                )
            })
    }

    /// Whether the `SELECT` certainly locks rows: it has `FOR UPDATE` or `FOR SHARE` without `OF`,
    /// which locks the tables and views of its `FROM` and skips its other items, like functions
    /// and CTEs ([`transformLockingClause`]), and a table or view in its `FROM` that isn't one of
    /// its CTEs.
    ///
    /// [`transformLockingClause`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L3467
    fn locks_rows(select: &SelectStmt) -> bool {
        let locks_all = select.locking_clause.iter().any(|clause| {
            matches!(&clause.node, Some(NodeEnum::LockingClause(clause)) if clause.locked_rels.is_empty())
        });
        if !locks_all {
            return false;
        }
        let ctes: Vec<&str> = select
            .with_clause
            .iter()
            .flat_map(|with| &with.ctes)
            .filter_map(|cte| match &cte.node {
                Some(NodeEnum::CommonTableExpr(cte)) => Some(cte.ctename.as_str()),
                _ => None,
            })
            .collect();
        // The tables of `FROM` and those that a join joins directly, like each table of
        // `a JOIN b JOIN c`. Tables nested deeper are left out, which only reports less.
        select
            .from_clause
            .iter()
            .flat_map(|item| match &item.node {
                Some(NodeEnum::JoinExpr(join)) => [join.larg.as_deref(), join.rarg.as_deref()],
                _ => [Some(item), None],
            })
            .flatten()
            .any(|item| {
                matches!(&item.node, Some(NodeEnum::RangeVar(relation))
                    if !relation.schemaname.is_empty() || !ctes.contains(&relation.relname.as_str()))
            })
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noWriteInStableFunction", sql)
    }

    /// A finding on dynamic SQL is on the statement in the string, and one on the query of a
    /// bound cursor on the statement that opens it.
    #[test]
    fn points_at_the_statement_in_the_string_and_at_the_open() {
        assert_eq!(
            spans(
                "create function f() returns void stable language plpgsql as $$
                declare c cursor for select 1 from t for update;
                begin
                  execute 'select 1; insert into t values (1)';
                  open c;
                end $$"
            ),
            ["open c;", "insert into t values (1)"]
        );
    }

    /// Later statements follow the function to its new name, and stop at its drop.
    #[test]
    fn follows_renames_until_a_drop() {
        assert_eq!(
            spans(
                "create function renamed() returns void stable language plpgsql as $$
                begin insert into t values (1); end $$;
                alter function renamed() rename to other_name;
                alter function other_name() volatile;
                create function dropped() returns void stable language plpgsql as $$
                begin delete from t; end $$;
                drop function dropped();
                create or replace function dropped() returns void language plpgsql as $$
                begin update t set a = 1; end $$;"
            ),
            ["delete from t;"]
        );
    }
}
