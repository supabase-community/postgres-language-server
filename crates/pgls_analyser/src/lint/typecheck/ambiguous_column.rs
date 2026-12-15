use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::declare_lint_rule;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_resolve::FindingKind;

declare_lint_rule! {
    /// An unqualified column name matches columns of more than one relation in scope.
    ///
    /// Qualify the column with the name or alias of the relation it belongs to.
    ///
    /// In a PL/pgSQL function, a name that is both a variable and a column is ambiguous too, unless
    /// the body starts with `#variable_conflict use_variable` or `#variable_conflict use_column`.
    /// Without such a line, the database's `plpgsql.variable_conflict` setting decides, which is
    /// `error` by default and when there is no database connection.
    ///
    /// Postgres raises `42702 ambiguous_column` for these statements.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table users (id int8, name text);
    /// create table posts (id int8, user_id int8);
    /// select id from users join posts on posts.user_id = users.id;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table users (id int8, name text);
    /// create table posts (id int8, user_id int8);
    /// select users.id from users join posts on posts.user_id = users.id;
    /// ```
    ///
    pub AmbiguousColumn {
        version: "0.27.0",
        name: "ambiguousColumn",
        severity: Severity::Error,
        recommended: true,
    }
}

impl LinterRule for AmbiguousColumn {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        ctx.findings().filter_map(|finding| match &finding.kind {
                FindingKind::AmbiguousColumn { column, candidates } => {
                    let candidates = candidates.join(", ");
                    Some(
                        LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column reference "<Emphasis>{column}</Emphasis>" is ambiguous." },
                        )
                        .note(markup! { "It matches columns of "{candidates}"." }),
                    )
                }
                FindingKind::VariableConflict { name, relations } => {
                    let relations = relations.join(", ");
                    Some(
                        LinterDiagnostic::new(
                            rule_category!(),
                            finding.span,
                            markup! { "Column reference "<Emphasis>{name}</Emphasis>" is ambiguous." },
                        )
                        .note(markup! { "It could refer to either a PL/pgSQL variable or a column of "{relations}"." }),
                    )
                }
                _ => None,
            })
            .collect()
    }
}
