use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::{Decision, PlpgsqlConversion, Type, format_type, plpgsql_conversion};
use pgls_console::markup;
use pgls_diagnostics::Severity;

declare_lint_rule! {
    /// A value of a PL/pgSQL function or `DO` block that is converted to the type of the variable it is assigned to each time it runs.
    ///
    /// PL/pgSQL converts a value whose type differs from the variable's with a cast function,
    /// or through text when there is no assignment cast ([`transformPLAssignStmt`],
    /// [`get_cast_hashentry`]). The conversion runs on every assignment, in a loop on every
    /// iteration, where a variable of the value's type, or a value of the variable's type, needs
    /// none. The rule checks assignments (`x := value`), the defaults of variables, and the
    /// variables of `INTO` and of a `FOR` loop over a query.
    ///
    /// Values whose type is binary coercible to the variable's, like `varchar` to `text`, need
    /// no conversion, and the cast of a constant, like `x numeric := 1`, is computed once. Neither
    /// is reported. A conversion through text that certainly fails is reported by
    /// `assignmentTypeMismatch`. The rule needs the types of a database connection, so it reports
    /// nothing without one.
    ///
    /// [`transformPLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783
    /// [`get_cast_hashentry`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// `count(*)` returns a `bigint`, which is cast to `int` each time:
    ///
    /// ```sql,expect_diagnostic,ignore
    /// create function performance_count() returns int language plpgsql as $$
    /// declare
    ///   n int;
    /// begin
    ///   select count(*) into n from pg_class;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function performance_count() returns bigint language plpgsql as $$
    /// declare
    ///   n bigint;
    /// begin
    ///   select count(*) into n from pg_class;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoImplicitAssignmentCast {
        version: "next",
        name: "noImplicitAssignmentCast",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("assign-cast-perf")],
    }
}

impl LinterRule for NoImplicitAssignmentCast {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let catalog = ctx.catalog();
        let file_context = ctx.file_context();
        let types = plpgsql.datum_types(file_context);
        let mut diagnostics = Vec::new();
        for assignment in plpgsql.assignments(file_context) {
            if assignment.constant {
                continue;
            }
            let Some(Type::Named(target)) = types.get(assignment.target).and_then(Option::as_ref)
            else {
                continue;
            };
            let through_text = match plpgsql_conversion(catalog, &assignment.source, target) {
                Decision::Known(PlpgsqlConversion::Cast) => false,
                Decision::Known(PlpgsqlConversion::Text { fails: false }) => true,
                _ => continue,
            };
            let name = plpgsql
                .function()
                .datums
                .get(assignment.target)
                .and_then(|datum| datum.name());
            let (Some(name), Some(target), Some(source)) = (
                name,
                format_type(catalog, &Type::Named(target.clone())),
                format_type(catalog, &assignment.source),
            ) else {
                continue;
            };
            let how = if through_text {
                format!(
                    "There is no assignment cast from {source} to {target}, so PL/pgSQL converts the value through its text each time."
                )
            } else {
                format!("PL/pgSQL casts the value from {source} to {target} each time.")
            };
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    assignment.range,
                    markup! {
                        "Variable "<Emphasis>{name}</Emphasis>" is of type "{target}" but the value is of type "{source}"."
                    },
                )
                .detail(None, how)
                .note("Give the variable the type of the value, or compute the value in the type of the variable."),
            );
        }
        diagnostics
    }
}
