use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlTarget, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::{Decision, PlpgsqlConversion, Type, format_type, plpgsql_conversion};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_resolve::FindingKind;

declare_lint_rule! {
    /// An expression assigned to a column or a PL/pgSQL variable cannot be coerced to its type.
    ///
    /// Postgres raises `42804 datatype_mismatch` for these statements.
    ///
    /// In a PL/pgSQL function or `DO` block, a value that has no assignment cast to the type of
    /// the variable it is assigned to is converted through its text: the output of its type,
    /// then the input of the variable's type ([`transformPLAssignStmt`],
    /// [`get_cast_hashentry`]). The rule reports the conversions whose text the input certainly
    /// rejects, which fail with `22P02 invalid_text_representation` when they run, for every
    /// value but `NULL`, like a `boolean`, a date or a `uuid` assigned to an `int`, a row or an
    /// array to a number or a `boolean`, and a number or a date to a row or an array. It checks
    /// assignments (`x := value`), the defaults of variables, the variables of `INTO` and of a
    /// `FOR` loop over a query, and the values that `RETURN` and `RETURN NEXT` return as a scalar
    /// result.
    ///
    /// [`transformPLAssignStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2783
    /// [`get_cast_hashentry`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L7942
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table typecheck_assignment (qty integer);
    /// insert into typecheck_assignment values (timestamp '2020-01-01');
    /// ```
    ///
    /// ```sql,expect_diagnostic
    /// create function typecheck_flag(done boolean) returns int language plpgsql as $$
    /// declare
    ///   n int;
    /// begin
    ///   n := done;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create table typecheck_assignment (qty integer);
    /// insert into typecheck_assignment values (1);
    /// ```
    ///
    /// ```sql
    /// create function typecheck_flag(done boolean) returns int language plpgsql as $$
    /// declare
    ///   n int;
    /// begin
    ///   n := case when done then 1 else 0 end;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub AssignmentTypeMismatch {
        version: "0.27.0",
        name: "assignmentTypeMismatch",
        severity: Severity::Error,
        recommended: true,
        sources: &[
            RuleSource::PlpgsqlCheck("assign-cast-no-assign"),
            RuleSource::PlpgsqlCheck("assign-cast-none"),
            RuleSource::PlpgsqlCheck("composite-to-scalar"),
            RuleSource::PlpgsqlCheck("scalar-to-composite"),
        ],
    }
}

impl LinterRule for AssignmentTypeMismatch {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::StatementAndPlpgsqlFunction;

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let catalog = ctx.catalog();
        let mut diagnostics: Vec<_> = ctx.findings().filter_map(|finding| {
            let FindingKind::AssignmentMismatch { column, column_type, expr_type } = &finding.kind else { return None };
            let (Some(column_type), Some(expr_type)) = (format_type(catalog, column_type), format_type(catalog, expr_type)) else { return None };
            Some(LinterDiagnostic::new(rule_category!(), finding.span, format!("Column \"{column}\" is of type {column_type} but expression is of type {expr_type}."))
                .note("You will need to rewrite or cast the expression."))
        }).collect();

        let Some(plpgsql) = ctx.plpgsql() else {
            return diagnostics;
        };
        let file_context = ctx.file_context();
        for assignment in plpgsql.assignments(file_context) {
            let target = &assignment.target_type;
            let Decision::Known(PlpgsqlConversion::Text { fails: true }) =
                plpgsql_conversion(catalog, &assignment.source, target)
            else {
                continue;
            };
            let (Some(target), Some(source)) = (
                format_type(catalog, &Type::Named(target.clone())),
                format_type(catalog, &assignment.source),
            ) else {
                continue;
            };
            let title = match assignment.target {
                PlpgsqlTarget::Variable(dno) => {
                    let Some(name) = plpgsql
                        .function()
                        .datums
                        .get(dno)
                        .and_then(|datum| datum.name())
                    else {
                        continue;
                    };
                    markup! {
                        "Variable "<Emphasis>{name}</Emphasis>" is of type "{target}" but the value is of type "{source}"."
                    }
                    .to_owned()
                }
                PlpgsqlTarget::Result => markup! {
                    "The function returns "{target}" but the value is of type "{source}"."
                }
                .to_owned(),
            };
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    assignment.range,
                    title,
                )
                .detail(
                    None,
                    format!("There is no assignment cast from {source} to {target}, so PL/pgSQL converts the value through its text, which {target} doesn't accept. It fails when it runs."),
                )
                .note("Convert the value explicitly, or change the type of the variable or of the result."),
            );
        }
        diagnostics
    }
}
