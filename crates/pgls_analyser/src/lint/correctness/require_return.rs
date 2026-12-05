use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;
use pgls_query_ext::plpgsql_body::PlpgsqlBody;

declare_lint_rule! {
    /// PL/pgSQL functions whose control can reach the end of the body without a `RETURN`.
    ///
    /// When a function gets to the end of its body without returning, Postgres raises
    /// `control reached end of function without RETURN`, and for a trigger function
    /// `control reached end of trigger procedure without RETURN`. Only functions that return
    /// `void` or a set, or have `OUT` parameters, procedures, event triggers and `DO` blocks may
    /// end without one: PL/pgSQL returns there for them ([`plpgsql_compile_callback`]).
    ///
    /// The rule reports at the `END` of the body when some path gets there, whatever the values
    /// of the conditions: an `IF` without `ELSE`, a `WHILE` or `FOR` loop, which may run zero
    /// times, an `EXIT` from a labelled block, or an exception handler that doesn't return.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L691
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function sign_of(a int) returns int language plpgsql as $$
    /// begin
    ///   if a > 0 then
    ///     return 1;
    ///   elsif a < 0 then
    ///     return -1;
    ///   end if;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function sign_of(a int) returns int language plpgsql as $$
    /// begin
    ///   if a > 0 then
    ///     return 1;
    ///   elsif a < 0 then
    ///     return -1;
    ///   end if;
    ///   return 0;
    /// end
    /// $$;
    /// ```
    ///
    pub RequireReturn {
        version: "next",
        name: "requireReturn",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("missing-return")],
    }
}

impl LinterRule for RequireReturn {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let flow = plpgsql.flow();
        if function.returns_at_end() || !flow.falls_off_end {
            return Vec::new();
        }
        // Whether some path returns: control can reach a `RETURN` of the body, not the one on
        // line 0 that PL/pgSQL adds.
        let returns = function
            .statements()
            .zip(&flow.statements)
            .any(|(stmt, flow)| {
                flow.reachable
                    && stmt.lineno() > 0
                    && matches!(stmt.node, Some(Node::StmtReturn(_)))
            });
        let message = if returns {
            "Control can reach the end of this function without a RETURN."
        } else {
            "Control reaches the end of this function without a RETURN."
        };
        let span = plpgsql
            .body()
            .and_then(PlpgsqlBody::end)
            .or_else(|| plpgsql.body_range());
        vec![
            LinterDiagnostic::new(rule_category!(), span, markup! { {message} }).note(
                "Postgres raises an error when a function ends without a RETURN. Return a value, or raise an exception, on every path.",
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "requireReturn", sql)
    }

    #[test]
    fn points_at_the_end_of_the_body() {
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  if a > 0 then
                    return a;
                  end if;
                end $$"
            ),
            ["end"]
        );
        assert_eq!(
            spans(
                "select 1; create function f() returns trigger language plpgsql as 'begin perform ''end''; END; -- end'"
            ),
            ["END"]
        );
    }
}
