use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// Variables that a PL/pgSQL function or `DO` block declares but never uses.
    ///
    /// No statement assigns the variable and no expression reads it, so it can go: it is often
    /// left over from an edit, or a sign that another variable is used where this one was meant.
    ///
    /// The rule only reports a variable that certainly isn't used: any name in an expression that
    /// may be the variable counts as a use, also where it is a column, a field or a function of
    /// the same name, and a name of an `ALIAS FOR` declaration uses the variables it may name.
    /// Variables that PL/pgSQL declares itself, like `FOUND`, the variable of an integer `FOR`
    /// loop, the record of a `FOR` loop over a cursor and the arguments of a cursor aren't
    /// reported. A variable that is assigned but never read is reported by `noUnreadVariables`,
    /// unused parameters by `noUnusedParameters`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function total(a int, b int) returns int language plpgsql as $$
    /// declare
    ///   result int;
    /// begin
    ///   return a + b;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function total(a int, b int) returns int language plpgsql as $$
    /// declare
    ///   result int;
    /// begin
    ///   result := a + b;
    ///   return result;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnusedVariables {
        version: "next",
        name: "noUnusedVariables",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("unused-variable")],
    }
}

impl LinterRule for NoUnusedVariables {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let usage = plpgsql.usage();
        function
            .declared_variables()
            .into_iter()
            .filter(|&dno| !usage.may_be_read(dno) && !usage.may_be_assigned(dno))
            .filter_map(|dno| {
                let name = function.datums.get(dno)?.name()?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.variable_range(dno),
                        markup! { "The variable "<Emphasis>{name}</Emphasis>" is never used." },
                    )
                    .note("Remove its declaration.")
                    .unnecessary(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUnusedVariables", sql)
    }

    #[test]
    fn points_at_the_name_of_the_declaration() {
        assert_eq!(
            spans(
                "create function f() returns int language plpgsql as $$
                declare
                  a int;
                  b int;
                begin
                  return a;
                end $$"
            ),
            ["b"]
        );
    }
}
