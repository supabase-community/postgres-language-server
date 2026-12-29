use super::invalid_format_string::FormatCall;
use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// A `format()` call passes an argument that its format string never reads.
    ///
    /// Postgres ignores arguments that no specifier reads, so a missing `%s` or a wrong position
    /// like `%1$s` instead of `%2$s` silently drops a value from the result.
    ///
    /// The rule checks calls whose format string is a string literal, also with a `COLLATE` or
    /// concatenated from literals with `||`, in every statement and in PL/pgSQL bodies. With
    /// `VARIADIC`, the arguments are the elements of an `ARRAY[...]` of constants; other arrays
    /// are skipped. Format strings that Postgres rejects are reported by `invalidFormatString`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// select format('update %I set name = %L', 'users', 'alice', 42);
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select format('update %I set name = %L where id = %s', 'users', 'alice', 42);
    /// ```
    ///
    pub NoUnusedFormatArguments {
        version: "next",
        name: "noUnusedFormatArguments",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("format-unused-args")],
    }
}

impl LinterRule for NoUnusedFormatArguments {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let mut diagnostics = Vec::new();
        for call in FormatCall::all(ctx) {
            if call.arguments.is_none() {
                continue;
            }
            let check = call.format.check(call.arguments);
            if check.error.is_some() {
                continue;
            }
            for (index, _) in check.read.iter().enumerate().filter(|(_, read)| !**read) {
                let position = index + 1;
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        call.argument_range(index),
                        markup! {
                            "The format string doesn't read argument "{position}" of format()."
                        },
                    )
                    .detail(None, "Postgres ignores the argument.")
                    .note(format!(
                        "Add a specifier for it, like %s or %{position}$s, or remove it."
                    )),
                );
            }
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUnusedFormatArguments", sql)
    }

    #[test]
    fn points_at_each_unused_argument() {
        assert_eq!(
            spans("select format('%s', a, b + 1, coalesce(c, d))"),
            ["b + 1", "coalesce(c, d)"]
        );
        assert_eq!(spans("select format('%2$s %2$I', a, b)"), ["a"]);
        assert_eq!(
            spans("select format('%2$s', variadic array['a', 'b', -1])"),
            ["'a'", "-1"]
        );
        assert_eq!(spans("select format('%s' || '', a, b)"), ["b"]);
    }
}
