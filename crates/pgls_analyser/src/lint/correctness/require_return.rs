use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;

declare_lint_rule! {
    /// PL/pgSQL functions whose control reaches the end of the body without a `RETURN`.
    ///
    /// When a function gets to the end of its body without returning, Postgres raises
    /// `control reached end of function without RETURN`, and for a trigger function
    /// `control reached end of trigger procedure without RETURN`. Only functions that return
    /// `void` or a set, or have `OUT` parameters, procedures, event triggers and `DO` blocks may
    /// end without one: PL/pgSQL returns there for them ([`plpgsql_compile_callback`]).
    ///
    /// The rule reports a function when no `RETURN` of its body can be reached, so that every
    /// call that doesn't raise an error fails, and when some path reaches the end of the body,
    /// whatever the values of the conditions: an `IF` without `ELSE`, unless a condition is
    /// `true`, a `WHILE` or `FOR` loop, which may run zero times unless its condition is `true` or
    /// its bounds are constants that make it run, an `EXIT` from a labelled block, or an exception
    /// handler that doesn't return. Constants are literals and what Postgres certainly folds to
    /// one without a catalog, like `NOT false` and `1::int`, but not an operator like `1 + 1`,
    /// which can be redefined. A branch whose condition is `false` or `NULL` is never taken. Such a function only fails for the values that take that path, like a
    /// trigger function that handles `INSERT` and `UPDATE` but is also fired on `DELETE`. With
    /// the option `report` set to `"certain"`, it only reports the functions that always fail.
    ///
    /// ```json,ignore
    /// {
    ///   "linter": {
    ///     "rules": {
    ///       "requireReturn": { "level": "warn", "options": { "report": "certain" } }
    ///     }
    ///   }
    /// }
    /// ```
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L691
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function touch(item int) returns timestamptz language plpgsql as $$
    /// begin
    ///   update items set updated_at = now() where id = item;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function touch(item int) returns timestamptz language plpgsql as $$
    /// begin
    ///   update items set updated_at = now() where id = item;
    ///   return now();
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

/// Which functions `requireReturn` reports.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum RequireReturnReport {
    /// Functions in which no `RETURN` of the body can be reached, like plpgsql_check's error.
    Certain,
    /// Also functions in which some path reaches the end of the body, like plpgsql_check's
    /// warning.
    #[default]
    Possible,
}

#[derive(
    Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct RequireReturnOptions {
    /// Which functions to report: `"certain"`, those in which no `RETURN` of the body can be
    /// reached, or `"possible"`, also those in which some path reaches the end (the default).
    pub report: RequireReturnReport,
}

impl LinterRule for RequireReturn {
    type Options = RequireReturnOptions;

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
        if returns && ctx.options().report == RequireReturnReport::Certain {
            return Vec::new();
        }
        let message = if returns {
            "Control can reach the end of this function without a RETURN."
        } else {
            "Control reaches the end of this function without a RETURN."
        };
        // At the head of the body, where plpgsql_check's finding, which covers the body, starts.
        let body = plpgsql.body();
        let span = body.head().or(Some(body.range()));
        vec![
            LinterDiagnostic::new(rule_category!(), span, markup! { {message} })
                .detail(
                    body.end(),
                    "The end of the function's body.",
                )
                .note(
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

    /// At the head of the body, which is on the line where plpgsql_check's finding starts.
    #[test]
    fn points_at_the_head_of_the_body() {
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                declare
                  b int := a;
                begin
                  perform b;
                end $$"
            ),
            ["declare"]
        );
        assert_eq!(
            spans(
                "select 1; create function f() returns trigger language plpgsql as 'begin perform ''end''; END; -- end'"
            ),
            ["begin"]
        );
    }

    /// By default, also where some path returns.
    #[test]
    fn reports_possible_ends_by_default() {
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  if a > 0 then
                    return a;
                  end if;
                end $$"
            ),
            ["begin"]
        );
    }

    #[test]
    fn unknown_options_are_rejected() {
        let options = |json| serde_json::from_str::<super::RequireReturnOptions>(json);
        assert!(options(r#"{ "report": "certain" }"#).is_ok());
        assert!(options(r#"{ "nope": 1 }"#).is_err());
    }
}
