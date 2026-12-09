use pgls_query::{NameParts, QualifiedName};
use pgls_query::{
    NodeEnum,
    protobuf::{CoercionForm, FuncCall},
};

use super::{Resolver, resolve_list, resolve_node, resolve_opt};
use crate::{
    FindingKind,
    expr::infer_expr,
    lookups::record_function,
    scope::{find_column_type, find_item},
};
use pgls_catalog::Lookup;
use pgls_catalog::TypeKind;
use pgls_catalog::typing::{Decision, Type, base_type};

pub(super) fn resolve_func_call(r: &mut Resolver, n: &FuncCall) {
    record_function(r, n);
    resolve_list(r, &n.args);
    resolve_list(r, &n.agg_order);
    if let Some(filter) = n.agg_filter.as_deref() {
        resolve_node(r, filter);
    }
    if let Some(window) = n.over.as_deref() {
        resolve_list(r, &window.partition_clause);
        resolve_list(r, &window.order_clause);
        resolve_opt(r, &window.start_offset);
        resolve_opt(r, &window.end_offset);
    }

    // SQL syntax like EXTRACT, TRIM, or AT TIME ZONE calls functions in pg_catalog.
    if n.funcformat() == CoercionForm::CoerceSqlSyntax {
        return;
    }

    let Some(QualifiedName { schema, name, .. }) = QualifiedName::of(&n.funcname) else {
        r.depends_on_file();
        return;
    };
    if let Some(schema) = schema
        && r.check_schema(schema, n.location)
    {
        return;
    }

    let arg_count = if n.agg_star { 0 } else { n.args.len() };
    let unknown_function = |name_exists| FindingKind::UnknownFunction {
        schema: schema.map(str::to_owned),
        name: name.to_owned(),
        arg_count,
        name_exists,
    };
    match r.catalog.functions(schema, name, r.search_path) {
        Lookup::Found(overloads) => {
            for overload in &overloads {
                r.uses(overload.origin);
            }
            // Ordered-set aggregates count their `WITHIN GROUP` arguments, and `VARIADIC`
            // passes an array for any number of arguments.
            if n.func_variadic || n.agg_within_group {
                return;
            }
            let accepts = overloads.iter().any(|overload| {
                overload.min_args <= arg_count
                    && overload.max_args.is_none_or(|max| arg_count <= max)
            });
            if !accepts && !may_be_field_access(r, n) && !may_be_type_coercion(r, schema, name, n) {
                r.report(unknown_function(true), n.location);
            }
        }
        Lookup::Missing => {
            if !may_be_field_access(r, n) && !may_be_type_coercion(r, schema, name, n) {
                r.report(unknown_function(false), n.location);
            }
        }
        Lookup::Unknown => r.depends_on_file(),
    }
}

/// Postgres reads a one-argument call of a type name as a cast when no function matches:
/// `inet(x)` is `x::inet`. Port of the coercion fallback in [`func_get_detail`], which finds
/// the type with [`FuncNameAsType`].
///
/// [`func_get_detail`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L1450
/// [`FuncNameAsType`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L1936
fn may_be_type_coercion(r: &Resolver, schema: Option<&str>, name: &str, n: &FuncCall) -> bool {
    let [argument] = n.args.as_slice() else {
        return false;
    };
    if n.agg_star || matches!(argument.node, Some(NodeEnum::NamedArgExpr(_))) {
        return false;
    }
    !matches!(
        r.catalog.type_(schema, name, r.search_path),
        Lookup::Missing
    )
}

/// Postgres reads `name(row)` as a field access if `row` is a whole row or any other composite
/// value: `name(t)` is the same as `t.name`, `name(t.col)` as `(t.col).name`, and
/// `name(coalesce(t))` as `(coalesce(t)).name` ([`ParseComplexProjection`], from
/// [`ParseFuncOrColumn`]).
///
/// [`ParseComplexProjection`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L1967
/// [`ParseFuncOrColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L223
fn may_be_field_access(r: &mut Resolver, n: &FuncCall) -> bool {
    let [argument] = n.args.as_slice() else {
        return false;
    };
    match argument.node.as_ref() {
        Some(NodeEnum::ColumnRef(column)) => match NameParts::of(&column.fields)
            .as_ref()
            .map(NameParts::as_slice)
        {
            // A whole row, a parameter or variable of the function, or a column that may be
            // composite.
            Some([name]) => {
                find_item(r.levels(), name).is_some()
                    || r.function_name(name).is_some()
                    || may_be_composite(r, find_column_type(r.levels(), name))
            }
            Some([table, name]) => may_be_composite(
                r,
                find_item(r.levels(), table).and_then(|item| item.type_of(name).flatten()),
            ),
            _ => true,
        },
        Some(NodeEnum::ParamRef(_) | NodeEnum::RowExpr(_) | NodeEnum::AIndirection(_)) => true,
        // Any other expression, unless it is known to be a scalar. Its findings are reported
        // with the arguments.
        Some(argument) => {
            let ty = r.without_findings(|r| infer_expr(r, argument));
            may_be_composite(r, ty)
        }
        None => false,
    }
}

/// Whether a value of this type may be a row: unless it is known to be a scalar.
fn may_be_composite(r: &Resolver, ty: Option<Type>) -> bool {
    let Some(Type::Named(id)) = ty else {
        return true;
    };
    let Decision::Known(base) = base_type(r.catalog, &id) else {
        return true;
    };
    match r.catalog.type_by_id(&base) {
        Lookup::Found(info) => !matches!(
            info.kind,
            Some(kind) if kind != TypeKind::Composite && kind != TypeKind::Pseudo
        ),
        _ => true,
    }
}
