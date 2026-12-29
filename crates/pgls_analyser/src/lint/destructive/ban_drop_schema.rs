use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// Dropping a schema may break existing clients, and with `CASCADE` removes all objects in it.
    ///
    /// `DROP SCHEMA ... CASCADE` removes the schema with everything it contains, which can cause
    /// significant data loss and break dependent applications. Without `CASCADE`, Postgres only
    /// drops an empty schema, but clients that name it, e.g. in their `search_path`, may still
    /// break.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// drop schema my_schema;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select 1;
    /// ```
    ///
    pub BanDropSchema {
        version: "0.25.0",
        name: "banDropSchema",
        severity: Severity::Error,
        recommended: true,
        applies_to: pgls_analyse::AppliesTo::Migration,
        sources: &[RuleSource::Pgfence("drop-schema")],
    }
}

impl LinterRule for BanDropSchema {
    type Options = ();

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let mut diagnostics = vec![];

        if let pgls_query::NodeEnum::DropStmt(stmt) = &ctx.stmt()
            && stmt.remove_type() == pgls_query::protobuf::ObjectType::ObjectSchema
        {
            let title = if stmt.behavior() == pgls_query::protobuf::DropBehavior::DropCascade {
                "Dropping a schema with CASCADE removes all objects within it and may break existing clients."
            } else {
                "Dropping a schema may break existing clients."
            };
            diagnostics.push(
                LinterDiagnostic::new(rule_category!(), None, markup! { {title} })
                .detail(
                    None,
                    "Remove objects individually instead, or ensure all dependent applications have been updated.",
                ),
            );
        }

        diagnostics
    }
}
