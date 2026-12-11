use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_resolve::PlpgsqlShadowed;

declare_lint_rule! {
    /// A variable of a PL/pgSQL function or `DO` block that has the name of a variable of an
    /// enclosing block.
    ///
    /// Where the inner variable is in scope, the name means it, and the outer variable can only be
    /// read qualified with the label of its block, like `outer.total`. Reading or assigning the
    /// plain name there is easily meant for the outer one. The variables are those declared in a
    /// block, the variable of an integer or cursor `FOR` loop, the arguments of a cursor and the
    /// names that `ALIAS FOR` declares; the shadowed ones also include those PL/pgSQL declares
    /// itself, like `FOUND` and the `SQLERRM` of an exception handler, and the aliases of
    /// enclosing blocks. Postgres warns about the same declarations with
    /// `plpgsql.extra_warnings = 'shadowed_variables'` ([`decl_varname`]). Parameters are
    /// reported by `noShadowedParameters`.
    ///
    /// [`decl_varname`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L713
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function count_items() returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    /// begin
    ///   declare
    ///     total int := 1;
    ///   begin
    ///     total := total + 1;
    ///   end;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function count_items() returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    /// begin
    ///   declare
    ///     step int := 1;
    ///   begin
    ///     total := total + step;
    ///   end;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    pub NoShadowedVariables {
        version: "next",
        name: "noShadowedVariables",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("shadowed-variable")],
    }
}

impl LinterRule for NoShadowedVariables {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let Some(names) = plpgsql.names() else {
            return Vec::new();
        };
        let name_range = |dno: usize| {
            plpgsql
                .locations()?
                .variables
                .get(dno)
                .and_then(|variable| variable.name)
        };

        let mut diagnostics = Vec::new();
        for (declared, shadowed) in names.declared_variables() {
            let Some(shadowed) = shadowed else {
                continue;
            };
            // Only where the declaration is found: the variables PL/pgSQL declares have no name
            // in the body.
            let Some(span) = name_range(declared.dno) else {
                continue;
            };
            let name = &declared.name;
            let diagnostic = match shadowed {
                PlpgsqlShadowed::Variable(shadowed) => {
                    let diagnostic = LinterDiagnostic::new(
                        rule_category!(),
                        Some(span),
                        markup! { "The variable "<Emphasis>{name}</Emphasis>" shadows a variable of an enclosing block." },
                    );
                    match name_range(shadowed.dno) {
                        Some(shadowed) => diagnostic.detail(Some(shadowed), "The shadowed variable is declared here."),
                        None => diagnostic.note(markup! { "PL/pgSQL declares the variable "<Emphasis>{name}</Emphasis>" itself." }),
                    }
                }
                PlpgsqlShadowed::Alias(shadowed) => LinterDiagnostic::new(
                    rule_category!(),
                    Some(span),
                    markup! { "The variable "<Emphasis>{name}</Emphasis>" shadows an alias of an enclosing block." },
                )
                .detail(shadowed.declaration, "The shadowed alias is declared here."),
            };
            let outer = match shadowed {
                PlpgsqlShadowed::Variable(_) => "one",
                PlpgsqlShadowed::Alias(_) => "alias",
            };
            diagnostics.push(diagnostic.note(format!(
                "Where the variable is in scope, the outer {outer} can only be read qualified with the label of its block. Rename the variable."
            )));
        }
        for (alias, shadowed) in names.declared_aliases() {
            let (Some(span), Some(shadowed)) = (alias.declaration, shadowed) else {
                continue;
            };
            let name = &alias.name;
            let diagnostic = match shadowed {
                PlpgsqlShadowed::Variable(shadowed) => {
                    let diagnostic = LinterDiagnostic::new(
                        rule_category!(),
                        Some(span),
                        markup! { "The alias "<Emphasis>{name}</Emphasis>" shadows a variable of an enclosing block." },
                    );
                    match name_range(shadowed.dno) {
                        Some(shadowed) => diagnostic.detail(Some(shadowed), "The shadowed variable is declared here."),
                        None => diagnostic.note(markup! { "PL/pgSQL declares the variable "<Emphasis>{name}</Emphasis>" itself." }),
                    }
                }
                PlpgsqlShadowed::Alias(shadowed) => LinterDiagnostic::new(
                    rule_category!(),
                    Some(span),
                    markup! { "The alias "<Emphasis>{name}</Emphasis>" shadows an alias of an enclosing block." },
                )
                .detail(shadowed.declaration, "The shadowed alias is declared here."),
            };
            let outer = match shadowed {
                PlpgsqlShadowed::Variable(_) => "variable",
                PlpgsqlShadowed::Alias(_) => "alias",
            };
            diagnostics.push(diagnostic.note(format!(
                "Where the alias is in scope, the outer {outer} can only be read qualified with the label of its block. Rename the alias."
            )));
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("style", "noShadowedVariables", sql)
    }

    #[test]
    fn points_at_the_inner_declaration() {
        assert_eq!(
            spans(
                "do $$ declare x int; begin
                  declare found bool; x text; begin
                    for x in 1..2 loop null; end loop;
                  end;
                end $$"
            ),
            ["found", "x", "x"]
        );
    }
}
