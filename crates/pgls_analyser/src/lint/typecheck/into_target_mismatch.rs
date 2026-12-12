use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// A query of a PL/pgSQL function or `DO` block returns more or fewer columns than the variables it is assigned to.
    ///
    /// `SELECT ... INTO a, b` and `FOR a, b IN SELECT ...` assign the columns of each row to the
    /// variables in order, and so do `EXECUTE ... INTO a, b` and `FOR a, b IN EXECUTE ...` of a
    /// constant string, and `FETCH c INTO a, b` of a cursor `c` bound to a query. PL/pgSQL
    /// ignores the columns that have no variable, and sets the variables that have no column to
    /// `NULL` ([`exec_move_row_from_fields`]), so the statement runs, but a column or a variable
    /// is likely missing.
    ///
    /// A single record variable takes the whole row, and isn't reported.
    ///
    /// [`exec_move_row_from_fields`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7181
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function typecheck_bounds(out lo int, out hi int) language plpgsql as $$
    /// begin
    ///   select 1 into lo, hi;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function typecheck_bounds(out lo int, out hi int) language plpgsql as $$
    /// begin
    ///   select 1, 10 into lo, hi;
    /// end
    /// $$;
    /// ```
    ///
    pub IntoTargetMismatch {
        version: "next",
        name: "intoTargetMismatch",
        severity: Severity::Warning,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("into-target-count")],
    }
}

impl LinterRule for IntoTargetMismatch {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let mut diagnostics = Vec::new();
        for target in plpgsql.row_targets(ctx.file_context()) {
            let Some(columns) = target.output.width() else {
                continue;
            };
            let variables = target.fields.len();
            if columns == variables {
                continue;
            }
            let note = if columns < variables {
                "PL/pgSQL sets the variables without a column to NULL."
            } else {
                "PL/pgSQL ignores the columns without a variable."
            };
            let plural = |count: usize, noun: &str| {
                if count == 1 {
                    format!("1 {noun}")
                } else {
                    format!("{count} {noun}s")
                }
            };
            let (columns, variables) = (plural(columns, "column"), plural(variables, "variable"));
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    target.range,
                    markup! { "The query returns "{columns}" for "{variables}"." },
                )
                .note(note)
                .note("Make the query return a column for each variable."),
            );
        }
        diagnostics
    }
}
