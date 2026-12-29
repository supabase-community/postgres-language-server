use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::p_lpg_sql_stmt::Node};

declare_lint_rule! {
    /// `COPY FROM STDIN` or `COPY TO STDOUT` in PL/pgSQL.
    ///
    /// `COPY` from or to the client needs the client's connection, which a function, procedure or
    /// `DO` block doesn't have. PL/pgSQL fails when it runs the statement
    /// ([`_SPI_execute_plan`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2636)).
    /// Postgres accepts the function, so the mistake only shows when the statement runs.
    ///
    /// The same holds for a constant string of `EXECUTE`, like `EXECUTE 'COPY t TO STDOUT'`
    /// ([`exec_stmt_dynexecute`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4524)).
    /// Other dynamic SQL isn't checked.
    ///
    /// `COPY` from or to a file or a program on the server works, as the server reads or writes
    /// it.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function export_orders() returns void language plpgsql as $$
    /// begin
    ///   copy orders to stdout;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function export_orders() returns void language plpgsql as $$
    /// begin
    ///   copy orders to '/var/lib/postgresql/orders.csv' (format csv);
    /// end
    /// $$;
    /// ```
    ///
    pub NoCopyClientInFunction {
        version: "next",
        name: "noCopyClientInFunction",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("copy-client")],
    }
}

impl LinterRule for NoCopyClientInFunction {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let queries = plpgsql.queries();
        let dynamic = plpgsql.dynamic_queries();
        // Without a file name, `COPY` reads from or writes to the client. `PROGRAM` has the
        // command as its file name.
        let is_client_copy =
            |root: &NodeEnum| matches!(root, NodeEnum::CopyStmt(copy) if copy.filename.is_empty());
        let mut ranges = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            match stmt.node {
                Some(Node::StmtExecsql(_)) => {
                    if queries
                        .get(index)
                        .and_then(Option::as_deref)
                        .is_some_and(is_client_copy)
                    {
                        ranges.push(plpgsql.statement_range(index));
                    }
                }
                Some(Node::StmtDynexecute(_)) => ranges.extend(
                    dynamic
                        .get(index)
                        .into_iter()
                        .flatten()
                        .filter(|query| is_client_copy(&query.root))
                        .map(|query| Some(query.range)),
                ),
                _ => {}
            }
        }
        ranges
            .into_iter()
            .map(|range| {
                LinterDiagnostic::new(
                    rule_category!(),
                    range,
                    markup! { "PL/pgSQL can't COPY from or to the client." },
                )
                .detail(
                    None,
                    "It fails when it runs: a function has no connection to the client to read from or write to.",
                )
                .note("Copy from or to a file on the server, or run the COPY from the client.")
            })
            .collect()
    }
}
