use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_text_size::TextRange;
use pgls_tokenizer::KeywordCategory;
use rustc_hash::FxHashMap;

declare_lint_rule! {
    /// A parameter, variable or label of a PL/pgSQL function or `DO` block whose name is a
    /// reserved keyword of SQL.
    ///
    /// PL/pgSQL accepts names like `user`, `order` or `outer` for its variables and labels, but
    /// the SQL statements and expressions of the body read them as the keyword: `user` there is
    /// the current user, not the variable, and `order.id` doesn't parse. The name has to be quoted
    /// to mean the variable, which is easily forgotten. The keywords are those that can't be the
    /// name of a column ([`kwlist.h`]): the reserved ones and those that name types or functions,
    /// like `outer` or `left`.
    ///
    /// [`kwlist.h`]: https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/kwlist.h
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function greet() returns text language plpgsql as $$
    /// declare
    ///   user text := 'alice';
    /// begin
    ///   return 'hello ' || user;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function greet() returns text language plpgsql as $$
    /// declare
    ///   user_name text := 'alice';
    /// begin
    ///   return 'hello ' || user_name;
    /// end
    /// $$;
    /// ```
    ///
    pub NoReservedKeywordNames {
        version: "next",
        name: "noReservedKeywordNames",
        severity: Severity::Warning,
        recommended: false,
        sources: &[
            RuleSource::PlpgsqlCheck("reserved-keyword-param"),
            RuleSource::PlpgsqlCheck("reserved-keyword-variable"),
            RuleSource::PlpgsqlCheck("reserved-keyword-label"),
        ],
    }
}

impl LinterRule for NoReservedKeywordNames {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let is_reserved = |name: &str| {
            matches!(
                KeywordCategory::of(name),
                Some(KeywordCategory::Reserved | KeywordCategory::TypeFuncName)
            )
        };
        let mut diagnostics = Vec::new();
        let mut report = |span: Option<TextRange>, kind: &str, name: &str| {
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! { "The name of the "{kind}" "<Emphasis>{name}</Emphasis>" is a reserved keyword." },
                )
                .note("SQL reads the name as the keyword unless it is quoted. Choose another name."),
            );
        };

        // Parameters, at their name in the `CREATE` statement.
        if let NodeEnum::CreateFunctionStmt(create) = ctx.stmt() {
            let tokens = ctx.tokens();
            for parameter in &create.parameters {
                let Some(NodeEnum::FunctionParameter(parameter)) = &parameter.node else {
                    continue;
                };
                if is_reserved(&parameter.name) {
                    let span = tokens
                        .and_then(|tokens| tokens.name_at(parameter.location, &parameter.name));
                    report(span, "parameter", &parameter.name);
                }
            }
        }

        // Variables, where their declaration is found: the variables PL/pgSQL declares have no
        // name in the body.
        if let Some(names) = plpgsql.names() {
            for (declared, _) in names.declarations() {
                if !is_reserved(&declared.name) {
                    continue;
                }
                let span = plpgsql
                    .locations()
                    .and_then(|locations| locations.variables.get(declared.dno))
                    .and_then(|variable| variable.name);
                if span.is_some() {
                    report(span, "variable", &declared.name);
                }
            }
        }

        // Labels, in source order: of the function's block, then of its statements. The n-th
        // label of a name is the n-th `<<name>>` of the body.
        let function = plpgsql.function();
        let labels = function
            .action
            .iter()
            .map(|action| action.label.as_str())
            .chain(function.statements().filter_map(|stmt| stmt.label()))
            .filter(|label| is_reserved(label));
        let mut found: FxHashMap<String, Vec<TextRange>> = FxHashMap::default();
        for (name, range) in plpgsql.body().map(|body| body.labels()).unwrap_or_default() {
            found.entry(name).or_default().push(range);
        }
        let mut seen: FxHashMap<&str, usize> = FxHashMap::default();
        for label in labels {
            let nth = seen.entry(label).or_default();
            let span = found
                .get(label)
                .and_then(|ranges| ranges.get(*nth))
                .copied()
                .or_else(|| plpgsql.body_range());
            *nth += 1;
            report(span, "label", label);
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("style", "noReservedKeywordNames", sql)
    }

    #[test]
    fn points_at_parameters_variables_and_labels() {
        assert_eq!(
            spans(
                r#"create function f(out "user" int, "Order" int) language plpgsql as $$
                <<outer>>
                declare "table" int;
                begin
                  <<left>> loop exit; end loop;
                  <<left>> for "select" in 1..2 loop null; end loop;
                end $$"#
            ),
            [
                r#""user""#,
                r#""table""#,
                r#""select""#,
                "outer",
                "left",
                "left"
            ]
        );
    }
}
