use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::p_lpg_sql_stmt::Node};

declare_lint_rule! {
    /// A query in PL/pgSQL whose rows go nowhere.
    ///
    /// A SQL statement of a PL/pgSQL body that returns rows needs `INTO` to keep its first row.
    /// Without one, PL/pgSQL fails when it runs the statement
    /// ([`exec_stmt_execsql`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4423)),
    /// even when it returns no rows. Postgres accepts the function, so the mistake only shows
    /// when the statement runs.
    ///
    /// The rule reports a `SELECT`, `VALUES` or `TABLE`, an `INSERT`, `UPDATE`, `DELETE` or
    /// `MERGE` with `RETURNING`, an `EXPLAIN` and a `SHOW` without `INTO`. To run a `SELECT` for
    /// its side effects, use `PERFORM` instead; to loop over the rows, `FOR ... IN`. Dynamic SQL,
    /// like `EXECUTE 'SELECT ...'`, discards the rows without `INTO`, and isn't reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function refresh_stats() returns void language plpgsql as $$
    /// begin
    ///   select pg_stat_reset();
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function refresh_stats() returns void language plpgsql as $$
    /// begin
    ///   perform pg_stat_reset();
    /// end
    /// $$;
    /// ```
    ///
    pub RequireSelectInto {
        version: "next",
        name: "requireSelectInto",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("no-destination")],
    }
}

impl LinterRule for RequireSelectInto {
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
                if execsql.into {
                    return None;
                }
                // The statements that send rows to PL/pgSQL ([`UtilityReturnsTuples`] for the
                // utility statements).
                //
                // [`UtilityReturnsTuples`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/tcop/utility.c#L2044
                let hint = match queries.get(index)?.as_deref()? {
                    // PL/pgSQL takes the `INTO` of a `SELECT`, so the statement has none.
                    NodeEnum::SelectStmt(select) if select.into_clause_of_query().is_none() => {
                        "Use PERFORM to run it for its side effects, or SELECT ... INTO to keep its first row."
                    }
                    NodeEnum::InsertStmt(stmt) if stmt.returning_clause.is_some() => {
                        "Add INTO to keep the first row it returns, or remove RETURNING."
                    }
                    NodeEnum::UpdateStmt(stmt) if stmt.returning_clause.is_some() => {
                        "Add INTO to keep the first row it returns, or remove RETURNING."
                    }
                    NodeEnum::DeleteStmt(stmt) if stmt.returning_clause.is_some() => {
                        "Add INTO to keep the first row it returns, or remove RETURNING."
                    }
                    NodeEnum::MergeStmt(stmt) if stmt.returning_clause.is_some() => {
                        "Add INTO to keep the first row it returns, or remove RETURNING."
                    }
                    NodeEnum::ExplainStmt(_) | NodeEnum::VariableShowStmt(_) => {
                        "Add INTO to keep its first row, or loop over its rows with FOR ... IN."
                    }
                    _ => return None,
                };
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.statement_range(index),
                        markup! { "The rows of this query go nowhere." },
                    )
                    .detail(
                        None,
                        "PL/pgSQL fails when it runs a query that returns rows without INTO.",
                    )
                    .note(hint),
                )
            })
            .collect()
    }
}
