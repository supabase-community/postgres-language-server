use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;

declare_lint_rule! {
    /// `RAISE` without parameters outside an exception handler.
    ///
    /// A bare `RAISE;` raises the error that the exception handler around it is handling again.
    /// Outside a handler there is no such error, and PL/pgSQL fails when it runs the statement
    /// ([`exec_stmt_raise`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3741)).
    /// Postgres accepts the function, so the mistake only shows when the statement runs, often
    /// in an error path that is rarely taken.
    ///
    /// A statement in the handler's statements counts at any depth, also in a block or loop
    /// nested in the handler.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function check_positive(a int) returns void language plpgsql as $$
    /// begin
    ///   if a < 0 then
    ///     raise;
    ///   end if;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function safe_divide(a int, b int) returns int language plpgsql as $$
    /// begin
    ///   return a / b;
    /// exception when division_by_zero then
    ///   raise notice 'b is zero';
    ///   raise;
    /// end
    /// $$;
    /// ```
    ///
    pub NoReraiseOutsideHandler {
        version: "next",
        name: "noReraiseOutsideHandler",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("raise-outside-handler")],
    }
}

impl LinterRule for NoReraiseOutsideHandler {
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
                // `RAISE` without a condition, a message and options re-raises.
                let Some(Node::StmtRaise(raise)) = &stmt.node else {
                    return false;
                };
                raise.condname.is_empty()
                    && raise.message.is_empty()
                    && raise.options.is_empty()
                    && flow.get(*index).is_some_and(|flow| !flow.in_handler)
            })
            .map(|(index, _)| {
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.statement_range(index),
                    markup! { "RAISE without parameters is outside an exception handler." },
                )
                .detail(
                    None,
                    "It raises the error being handled again, so it fails when it runs here.",
                )
                .note("Move it into an exception handler, or raise an error of its own.")
            })
            .collect()
    }
}
