use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{SelectStmt, Token};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// An expression of a PL/pgSQL function or `DO` block that ends in a word Postgres reads as a label.
    ///
    /// Postgres parses an expression like the select list of a `SELECT`, so a word after the
    /// expression names its column, like `x` in `v := 10 x`, and PL/pgSQL drops the name. Such a
    /// word is usually the remains of an incomplete expression, like the `and` of
    /// `IF v = 10 and THEN`, or a typo. Postgres accepts the function, and evaluates the
    /// expression without the word.
    ///
    /// The rule checks the expressions that are a single expression; an expression that is a
    /// query is reported by `noQueryInExpression`.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function is_ten(v int) returns bool language plpgsql as $$
    /// begin
    ///   if v = 10 and then
    ///     return true;
    ///   end if;
    ///   return false;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function is_ten(v int) returns bool language plpgsql as $$
    /// begin
    ///   if v = 10 then
    ///     return true;
    ///   end if;
    ///   return false;
    /// end
    /// $$;
    /// ```
    ///
    pub NoLabeledExpression {
        version: "next",
        name: "noLabeledExpression",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("expression-label")],
    }
}

impl LinterRule for NoLabeledExpression {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let expressions = plpgsql.function().expressions().zip(plpgsql.selects());
        let mut diagnostics = Vec::new();
        for (expr, select) in expressions {
            let Some(target) = select.as_ref().and_then(SelectStmt::single_expression) else {
                continue;
            };
            if target.name.is_empty() {
                continue;
            }
            // The label is the last token of a single expression, like `and` of `v = 10 and`.
            let label = plpgsql
                .locations()
                .and_then(|locations| locations.expression(expr))
                .and_then(|statement| {
                    let scanned = pgls_query::scan(&statement.sql).ok()?;
                    let last = scanned.tokens.iter().rev().find(|token| {
                        !matches!(token.token(), Token::SqlComment | Token::CComment)
                    })?;
                    let range: TextRange = last.range()?;
                    Some(statement.source_range(range))
                });
            // The whole expression, where plpgsql_check reports the label too: at its start.
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.expression_range(expr),
                    markup! {
                        "The word "<Emphasis>{target.name}</Emphasis>" after this expression is a label."
                    },
                )
                .detail(label, "This word is the label.")
                .note(
                    "Postgres reads it as the name of the expression's column, which PL/pgSQL drops. Complete the expression, or remove the word.",
                ),
            );
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noLabeledExpression", sql)
    }

    #[test]
    fn points_at_the_expression() {
        assert_eq!(
            spans(
                "create function f() returns void language plpgsql as $$
                declare v int := 10 y;
                begin
                  v := 10 x;
                  if v = 10 and then
                    raise notice '%', v as \"Label\";
                  end if;
                end $$"
            ),
            ["10 y", "v := 10 x", "v = 10 and", "v as \"Label\""]
        );
    }

    /// The span is in the source, also where the body escapes quotes.
    #[test]
    fn points_into_an_escaped_body() {
        assert_eq!(
            spans("do 'declare v text; begin v := ''a'' || ''b'' c; end'"),
            ["v := ''a'' || ''b'' c"]
        );
    }
}
