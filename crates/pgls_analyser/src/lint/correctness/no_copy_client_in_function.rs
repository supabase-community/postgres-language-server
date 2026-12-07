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
    /// `COPY` from or to a file or a program on the server works, as the server reads or writes
    /// it. Dynamic SQL, like `EXECUTE 'COPY ...'`, isn't checked.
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
        plpgsql
            .function()
            .statements()
            .enumerate()
            .filter(|(index, stmt)| {
                // Without a file name, `COPY` reads from or writes to the client. `PROGRAM` has
                // the command as its file name.
                matches!(stmt.node, Some(Node::StmtExecsql(_)))
                    && matches!(
                        queries.get(*index),
                        Some(Some(NodeEnum::CopyStmt(copy))) if copy.filename.is_empty()
                    )
            })
            .map(|(index, _)| {
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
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
