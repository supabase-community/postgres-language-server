use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// An expression of a PL/pgSQL function or `DO` block that returns several columns, like `x := 1, 2`.
    ///
    /// Postgres parses an expression like the select list of a `SELECT`, so it accepts a list of
    /// several expressions when the function is created. When the expression runs, PL/pgSQL
    /// fails: an assignment with `assignment source returned 2 columns`
    /// ([`transformPLAssignStmt`]), and any other expression, like a condition or a `RETURN`,
    /// with `query returned 2 columns` ([`exec_eval_expr`]).
    ///
    /// The arguments of a cursor, like `OPEN c(1, 2)`, are a list and aren't reported. An
    /// expression with a `*`, like `r.*`, isn't reported either: it can return a single column.
    ///
    /// [`transformPLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2853
    /// [`exec_eval_expr`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5703
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function f() returns void language plpgsql as $$
    /// declare a int; b int;
    /// begin
    ///   a := 1, 2;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function f() returns void language plpgsql as $$
    /// declare a int; b int;
    /// begin
    ///   a := 1;
    ///   b := 2;
    /// end
    /// $$;
    /// ```
    ///
    pub NoMultiColumnExpression {
        version: "next",
        name: "noMultiColumnExpression",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("expr-column-count")],
    }
}

impl LinterRule for NoMultiColumnExpression {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let expressions = plpgsql.function().expressions().zip(plpgsql.selects());
        let mut diagnostics = Vec::new();
        for (expr, select) in expressions {
            let columns = select.as_ref().map_or(0, |select| select.columns_min());
            if columns < 2 {
                continue;
            }
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    plpgsql.expression_range(expr),
                    markup! {
                        "This expression returns "{columns}" columns, but PL/pgSQL takes one."
                    },
                )
                .note(
                    "It fails when it runs. Use one expression, a row constructor like `(a, b)`, or a statement for each value.",
                ),
            );
        }
        diagnostics
    }
}
