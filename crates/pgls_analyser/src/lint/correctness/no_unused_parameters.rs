use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// Parameters of a PL/pgSQL function or procedure that its body never uses.
    ///
    /// No expression reads the parameter and no statement assigns it, so callers pass a value
    /// that has no effect: often a sign that another parameter or a variable is used where this
    /// one was meant, or a leftover of a changed signature.
    ///
    /// The rule only reports a parameter that certainly isn't used: any name in an expression
    /// that may be the parameter counts as a use, also where it is a column, a field or a
    /// variable of the same name, and so does `$n`. Nothing is reported in a body that reads a
    /// name of an `ALIAS FOR` declaration. `OUT` parameters are reported by
    /// `noUnassignedOutParameters`. A parameter that a signature requires but the body doesn't
    /// need, like one an overload or a caller expects, can be left unnamed.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function full_name(first_name text, last_name text) returns text language plpgsql as $$
    /// begin
    ///   return first_name || ' ' || first_name;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function full_name(first_name text, last_name text) returns text language plpgsql as $$
    /// begin
    ///   return first_name || ' ' || last_name;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnusedParameters {
        version: "next",
        name: "noUnusedParameters",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("unused-parameter")],
    }
}

impl LinterRule for NoUnusedParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let usage = plpgsql.usage();
        function
            .input_parameters()
            .into_iter()
            .filter(|&dno| !usage.may_be_read(dno) && !usage.may_be_assigned(dno))
            .filter_map(|dno| {
                let name = function.datums.get(dno)?.name()?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.parameter_range(dno, ctx.tokens()),
                        markup! { "The parameter "<Emphasis>{name}</Emphasis>" is never used." },
                    )
                    .note("Remove it, or leave it unnamed if callers must pass it.")
                    .unnecessary(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUnusedParameters", sql)
    }

    #[test]
    fn points_at_the_name_of_the_parameter() {
        assert_eq!(
            spans(
                "create function f(a int, in b int) returns int language plpgsql as $$
                begin
                  return 1;
                end $$"
            ),
            ["a", "b"]
        );
    }

    #[test]
    fn points_at_an_unnamed_parameter() {
        assert_eq!(
            spans(
                "create function f(int, text) returns int language plpgsql as $$
                begin
                  return $2::int;
                end $$"
            ),
            ["int"]
        );
    }
}
