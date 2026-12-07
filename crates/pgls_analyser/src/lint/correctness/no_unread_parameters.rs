use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;

declare_lint_rule! {
    /// Parameters of a PL/pgSQL function or procedure that its body assigns but never reads.
    ///
    /// The body overwrites the value that the caller passed before reading it, if it reads it at
    /// all, so the argument has no effect: often a sign that the parameter is used as a local
    /// variable, or that another one is read where this one was meant.
    ///
    /// The rule only reports a parameter that certainly isn't read: any name in an expression
    /// that may be the parameter counts as a read, also where it is a column, a field or a
    /// variable of the same name, and so does `$n`. Nothing is reported in a body that reads a
    /// name of an `ALIAS FOR` declaration. An `INOUT` parameter of a procedure isn't reported:
    /// it may only return a value.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function next_id(step int) returns int language plpgsql as $$
    /// begin
    ///   step := 1;
    ///   return nextval('ids') + 1;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function next_id(step int) returns int language plpgsql as $$
    /// begin
    ///   step := coalesce(step, 1);
    ///   return nextval('ids') + step;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnreadParameters {
        version: "next",
        name: "noUnreadParameters",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("never-read-parameter")],
    }
}

impl LinterRule for NoUnreadParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let usage = plpgsql.usage();
        let is_procedure =
            matches!(ctx.stmt(), NodeEnum::CreateFunctionStmt(create) if create.is_procedure);
        let outputs = function.output_parameters();
        function
            .input_parameters()
            .into_iter()
            .filter(|&dno| usage.is_assigned(dno) && !usage.may_be_read(dno))
            .filter(|dno| !(is_procedure && outputs.contains(dno)))
            .filter_map(|dno| {
                let name = function.datums.get(dno)?.name()?;
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.parameter_range(dno, ctx.tokens()),
                        markup! { "The parameter "<Emphasis>{name}</Emphasis>" is assigned but never read." },
                    )
                    .note("Read the value that the caller passes, or use a variable of the body instead."),
                )
            })
            .collect()
    }
}
