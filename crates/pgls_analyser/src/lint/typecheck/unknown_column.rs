use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_resolve::FindingKind;

declare_lint_rule! {
    /// A column does not exist on the relation or record it is taken from.
    ///
    /// Columns are resolved against the relations in scope: tables, views, subqueries, CTEs,
    /// functions in `FROM`, and the parameters of SQL functions. In a PL/pgSQL function, a field
    /// of a parameter of a composite type fails when the statement runs: `record "p" has no
    /// field "x"`. The fields of record and `%ROWTYPE` variables aren't checked.
    ///
    /// Postgres raises `42703 undefined_column` for these statements.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table users (id int8, name text);
    /// select email from users;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table users (id int8, name text);
    /// select name from users;
    /// ```
    ///
    pub UnknownColumn {
        version: "0.27.0",
        name: "unknownColumn",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("record-no-field")],
    }
}

impl LinterRule for UnknownColumn {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        ctx.findings().filter_map(|finding| match &finding.kind {
                FindingKind::UnknownColumn { relation, column } => {
                    Some(match relation {
                        Some(relation) => LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column "<Emphasis>{column}</Emphasis>" does not exist on "<Emphasis>{relation}</Emphasis>"." },
                        ),
                        None => LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column "<Emphasis>{column}</Emphasis>" does not exist." },
                        ),
                    })
                }
                _ => None,
            })
            .collect()
    }
}
