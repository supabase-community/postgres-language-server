use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::PLpgSqlStmt;

declare_lint_rule! {
    /// Statements that control can never reach in a PL/pgSQL function or `DO` block.
    ///
    /// Control leaves a list of statements at a `RETURN`, a `RAISE` of level `EXCEPTION`, an
    /// `EXIT` or `CONTINUE` without `WHEN`, an `IF` or `CASE` all of whose branches leave, and a
    /// `LOOP` or `WHILE true` that no `EXIT` ends. The statements after it never run, which is
    /// often a misplaced `RETURN` or a forgotten condition.
    ///
    /// The rule reports the first statement of each piece of unreachable code, and only code that
    /// no path reaches, whatever the values of the conditions: a `WHILE` or `FOR` loop may run
    /// zero times unless its condition is `true` or its bounds are constants that make it run,
    /// and an exception handler may run after any statement of its block.
    /// The pragmas of plpgsql_check, like `PERFORM plpgsql_check_pragma('disable:check')`, are
    /// not reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function sign_of(a int) returns int language plpgsql as $$
    /// begin
    ///   if a >= 0 then
    ///     return 1;
    ///   else
    ///     return -1;
    ///   end if;
    ///   return 0;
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
    pub NoUnreachableCode {
        version: "next",
        name: "noUnreachableCode",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("unreachable-code")],
    }
}

impl LinterRule for NoUnreachableCode {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let flow = &plpgsql.flow().statements;
        let statements: Vec<&PLpgSqlStmt> = plpgsql.function().statements().collect();
        // The statements that PL/pgSQL adds are on line 0, and pragmas are no code.
        let is_code = |index: usize| {
            statements
                .get(index)
                .is_some_and(|stmt| stmt.lineno() > 0 && !stmt.is_plpgsql_check_pragma())
        };
        let range = |index: Option<usize>| {
            let locations = plpgsql.locations()?;
            locations.statements.get(index?)?.range
        };

        let mut diagnostics = Vec::new();
        for (index, statement) in flow.iter().enumerate() {
            if statement.reachable || !is_code(index) {
                continue;
            }
            // The first statement of the piece: the statement before it in its list, skipping
            // pragmas, is reachable. Each pragma is skipped by the first statement after it only.
            let mut previous = statement.previous;
            while let Some(before) = previous.filter(|&before| !is_code(before)) {
                previous = flow.get(before).and_then(|before| before.previous);
            }
            let Some(previous) =
                previous.filter(|&before| flow.get(before).is_some_and(|flow| flow.reachable))
            else {
                continue;
            };
            let span = range(Some(index)).or_else(|| plpgsql.body_range());
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! { "This code is unreachable." },
                )
                .detail(
                    range(Some(previous)),
                    "Control doesn't continue after this statement.",
                )
                .note("Remove the code, or fix the statement before it.")
                .unnecessary(),
            );
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("correctness", "noUnreachableCode", sql)
    }

    #[test]
    fn points_at_the_first_unreachable_statement() {
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  return a;
                  a := a + 1;
                  return a;
                end $$"
            ),
            ["a := a + 1;"]
        );
        // A statement with a body, up to its head.
        assert_eq!(
            spans(
                "do $$ begin raise exception 'x'; if true then null; end if; end $$;
                 select 1;"
            ),
            ["if true then"]
        );
    }

    /// The spans are in the source, also where the body escapes quotes.
    #[test]
    fn points_into_an_escaped_body() {
        assert_eq!(
            spans(
                "select 1; create function f() returns text language plpgsql as 'begin return ''a''; return ''b''; end'"
            ),
            ["return ''b'';"]
        );
    }
}
