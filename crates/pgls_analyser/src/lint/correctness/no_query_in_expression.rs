use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// An expression of a PL/pgSQL function or `DO` block that is a query, like `x := a from t`.
    ///
    /// Postgres parses an expression like a `SELECT` without its keyword, so it accepts a `FROM`,
    /// `GROUP BY`, `HAVING` or a `DISTINCT` in it. The expression then is a query: its
    /// value is that of the first row, `NULL` if there is none, and it fails with
    /// `query returned more than one row` if there are several ([`exec_eval_expr`]). Such a
    /// clause is often a mistake, like a missing `;` that makes the next statement part of the
    /// expression: `v := 1` followed by `delete from t where a = 10;` assigns the first row of
    /// `select 1 delete from t where a = 10` and deletes nothing.
    ///
    /// Write a query as a `SELECT ... INTO` statement, or as a subquery in parentheses, which
    /// makes it explicit.
    ///
    /// [`exec_eval_expr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5665
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function table_count() returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   n := count(*) from pg_class;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function table_count() returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   n := (select count(*) from pg_class);
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoQueryInExpression {
        version: "next",
        name: "noQueryInExpression",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("impure-expression")],
    }
}

impl LinterRule for NoQueryInExpression {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let expressions = plpgsql.function().expressions().zip(plpgsql.selects());
        let mut diagnostics = Vec::new();
        for (expr, select) in expressions {
            let Some(select) = select else {
                continue;
            };
            let Some(clause) = select.query_clause() else {
                continue;
            };
            // Postgres rejects an expression without a column or with several, which
            // `noMultiColumnExpression` reports.
            if select.target_list.is_empty() || select.columns_min() > 1 {
                continue;
            }
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.expression_range(expr),
                    markup! {
                        "This expression is a query with a "<Emphasis>{clause}</Emphasis>" clause."
                    },
                )
                .note(
                    "Its value is that of the first row, NULL without one, and it fails with more than one. Check for a missing `;`, or write the query in parentheses.",
                ),
            );
        }
        diagnostics
    }
}
