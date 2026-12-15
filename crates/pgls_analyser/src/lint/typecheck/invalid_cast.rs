use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::declare_lint_rule;
use pgls_catalog::typing::format_type;
use pgls_diagnostics::Severity;
use pgls_resolve::FindingKind;

declare_lint_rule! {
    /// An explicit cast is not permitted between the source and target types.
    ///
    /// Postgres raises `42846 cannot_coerce` for these statements.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// select timestamp '2020-01-01'::integer;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select 1::text;
    /// ```
    ///
    pub InvalidCast {
        version: "0.27.0",
        name: "invalidCast",
        severity: Severity::Error,
        recommended: true,
    }
}

impl LinterRule for InvalidCast {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        ctx.findings()
            .filter_map(|finding| {
                let FindingKind::InvalidCast { from, to } = &finding.kind else {
                    return None;
                };
                let catalog = ctx.catalog();
                let (Some(from), Some(to)) = (format_type(catalog, from), format_type(catalog, to))
                else {
                    return None;
                };
                Some(LinterDiagnostic::new(
                    rule_category!(),
                    finding.span,
                    format!("Cannot cast type {from} to {to}."),
                ))
            })
            .collect()
    }
}
