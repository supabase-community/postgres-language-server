use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;

/// The variable that PL/pgSQL declares in every function, in the namespace of its parameters
/// ([`plpgsql_compile_callback`]).
///
/// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
const FOUND: &str = "found";

declare_lint_rule! {
    /// A variable of a PL/pgSQL function that has the name of a parameter of the function.
    ///
    /// Where the variable is in scope, the name means the variable, and the parameter can only be
    /// read qualified with the function's name, like `add_tax.amount`. Reading or assigning the
    /// plain name there is easily meant for the parameter. The variables are those declared in a
    /// block, the variable of an integer or cursor `FOR` loop, the arguments of a cursor and the
    /// names that `ALIAS FOR` declares.
    /// A parameter named `found` is shadowed in the whole body by the variable `FOUND` that
    /// PL/pgSQL declares itself, and is reported at the parameter.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function add_tax(amount numeric) returns numeric language plpgsql as $$
    /// declare
    ///   amount numeric := 0;
    /// begin
    ///   return amount * 1.2;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function add_tax(amount numeric) returns numeric language plpgsql as $$
    /// declare
    ///   taxed numeric := amount * 1.2;
    /// begin
    ///   return taxed;
    /// end
    /// $$;
    /// ```
    ///
    pub NoShadowedParameters {
        version: "next",
        name: "noShadowedParameters",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("shadowed-parameter")],
    }
}

impl LinterRule for NoShadowedParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let (Some(plpgsql), NodeEnum::CreateFunctionStmt(create)) = (ctx.plpgsql(), ctx.stmt())
        else {
            return Vec::new();
        };
        let parameters: Vec<_> = create
            .parameters
            .iter()
            .filter_map(|parameter| match &parameter.node {
                Some(NodeEnum::FunctionParameter(parameter)) if !parameter.name.is_empty() => {
                    Some(parameter)
                }
                _ => None,
            })
            .collect();
        let Some(names) = plpgsql.names().filter(|_| !parameters.is_empty()) else {
            return Vec::new();
        };
        let tokens = ctx.tokens();
        let parameter_range = |name: &str| {
            let parameter = parameters.iter().find(|parameter| parameter.name == name)?;
            tokens?.name_at(parameter.location, name)
        };

        let mut diagnostics = Vec::new();
        for (declared, _) in names.declared_variables() {
            if !parameters
                .iter()
                .any(|parameter| parameter.name == declared.name)
            {
                continue;
            }
            // Only where the declaration is found: the variables PL/pgSQL declares have no name
            // in the body.
            let Some(span) = plpgsql
                .locations()
                .and_then(|locations| locations.variables.get(declared.dno))
                .and_then(|variable| variable.name)
            else {
                continue;
            };
            let name = &declared.name;
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(span),
                    markup! { "The variable "<Emphasis>{name}</Emphasis>" shadows the parameter of the same name." },
                )
                .detail(parameter_range(name), "The parameter is declared here.")
                .note("Where the variable is in scope, the parameter can only be read qualified with the function's name. Rename the variable."),
            );
        }
        for (alias, _) in names.declared_aliases() {
            let Some(span) = alias.declaration.filter(|_| {
                parameters
                    .iter()
                    .any(|parameter| parameter.name == alias.name)
            }) else {
                continue;
            };
            let name = &alias.name;
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    Some(span),
                    markup! { "The alias "<Emphasis>{name}</Emphasis>" shadows the parameter of the same name." },
                )
                .detail(parameter_range(name), "The parameter is declared here.")
                .note("Where the alias is in scope, the parameter can only be read qualified with the function's name. Rename the alias."),
            );
        }
        if parameters.iter().any(|parameter| parameter.name == FOUND) {
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    parameter_range(FOUND).or_else(|| plpgsql.body_range()),
                    markup! { "The parameter "<Emphasis>"found"</Emphasis>" is shadowed by the variable "<Emphasis>"FOUND"</Emphasis>" of PL/pgSQL." },
                )
                .note("PL/pgSQL declares FOUND in every function, so the parameter can only be read qualified with the function's name. Rename the parameter."),
            );
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("style", "noShadowedParameters", sql)
    }

    #[test]
    fn points_at_the_declaration_and_the_parameter() {
        assert_eq!(
            spans(
                "create function f(out \"A\" int, b int) language plpgsql as $$
                declare \"A\" int; begin for b in 1..2 loop null; end loop; end $$"
            ),
            ["\"A\"", "b"]
        );
        assert_eq!(
            spans(
                "create function f() returns table (i int, found bool) language plpgsql as $$
                begin return next; end $$"
            ),
            ["found"]
        );
    }
}
