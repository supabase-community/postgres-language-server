use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::{Type, format_type};
use pgls_catalog::{Catalog, TypeKind};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt};

declare_lint_rule! {
    /// A `FOREACH` loop of a PL/pgSQL function or `DO` block over a value that isn't an array, or with a loop variable that doesn't match its `SLICE`.
    ///
    /// `FOREACH x IN ARRAY value` fails when it runs if the value isn't an array, and if the
    /// loop variable is an array without `SLICE`, or isn't one with `SLICE`
    /// ([`exec_stmt_foreach_a`]). Postgres raises `42804 datatype_mismatch`.
    ///
    /// [`exec_stmt_foreach_a`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L3008
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function typecheck_sum(items text) returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    ///   item int;
    /// begin
    ///   foreach item in array items loop
    ///     total := total + item;
    ///   end loop;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function typecheck_sum(items int[]) returns int language plpgsql as $$
    /// declare
    ///   total int := 0;
    ///   item int;
    /// begin
    ///   foreach item in array items loop
    ///     total := total + item;
    ///   end loop;
    ///   return total;
    /// end
    /// $$;
    /// ```
    ///
    pub PlpgsqlTypeMismatch {
        version: "next",
        name: "plpgsqlTypeMismatch",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("foreach-not-array")],
    }
}

impl LinterRule for PlpgsqlTypeMismatch {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        let file_context = ctx.file_context();
        let catalog = ctx.catalog();
        let function = plpgsql.function();
        let types = plpgsql.datum_types(file_context);
        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            let Some(Stmt::StmtForeachA(foreach)) = &stmt.node else {
                continue;
            };
            let range = plpgsql.statement_range(index);
            let value = foreach
                .expr
                .as_ref()
                .and_then(|expr| plpgsql.resolved(expr, file_context))
                .filter(|value| !value.is_null())
                .and_then(|value| value.value_type());
            if let Some(value) = value
                && Self::is_array(catalog, value) == Some(false)
                && let Some(found) = format_type(catalog, value)
            {
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        range,
                        markup! { "FOREACH loops over an array, but this value is of type "{found}"." },
                    )
                    .note("Loop over an array, like one that array_agg() or string_to_array() returns."),
                );
                continue;
            }
            // The loop variable: a record or row isn't an array, a variable may be.
            let Some(dno) = usize::try_from(foreach.varno).ok() else {
                continue;
            };
            let variable_is_array = match function
                .datums
                .get(dno)
                .and_then(|datum| datum.node.as_ref())
            {
                Some(Datum::Rec(_) | Datum::Row(_)) => Some(false),
                Some(Datum::Var(_)) => types
                    .get(dno)
                    .and_then(Option::as_ref)
                    .and_then(|ty| Self::is_array(catalog, ty)),
                _ => None,
            };
            let name = function.datums.get(dno).and_then(|datum| datum.name());
            let (Some(variable_is_array), Some(name)) = (variable_is_array, name) else {
                continue;
            };
            let slice = foreach.slice;
            if slice == 0 && variable_is_array {
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        range,
                        markup! { "The loop variable "<Emphasis>{name}</Emphasis>" is an array, but FOREACH without SLICE assigns it single elements." },
                    )
                    .note("Declare the variable of the element type, or add SLICE 1 to loop over the sub-arrays."),
                );
            } else if slice > 0 && !variable_is_array {
                diagnostics.push(
                    LinterDiagnostic::new(
                        rule_category!(),
                        range,
                        markup! { "The loop variable "<Emphasis>{name}</Emphasis>" isn't an array, but FOREACH ... SLICE "{slice}" assigns it arrays." },
                    )
                    .note("Declare the variable as an array, or remove the SLICE."),
                );
            }
        }
        diagnostics
    }
}

impl PlpgsqlTypeMismatch {
    /// Whether values of `ty` are arrays that `FOREACH` can loop over ([`get_element_type`]), if
    /// that is certain. A domain over an array is unknown.
    ///
    /// [`get_element_type`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L3061
    fn is_array(catalog: &Catalog, ty: &Type) -> Option<bool> {
        match ty {
            Type::Record(_) => Some(false),
            Type::UnknownLiteral => None,
            Type::Named(id) => {
                let info = catalog.type_by_id(id).found()?;
                match info.kind? {
                    TypeKind::Domain | TypeKind::Pseudo => None,
                    _ => Some(info.element.is_some()),
                }
            }
        }
    }
}
