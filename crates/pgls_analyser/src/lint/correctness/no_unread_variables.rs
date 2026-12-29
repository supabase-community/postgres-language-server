use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// Variables of a PL/pgSQL function or `DO` block that are assigned but never read.
    ///
    /// The values assigned to the variable, by `:=`, `INTO`, a default value or a loop, are
    /// never used, so the work that computes them is wasted: often a sign that the variable
    /// was meant to be returned or tested, or that another variable is read in its place.
    ///
    /// The rule only reports a variable that certainly isn't read: any name in an expression that
    /// may be the variable counts as a read, also where it is a column, a field or a function of
    /// the same name, and a name of an `ALIAS FOR` declaration reads the variables it may name.
    /// Variables that PL/pgSQL declares itself, like `FOUND`, the variable of an integer `FOR`
    /// loop, the record of a `FOR` loop over a cursor and the arguments of a cursor aren't
    /// reported. Parameters are reported by `noUnreadParameters`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function archive(id int) returns void language plpgsql as $$
    /// declare
    ///   moved int;
    /// begin
    ///   delete from items where items.id = archive.id;
    ///   get diagnostics moved = row_count;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function archive(id int) returns int language plpgsql as $$
    /// declare
    ///   moved int;
    /// begin
    ///   delete from items where items.id = archive.id;
    ///   get diagnostics moved = row_count;
    ///   return moved;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnreadVariables {
        version: "next",
        name: "noUnreadVariables",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("never-read-variable")],
    }
}

impl LinterRule for NoUnreadVariables {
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
            .filter(|&dno| usage.is_assigned(dno) && !usage.may_be_read(dno))
            .filter_map(|dno| {
                let name = function.datums.get(dno)?.name()?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.variable_range(dno),
                        markup! { "The variable "<Emphasis>{name}</Emphasis>" is assigned but never read." },
                    )
                    .note("Use its value, or remove the variable and its assignments."),
                )
            })
            .collect()
    }
}
