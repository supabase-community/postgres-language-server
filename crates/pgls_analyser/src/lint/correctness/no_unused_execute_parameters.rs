use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::PLpgSqlExpr;

declare_lint_rule! {
    /// A value of the `USING` clause of a PL/pgSQL `EXECUTE` that its SQL never reads.
    ///
    /// The SQL of `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and
    /// `OPEN ... FOR EXECUTE` reads the values of the `USING` clause as `$1`, `$2` and so on.
    /// Postgres ignores a value that the SQL doesn't read, which is often a forgotten `$n` or one
    /// with the wrong number.
    ///
    /// The rule checks SQL that is a string constant, whose parameters are certain before it runs.
    /// A string built at run time, like a concatenation or a call of `format()`, isn't checked.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function count_between(since date, until date) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from orders where created_at >= $1' into n using since, until;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function count_between(since date, until date) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from orders where created_at between $1 and $2'
    ///     into n using since, until;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnusedExecuteParameters {
        version: "next",
        name: "noUnusedExecuteParameters",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("execute-unused-using")],
    }
}

impl LinterRule for NoUnusedExecuteParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let mut diagnostics = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            let values = stmt.dynamic_parameters();
            // The statements that PL/pgSQL adds are on line 0.
            if values.is_empty() || stmt.lineno() <= 0 {
                continue;
            }
            let Some(numbers) = plpgsql
                .dynamic_value(index)
                .and_then(PLpgSqlExpr::dynamic_sql_parameters)
            else {
                continue;
            };
            let location = plpgsql
                .locations()
                .and_then(|locations| locations.statements.get(index));
            for (number, value) in (1..).zip(values) {
                if numbers.binary_search(&number).is_ok() {
                    continue;
                }
                let span = location
                    .and_then(|location| location.expression(value))
                    .map(|value| value.range)
                    .or_else(|| location.and_then(|location| location.range))
                    .or_else(|| plpgsql.body_range());
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! { "The SQL never reads this value, $"{number.to_string()}"." },
                    )
                    .note(format!(
                        "Read it in the SQL as ${number}, or remove it from the USING clause."
                    ))
                    .unnecessary(),
                );
            }
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUnusedExecuteParameters", sql)
    }

    #[test]
    fn points_at_each_unused_value() {
        assert_eq!(
            spans(
                "create function f(a int, t text) returns void language plpgsql as $$
                begin
                  execute 'select $2' using a + 1, t, upper(t);
                end $$"
            ),
            ["a + 1", "upper(t)"]
        );
    }
}
