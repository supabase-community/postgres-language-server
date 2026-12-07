use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;

declare_lint_rule! {
    /// `OUT` parameters of a PL/pgSQL function or procedure that its body never assigns.
    ///
    /// The result has the parameter's initial value: `NULL` for an `OUT` or `TABLE` parameter,
    /// the value passed in for an `INOUT` one. That is often a forgotten assignment, or one made
    /// to another variable by mistake.
    ///
    /// The rule doesn't report a function with `RETURN QUERY`, whose rows don't come from its
    /// `OUT` parameters. Every statement that can assign a variable counts, also in code that
    /// never runs.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function split_name(full_name text, out first_name text, out last_name text)
    /// language plpgsql as $$
    /// begin
    ///   first_name := split_part(full_name, ' ', 1);
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function split_name(full_name text, out first_name text, out last_name text)
    /// language plpgsql as $$
    /// begin
    ///   first_name := split_part(full_name, ' ', 1);
    ///   last_name := split_part(full_name, ' ', 2);
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnassignedOutParameters {
        version: "next",
        name: "noUnassignedOutParameters",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("unmodified-out")],
    }
}

impl LinterRule for NoUnassignedOutParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        // The rows of `RETURN QUERY` don't come from the parameters ([`exec_stmt_return_query`]).
        //
        // [`exec_stmt_return_query`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3544
        if function
            .statements()
            .any(|stmt| matches!(stmt.node, Some(Node::StmtReturnQuery(_))))
        {
            return Vec::new();
        }
        let usage = plpgsql.usage();
        let inputs = function.input_parameters();
        function
            .output_parameters()
            .into_iter()
            .filter(|&dno| !usage.may_be_assigned(dno))
            .filter_map(|dno| {
                let name = function.datums.get(dno)?.name()?;
                let note = if inputs.contains(&dno) {
                    "The result has the value passed in. Assign it, or make it an IN parameter."
                } else {
                    "The result has NULL for it. Assign it, or remove the parameter."
                };
                Some(
                    LinterDiagnostic::new(
                        rule_category!(),
                        plpgsql.parameter_range(dno, ctx.tokens()),
                        markup! { "The parameter "<Emphasis>{name}</Emphasis>" is never assigned." },
                    )
                    .note(note),
                )
            })
            .collect()
    }
}
