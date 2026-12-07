use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::p_lpg_sql_stmt::Node;

declare_lint_rule! {
    /// Assignments to the variables that PL/pgSQL sets itself: the variable of an integer `FOR` loop, `FOUND` and the `TG_` variables.
    ///
    /// PL/pgSQL sets the variable of an integer `FOR` loop at each iteration from a counter of its
    /// own ([`exec_stmt_fori`]), so an assignment in the body doesn't change how often the loop
    /// runs, and is lost at the next iteration. It sets `FOUND` again after each statement that
    /// can find rows, and the `TG_` variables of a trigger function describe the event that fired
    /// it. An assignment to one of them is usually meant for a variable of its own.
    ///
    /// Postgres accepts these assignments ([`check_assignable`]), so the rule is advice. Every
    /// statement that assigns counts: `:=`, `INTO`, `GET DIAGNOSTICS`, `FETCH` and another loop
    /// over the variable. `NEW` and `OLD` aren't reported: a `BEFORE` trigger changes the row by
    /// assigning `NEW`.
    ///
    /// [`exec_stmt_fori`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2696
    /// [`check_assignable`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3557
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function sum_odd(n int) returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    /// begin
    ///   for i in 1..n loop
    ///     total := total + i;
    ///     i := i + 1;
    ///   end loop;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function sum_odd(n int) returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    /// begin
    ///   for i in 1..n by 2 loop
    ///     total := total + i;
    ///   end loop;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    pub NoAutomaticVariableAssignment {
        version: "next",
        name: "noAutomaticVariableAssignment",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("modified-auto-variable")],
    }
}

impl LinterRule for NoAutomaticVariableAssignment {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let maintained = function.maintained_variables();
        if maintained.is_empty() {
            return Vec::new();
        }
        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            // An integer loop assigns its own variable.
            if matches!(stmt.node, Some(Node::StmtFori(_))) {
                continue;
            }
            let mut targets: Vec<usize> = stmt
                .targets()
                .into_iter()
                .flat_map(|dno| {
                    let members = function
                        .datums
                        .get(dno)
                        .map(|datum| datum.members())
                        .unwrap_or_default();
                    std::iter::once(dno).chain(members)
                })
                .filter(|dno| maintained.binary_search(dno).is_ok())
                .collect();
            // `INTO i, i` assigns it once.
            targets.sort_unstable();
            targets.dedup();
            for dno in targets {
                let Some(name) = function.datums.get(dno).and_then(|datum| datum.name()) else {
                    continue;
                };
                let span = plpgsql
                    .locations()
                    .and_then(|locations| locations.statements.get(index)?.range)
                    .or_else(|| plpgsql.body_range());
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! { "PL/pgSQL sets the variable "<Emphasis>{name}</Emphasis>" itself." },
                    )
                    .note("Its value comes from PL/pgSQL. Assign a variable of your own instead."),
                );
            }
        }
        diagnostics
    }
}
