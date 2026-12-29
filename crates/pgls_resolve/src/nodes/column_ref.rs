use pgls_query::{NameParts, Node, NodeEnum, protobuf::ColumnRef};

use super::Resolver;
use crate::{
    FindingKind, Reference, VariableConflict,
    lookups::LookupKind,
    resolver::FunctionName,
    scope::{
        ColumnLookup, Item, find_column, find_column_item, find_item, find_qualified_item,
        has_opaque_items, is_system_column, may_be_output_name,
    },
};
use pgls_catalog::typing::Type;
use pgls_catalog::{TypeInfo, TypeKind};

/// Reports a column reference that matches no column, or columns of several FROM items, and a
/// qualifier that matches no FROM item. Port of the lookups of [`transformColumnRef`]:
/// [`colNameToVar`] for unqualified names, [`refnameNamespaceItem`] and [`scanNSItemForColumn`]
/// for qualified ones, with the errors of [`errorMissingColumn`] and [`errorMissingRTE`].
///
/// [`transformColumnRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L509
/// [`colNameToVar`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L930
/// [`refnameNamespaceItem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L134
/// [`scanNSItemForColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L720
/// [`errorMissingColumn`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L3803
/// [`errorMissingRTE`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L3732
pub(super) fn resolve_column_ref(r: &mut Resolver, n: &ColumnRef) {
    // `*` and `t.*`
    if n.star_qualifier().is_some() {
        return;
    }
    let Some(names) = NameParts::of(&n.fields) else {
        return;
    };

    match names.as_slice() {
        [name] => resolve_unqualified_column(r, name, n.location),
        [qualifier, name] => resolve_qualified_column(r, qualifier, name, n.location),
        [schema, relation, name] => {
            // `schema.table.column`, if `schema.table` is an unaliased item.
            let item = find_qualified_item(r.levels(), &[*schema, *relation]);
            // `label.record.field` in PL/pgSQL, or `function.param.field`.
            if item.is_none()
                && let Some((declared, 2)) = r.function_qualified_name(&[schema, relation, name])
            {
                r.record_function_name(declared, n.location, 2);
                r.record_label(&[schema, relation, name], n.location);
                let row = r.function_name_row_type(declared);
                r.record_field(declared, row.as_ref(), name, n.location, 2);
                r.check_field(row, relation, name, n.location);
                return;
            }
            if r.is_plpgsql_qualifier(schema) {
                return;
            }
            let reference = column_reference(r, item, name, n.location);
            let missing = item.is_some_and(|item| item.has_column(name) == Some(false));
            record(r, reference);
            if missing && !r.may_be_function_call(name) {
                r.report(
                    FindingKind::UnknownColumn {
                        relation: Some(format!("{schema}.{relation}")),
                        column: (*name).to_owned(),
                    },
                    n.location,
                );
            }
        }
        _ => {}
    }
}

/// In PL/pgSQL, a name that is both a variable and a column resolves as `#variable_conflict`
/// says ([`plpgsql_pre_column_ref`], [`plpgsql_post_column_ref`]).
///
/// [`plpgsql_pre_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1167
/// [`plpgsql_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1183
fn resolve_unqualified_column(r: &mut Resolver, name: &str, location: i32) {
    let declared = r.function_name(name);
    // `use_variable` resolves a variable before looking for columns.
    if let Some(declared) = declared
        && r.variable_conflict() == VariableConflict::UseVariable
    {
        r.record_function_name(declared, location, 1);
        return;
    }
    let lookup = find_column(r.levels(), name);
    record_column_lookup(r, name, location, &lookup);
    match lookup {
        ColumnLookup::Output => {}
        ColumnLookup::Found => {
            if let Some(declared) = declared
                && r.variable_conflict() == VariableConflict::Error
            {
                // An alias may not be in scope.
                if declared != FunctionName::Alias && r.reports_variable_conflicts() {
                    let relations = find_column_item(r.levels(), name)
                        .and_then(|item| item.name.clone())
                        .into_iter()
                        .collect();
                    r.report(
                        FindingKind::VariableConflict {
                            name: name.to_owned(),
                            relations,
                        },
                        location,
                    );
                }
                return;
            }
            let reference = column_reference(r, find_column_item(r.levels(), name), name, location);
            record(r, reference);
        }
        ColumnLookup::Unknown => {}
        ColumnLookup::Ambiguous { level } => {
            let candidates = r
                .levels()
                .get(level)
                .map(|level| level.items_with_column(name))
                .unwrap_or_default();
            r.report(
                FindingKind::AmbiguousColumn {
                    column: name.to_owned(),
                    candidates,
                },
                location,
            );
        }
        ColumnLookup::NotFound => {
            // A whole-row reference to a FROM item, or a parameter or variable of the function.
            let is_item = find_item(r.levels(), name).is_some();
            let opaque = has_opaque_items(r.levels());
            if let Some(declared) = declared {
                // A column of an item with unknown columns would take precedence, or conflict.
                if !is_item && !opaque {
                    r.record_function_name(declared, location, 1);
                }
                return;
            }
            if is_item || opaque {
                return;
            }
            r.report(
                FindingKind::UnknownColumn {
                    relation: None,
                    column: name.to_owned(),
                },
                location,
            );
        }
    }
}

/// PL/pgSQL reads `record.field` and `label.variable` as its own, whether or not the record has
/// the field ([`resolve_column_ref`]), so a column of the same qualified name is ambiguous as
/// `#variable_conflict` says, like an unqualified one, see [`resolve_unqualified_column`].
///
/// A qualifier that names no FROM item, record or composite parameter is a missing FROM item
/// ([`transformColumnRef`], [`errorMissingRTE`]), also if it names a scalar variable or
/// parameter, which PL/pgSQL skips when more names follow, or a label whose block has no
/// variable of the name, which PL/pgSQL doesn't find either ([`plpgsql_ns_lookup`]).
///
/// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
/// [`transformColumnRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L509
/// [`errorMissingRTE`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L3732
/// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
fn resolve_qualified_column(r: &mut Resolver, qualifier: &str, name: &str, location: i32) {
    // PL/pgSQL reads `label.variable` and `record.field` too, before or after columns.
    let plpgsql_qualifier = r.is_plpgsql_qualifier(qualifier);
    if let Some(item) = find_item(r.levels(), qualifier) {
        if plpgsql_qualifier
            && r.variable_conflict() == VariableConflict::Error
            && item.has_column(name) == Some(true)
            && r.reports_variable_conflicts()
            && r.is_plpgsql_qualified_name(qualifier, name)
        {
            r.report(
                FindingKind::VariableConflict {
                    name: format!("{qualifier}.{name}"),
                    relations: item.name.clone().into_iter().collect(),
                },
                location,
            );
            return;
        }
        // A missing column makes PL/pgSQL look for a variable, and a column that is also one is
        // ambiguous, unless columns take precedence.
        if plpgsql_qualifier
            && (r.variable_conflict() != VariableConflict::UseColumn
                || item.has_column(name) != Some(true))
        {
            return;
        }
        let reference = column_reference(r, Some(item), name, location);
        let missing = item.has_column(name) == Some(false);
        record(r, reference);
        if missing && !r.may_be_function_call(name) {
            r.report(
                FindingKind::UnknownColumn {
                    relation: Some(qualifier.to_owned()),
                    column: name.to_owned(),
                },
                location,
            );
        }
        return;
    }

    // Postgres also reads `a.b` as field `b` of the composite column `a`, or as the function
    // call `b(a)`.
    if find_column(r.levels(), qualifier) != ColumnLookup::NotFound || has_opaque_items(r.levels())
    {
        return;
    }

    // `label.variable` or `function.param`, or a field of a record or of a composite parameter.
    match r.function_qualified_name(&[qualifier, name]) {
        Some((FunctionName::Alias, _)) => return,
        Some((declared, 2)) => {
            r.record_function_name(declared, location, 2);
            r.record_label(&[qualifier, name], location);
            return;
        }
        Some((declared, _)) => {
            let row = r.function_name_row_type(declared);
            // The lookup matches any parameter, whose type it doesn't know, and PL/pgSQL skips a
            // scalar one.
            let composite = row
                .as_ref()
                .is_some_and(|row| row.kind == Some(TypeKind::Composite));
            if composite || !r.is_scalar_plpgsql_name(declared) {
                r.record_function_name(declared, location, 1);
                r.record_field(declared, row.as_ref(), name, location, 1);
                r.check_field(row, qualifier, name, location);
                return;
            }
        }
        None => {}
    }
    // The name of a SQL function, a variable or parameter that may be a record, or a common
    // table expression that isn't in FROM.
    if r.function
        .is_some_and(|function| function.plpgsql.is_none() && function.function_name == qualifier)
        || r.function_name(qualifier)
            .is_some_and(|declared| !r.is_scalar_plpgsql_name(declared))
        || r.ctes().iter().any(|cte| cte.name == qualifier)
    {
        return;
    }

    r.report(
        FindingKind::MissingFromClauseEntry {
            name: qualifier.to_owned(),
        },
        location,
    );
}

/// Records the column reference `n` as a column lookup if it is a single name that Postgres looks
/// up as a column, see [`record_column_lookup`].
pub(crate) fn record_column_ref_lookup(r: &mut Resolver, n: &ColumnRef) {
    if !r.collects_lookups() {
        return;
    }
    if let Some([name]) = NameParts::of(&n.fields).as_ref().map(NameParts::as_slice) {
        let lookup = find_column(r.levels(), name);
        record_column_lookup(r, name, n.location, &lookup);
    }
}

/// Records the unqualified name `name` as a column lookup, when lookups are being collected and
/// the query has relations, unless Postgres resolves it to something else. [`colNameToVar`]
/// looks for a column in every query level first, so a name is a column if one has it. If none
/// does, [`transformColumnRef`] reads the name as a whole row of a FROM item, and then a
/// parameter of the SQL function ([`sql_fn_post_column_ref`]). In `ORDER BY`, `GROUP BY` and
/// `DISTINCT ON`, it can be an output column instead ([`findTargetlistEntrySQL92`]). If the
/// columns of a query level are not known, a name that can be one of these is not recorded.
///
/// [`colNameToVar`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L930
/// [`transformColumnRef`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_expr.c#L509
/// [`sql_fn_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L353
/// [`findTargetlistEntrySQL92`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2006
fn record_column_lookup(r: &mut Resolver, name: &str, location: i32, lookup: &ColumnLookup) {
    if !r.collects_lookups() || r.context().single_relation {
        return;
    }
    // Without relations, a name can't be a column, and Postgres raises an error.
    if r.levels().iter().all(|level| level.items.is_empty()) {
        return;
    }
    let is_column = match lookup {
        ColumnLookup::Found | ColumnLookup::Ambiguous { .. } => true,
        ColumnLookup::Output => false,
        ColumnLookup::Unknown | ColumnLookup::NotFound => {
            find_item(r.levels(), name).is_none()
                && r.function_name(name).is_none()
                && !may_be_output_name(r.levels(), name)
        }
    };
    if is_column {
        let span = r.token_span(location);
        r.record_lookup(LookupKind::Column, name, location, span);
    }
}

/// The reference to the column `name` of `item`, if references are collected and the source of
/// the column is known.
fn column_reference(
    r: &Resolver,
    item: Option<&Item>,
    name: &str,
    location: i32,
) -> Option<Reference> {
    if !r.collects_references() {
        return None;
    }
    let (source, column) = item?.column_source(name)?;
    Some(Reference::Column {
        location,
        span: r.name_span(location),
        source,
        column,
    })
}

/// Records the reference of `item`, a bare name in ORDER BY or DISTINCT ON, if it is the name of
/// an output column that is a column of FROM under its own name: `id` in
/// `select u.id from users u order by id`. The lookup finds such a name among the output columns,
/// which are of no relation. If several entries of `targets`, the select list, have the name,
/// nothing is recorded.
pub(super) fn record_selected_column(r: &mut Resolver, item: &ColumnRef, targets: &[Node]) {
    if !r.collects_references() {
        return;
    }
    let [field] = item.fields.as_slice() else {
        return;
    };
    let Some(name) = field.string_value() else {
        return;
    };
    let mut selected = targets.iter().filter_map(|target| {
        let Some(NodeEnum::ResTarget(target)) = target.node.as_ref() else {
            return None;
        };
        let column = match target.val.as_deref()?.node.as_ref()? {
            NodeEnum::ColumnRef(column) => Some(column),
            _ => None,
        };
        let own_name = column.and_then(|column| column.fields.last()?.string_value());
        match target.name.as_str() {
            "" => (own_name == Some(name)).then_some(column),
            alias => (alias == name).then_some(column.filter(|_| own_name == Some(name))),
        }
    });
    let (Some(Some(column)), None) = (selected.next(), selected.next()) else {
        return;
    };
    let source = match column.fields.as_slice() {
        [_] => find_column_item(r.levels(), name),
        [qualifier, _] => qualifier
            .string_value()
            .and_then(|qualifier| find_item(r.levels(), qualifier)),
        _ => None,
    };
    let reference = column_reference(r, source, name, item.location);
    record(r, reference);
}

impl Resolver<'_> {
    /// Reports `name` if it is no field of the record `qualifier`, a parameter or variable of
    /// the function whose type is `row`, a composite type whose fields the catalog knows.
    /// PL/pgSQL raises `record "r" has no field "x"` when it runs the statement
    /// ([`exec_eval_datum`]), and a SQL function finds no such column ([`ParseComplexProjection`]).
    /// System columns and names of functions are left out.
    ///
    /// [`exec_eval_datum`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5288
    /// [`ParseComplexProjection`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L1967
    fn check_field(&mut self, row: Option<TypeInfo>, qualifier: &str, name: &str, location: i32) {
        let Some(fields) = row.and_then(|row| row.attributes) else {
            return;
        };
        if fields.iter().any(|field| field.name == name)
            || is_system_column(name)
            || self.may_be_function_call(name)
        {
            return;
        }
        self.report(
            FindingKind::UnknownColumn {
                relation: Some(qualifier.to_owned()),
                column: name.to_owned(),
            },
            location,
        );
    }

    /// The type of the qualified name `names` if the function certainly reads it as its own:
    /// a variable or parameter qualified with the label of its block or the function's name, or
    /// a field of a record or composite parameter whose type is certain, see
    /// [`Self::function_qualified_name`]. No FROM item or column may take the first name.
    pub(crate) fn function_field_type(&self, names: &[&str]) -> Option<Type> {
        let levels = self.levels();
        let [first, ..] = names else {
            return None;
        };
        if find_item(levels, first).is_some()
            || find_qualified_item(levels, names.get(..2)?).is_some()
            || find_column(levels, first) != ColumnLookup::NotFound
            || has_opaque_items(levels)
        {
            return None;
        }
        let (declared, used) = self.function_qualified_name(names)?;
        if used == names.len() {
            return self.function_name_type(declared);
        }
        let field = names.get(used).filter(|_| used + 1 == names.len())?;
        let fields = self.function_name_row_type(declared)?.attributes?;
        fields.into_iter().find(|column| column.name == *field)?.ty
    }
}

fn record(r: &mut Resolver, reference: Option<Reference>) {
    if let Some(reference) = reference {
        r.record(reference);
    }
}
