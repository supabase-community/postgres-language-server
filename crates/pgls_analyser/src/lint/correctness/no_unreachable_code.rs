use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{PLpgSqlStmt, p_lpg_sql_stmt::Node};

declare_lint_rule! {
    /// Statements that control can never reach in a PL/pgSQL function or `DO` block.
    ///
    /// Control leaves a list of statements at a `RETURN`, a `RAISE` of level `EXCEPTION`, an
    /// `EXIT` or `CONTINUE` without `WHEN`, an `IF` or `CASE` all of whose branches leave, and a
    /// `LOOP` or `WHILE true` that no `EXIT` ends. The statements after it never run, which is
    /// often a misplaced `RETURN` or a forgotten condition. Nor does the body of a `WHILE false`,
    /// or of an integer `FOR` whose constant bounds skip it, like `FOR i IN 3..1`, or raise an
    /// error, like `FOR i IN 1..NULL`, nor a branch of an `IF` or `CASE` whose condition is
    /// `false` or `NULL`, or after one whose condition is `true`.
    ///
    /// The rule reports the first statement of each piece of unreachable code, and only code that
    /// no path reaches, whatever the values of the conditions: a `WHILE` or `FOR` loop may run
    /// zero times unless its condition is `true` or its bounds are constants that make it run,
    /// any branch may be taken unless the conditions are constants, and an exception handler may
    /// run after any statement of its block. Constants are literals and what Postgres certainly
    /// folds to one without a catalog, like `NOT false` and `1::int`, but not an operator like
    /// `1 + 1`, which can be redefined. So code disabled with `IF false THEN` is reported too:
    /// remove it, or suppress the rule there.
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
            // Or the first statement of a list, which the statement that has it never runs.
            let (previous, detail) = match (previous, statement.parent) {
                (Some(before), _) => (before, "Control doesn't continue after this statement."),
                (None, Some(parent)) => {
                    match statements.get(parent).and_then(|stmt| stmt.node.as_ref()) {
                        Some(Node::StmtIf(_) | Node::StmtCase(_)) => {
                            (parent, "This statement never takes this branch.")
                        }
                        _ => (parent, "This loop never runs its body."),
                    }
                }
                (None, None) => continue,
            };
            if !flow.get(previous).is_some_and(|flow| flow.reachable) {
                continue;
            }
            let span = plpgsql.statement_range(index);
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! { "This code is unreachable." },
                )
                .detail(
                    plpgsql
                        .locations()
                        .statements
                        .get(previous)
                        .and_then(|location| location.range),
                    detail,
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
        // The first statement of a body that never runs.
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  for i in 3..1 loop
                    a := a + i;
                    return a;
                  end loop;
                  return 0;
                end $$"
            ),
            ["a := a + i;"]
        );
        // The first statement of a branch that is never taken.
        assert_eq!(
            spans(
                "create function f(a int) returns int language plpgsql as $$
                begin
                  if false then
                    a := a + 1;
                  end if;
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
