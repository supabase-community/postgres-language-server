use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::PLpgSqlExpr;

declare_lint_rule! {
    /// A `$n` in the SQL of a PL/pgSQL `EXECUTE` that its `USING` clause passes no value for.
    ///
    /// The SQL of `EXECUTE`, `FOR ... IN EXECUTE`, `RETURN QUERY EXECUTE` and
    /// `OPEN ... FOR EXECUTE` reads the values of the `USING` clause as `$1`, `$2` and so on.
    /// Postgres fails the statement when it runs if the SQL reads a `$n` beyond them
    /// ([`paramlist_param_ref`], [`transformParamRef`]); the variables of the function aren't
    /// visible to it.
    ///
    /// The rule checks SQL that is a string constant, whose parameters are certain before it runs.
    /// A string built at run time, like a concatenation or a call of `format()`, isn't checked.
    ///
    /// [`paramlist_param_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/nodes/params.c#L140
    /// [`transformParamRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L901
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function count_since(since date) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from orders where created_at >= $1' into n;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function count_since(since date) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from orders where created_at >= $1' into n using since;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUndefinedExecuteParameters {
        version: "next",
        name: "noUndefinedExecuteParameters",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("execute-missing-param")],
    }
}

impl LinterRule for NoUndefinedExecuteParameters {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let mut diagnostics = Vec::new();
        for (index, stmt) in plpgsql.function().statements().enumerate() {
            let Some(query) = stmt.dynamic_query() else {
                continue;
            };
            // The statements that PL/pgSQL adds are on line 0.
            if stmt.lineno() <= 0 {
                continue;
            }
            let Some(numbers) = plpgsql
                .dynamic_value(index)
                .and_then(PLpgSqlExpr::dynamic_sql_parameters)
            else {
                continue;
            };
            let passed = stmt.dynamic_parameters().len();
            let undefined = numbers
                .into_iter()
                .filter(|number| usize::try_from(*number).map_or(true, |n| n == 0 || n > passed));
            let location = plpgsql
                .locations()
                .and_then(|locations| locations.statements.get(index));
            let span = location
                .and_then(|location| location.expression(query))
                .map(|query| query.range)
                .or_else(|| location.and_then(|location| location.range))
                .or_else(|| plpgsql.body_range());
            for number in undefined {
                let passed_values = match passed {
                    0 => "The statement has no USING clause.".to_owned(),
                    1 => "Its USING clause passes 1 value.".to_owned(),
                    n => format!("Its USING clause passes {n} values."),
                };
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! { "The SQL reads the parameter $"{number.to_string()}", which has no value." },
                    )
                    .detail(None, passed_values)
                    .note("Pass the value in the USING clause, or fix the number of the parameter."),
                );
            }
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUndefinedExecuteParameters", sql)
    }

    /// The SQL, in the source, also where the body escapes quotes.
    #[test]
    fn points_at_the_sql() {
        assert_eq!(
            spans(
                "create function f(a int) returns void language plpgsql as $$
                begin
                  execute 'select $1, $2' using a;
                end $$"
            ),
            ["'select $1, $2'"]
        );
        assert_eq!(
            spans(
                "select 1; create function f() returns void language plpgsql as 'begin execute ''select $1''; end'"
            ),
            ["''select $1''"]
        );
    }
}
