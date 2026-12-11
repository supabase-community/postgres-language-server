use pgls_query::NameParts;

use crate::{
    VariableConflict,
    resolver::Resolver,
    scope::{ColumnLookup, find_column, find_column_type, find_item, has_opaque_items},
};
use pgls_catalog::typing::Type;

/// The type of a column, a whole-row reference, or a parameter or variable of the function or a
/// field of one. Port of the lookups in [`transformColumnRef`] (through [`colNameToVar`] and
/// [`scanNSItemForColumn`]).
///
/// [`transformColumnRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L509
/// [`colNameToVar`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L930
/// [`scanNSItemForColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L720
pub(super) fn infer_column_ref(
    r: &mut Resolver<'_>,
    n: &pgls_query::protobuf::ColumnRef,
) -> Option<Type> {
    {
        let names = NameParts::of(&n.fields)?;
        match names.as_slice() {
            [column] => {
                let declared = r.function_name(column);
                match (declared, r.variable_conflict()) {
                    (Some(declared), VariableConflict::UseVariable) => {
                        r.function_name_type(declared)
                    }
                    // The variable, unless a column or a whole row of that name makes the
                    // reference ambiguous.
                    (Some(declared), VariableConflict::Error) => {
                        let levels = r.levels();
                        (find_column(levels, column) == ColumnLookup::NotFound
                            && find_item(levels, column).is_none()
                            && !has_opaque_items(levels))
                        .then(|| r.function_name_type(declared))
                        .flatten()
                    }
                    // A column takes precedence over a whole-row reference to a table, and both
                    // over a parameter.
                    _ => find_column_type(r.levels(), column)
                        .or_else(|| {
                            find_item(r.levels(), column).and_then(|item| {
                                item.typed_columns()
                                    .map(|columns| Type::Record(columns.to_vec()))
                            })
                        })
                        .or_else(|| r.function_name_type(declared?)),
                }
            }
            // `label.variable` or `record.field` in PL/pgSQL.
            [table, column]
                if r.is_plpgsql_qualifier(table)
                    && r.variable_conflict() != VariableConflict::UseColumn =>
            {
                r.function_field_type(&[table, column])
            }
            // A column, or else a name of the function, like a field of a composite parameter.
            [table, column] => find_item(r.levels(), table)
                .and_then(|item| item.type_of(column).flatten())
                .or_else(|| r.function_field_type(&[table, column])),
            // `label.record.field` or `function.param.field`.
            [_, _, _] => r.function_field_type(names.as_slice()),
            _ => None,
        }
    }
}
