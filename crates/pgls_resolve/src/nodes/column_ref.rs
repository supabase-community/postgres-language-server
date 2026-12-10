use pgls_query::NameParts;
use pgls_query::protobuf::ColumnRef;

use super::Resolver;
use crate::{
    FindingKind, Reference, VariableConflict,
    lookups::LookupKind,
    plpgsql::PlpgsqlName,
    resolver::FunctionName,
    scope::{
        ColumnLookup, Item, find_column, find_column_item, find_item, find_qualified_item,
        has_opaque_items, is_system_column, may_be_output_name,
    },
};
use pgls_catalog::typing::{Type, TypeId};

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
            // `label.record.field` in PL/pgSQL.
            if r.is_plpgsql_qualifier(schema) {
                return;
            }
            // `schema.table.column`, if `schema.table` is an unaliased item.
            let item = find_qualified_item(r.levels(), &[*schema, *relation]);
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
        r.record_function_name(declared, location);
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
                    r.record_function_name(declared, location);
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
/// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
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

    if let Some(scope) = r.plpgsql() {
        // `label.variable`, also with the function's name as label.
        if let Some(index) = scope.labelled_variable(qualifier, name) {
            r.record_variable(index, location);
            return;
        }
        // A field of a record variable, or a label other than the function's name, whose
        // parameters are looked up below.
        let function_name = r.function.map(|function| function.function_name.as_str());
        match scope.lookup(qualifier) {
            Some(PlpgsqlName::Variable(index)) => {
                if r.collects_references() {
                    r.record(Reference::Variable {
                        location,
                        span: r.token_span(location),
                        index,
                    });
                }
                let row = scope.row_type(index, r.catalog, r.search_path);
                r.check_field(row.as_ref(), qualifier, name, location);
                return;
            }
            // An alias of a parameter.
            Some(PlpgsqlName::Param(index)) => {
                let param = r.function.and_then(|function| function.params.get(index));
                let row = match param.and_then(|param| param.type_in(r.catalog, r.search_path)) {
                    Some(Type::Named(id)) => Some(id),
                    _ => None,
                };
                r.check_field(row.as_ref(), qualifier, name, location);
                return;
            }
            Some(PlpgsqlName::Alias) => return,
            None if scope.has_label(qualifier) && function_name != Some(qualifier) => return,
            None => {}
        }
    }

    if let Some(function) = r.function {
        // `function_name.parameter`
        if function.function_name == qualifier {
            if let Some(index) = r.function_param_index(name) {
                r.record_parameter(index, location);
            }
            return;
        }
        // A field of a composite parameter.
        if let Some(param) = r.function_param(qualifier) {
            let row = match param.type_in(r.catalog, r.search_path) {
                Some(Type::Named(id)) => Some(id),
                _ => None,
            };
            r.check_field(row.as_ref(), qualifier, name, location);
            return;
        }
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

impl Resolver<'_> {
    /// Reports `name` if it is no field of the record `qualifier`, a parameter or variable of
    /// the function whose type is `row`, a composite type whose fields the catalog knows.
    /// PL/pgSQL raises `record "r" has no field "x"` when it runs the statement
    /// ([`exec_eval_datum`]), and a SQL function finds no such column ([`ParseComplexProjection`]).
    /// System columns and names of functions are left out.
    ///
    /// [`exec_eval_datum`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L5288
    /// [`ParseComplexProjection`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_func.c#L1967
    fn check_field(&mut self, row: Option<&TypeId>, qualifier: &str, name: &str, location: i32) {
        let Some(fields) = row.and_then(|row| self.catalog.type_by_id(row).found()?.attributes)
        else {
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

    /// The type of `qualifier.name` if PL/pgSQL certainly reads it as the field `name` of the
    /// record variable `qualifier`, whose type is certain, see
    /// [`crate::PlpgsqlScope::row_type`]: no FROM item or column takes the name, and no block
    /// label.
    pub(crate) fn plpgsql_field_type(&self, qualifier: &str, name: &str) -> Option<Type> {
        let levels = self.levels();
        if find_item(levels, qualifier).is_some()
            || find_column(levels, qualifier) != ColumnLookup::NotFound
            || has_opaque_items(levels)
        {
            return None;
        }
        let scope = self.plpgsql()?;
        if scope.labelled_variable(qualifier, name).is_some() {
            return None;
        }
        let Some(PlpgsqlName::Variable(index)) = scope.lookup(qualifier) else {
            return None;
        };
        let row = scope.row_type(index, self.catalog, self.search_path)?;
        let fields = self.catalog.type_by_id(&row).found()?.attributes?;
        fields.into_iter().find(|field| field.name == name)?.ty
    }
}

fn record(r: &mut Resolver, reference: Option<Reference>) {
    if let Some(reference) = reference {
        r.record(reference);
    }
}
