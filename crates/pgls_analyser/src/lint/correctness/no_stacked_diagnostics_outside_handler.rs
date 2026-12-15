use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;

declare_lint_rule! {
    /// `GET STACKED DIAGNOSTICS` outside an exception handler.
    ///
    /// `GET STACKED DIAGNOSTICS` reads the error that the exception handler around it is
    /// handling, like its `MESSAGE_TEXT` or `PG_EXCEPTION_CONTEXT`. Outside a handler there is no
    /// such error, and PL/pgSQL fails when it runs the statement
    /// ([`exec_stmt_getdiag`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2420)).
    /// Postgres accepts the function, so the mistake only shows when the statement runs.
    /// `GET DIAGNOSTICS`, or `GET CURRENT DIAGNOSTICS`, reads the status of the last command
    /// instead, like `ROW_COUNT`.
    ///
    /// A statement in the handler's statements counts at any depth, also in a block or loop
    /// nested in the handler.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function last_error() returns text language plpgsql as $$
    /// declare
    ///   msg text;
    /// begin
    ///   get stacked diagnostics msg = message_text;
    ///   return msg;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function try_divide(a int, b int) returns text language plpgsql as $$
    /// declare
    ///   msg text;
    /// begin
    ///   perform a / b;
    ///   return null;
    /// exception when others then
    ///   get stacked diagnostics msg = message_text;
    ///   return msg;
    /// end
    /// $$;
    /// ```
    ///
    pub NoStackedDiagnosticsOutsideHandler {
        version: "next",
        name: "noStackedDiagnosticsOutsideHandler",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("getdiag-outside-handler")],
    }
}

impl LinterRule for NoStackedDiagnosticsOutsideHandler {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let flow = &plpgsql.flow().statements;
        plpgsql
            .function()
            .statements()
            .enumerate()
            .filter(|(index, stmt)| {
                matches!(&stmt.node, Some(Node::StmtGetdiag(getdiag)) if getdiag.is_stacked)
                    && flow.get(*index).is_some_and(|flow| !flow.in_handler)
            })
            .map(|(index, _)| {
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { "GET STACKED DIAGNOSTICS is outside an exception handler." },
                )
                .detail(
                    None,
                    "It reads the error being handled, so it fails when it runs here.",
                )
                .note("Move it into an exception handler, or use GET DIAGNOSTICS for the status of the last command.")
            })
            .collect()
    }
}
