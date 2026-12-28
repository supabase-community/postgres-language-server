//! Hover for names that the resolver resolved to exactly one object.

use pgls_catalog::{Catalog, Function, FunctionInfo, Snapshot, TypeId};
use pgls_resolve::{ColumnSource, FunctionContext, Reference};
use pgls_text_size::{TextRange, TextSize};
use pgls_treesitter::context::TreesitterContext;

use crate::{
    hoverables::{DerivedColumn, Hoverable, Variable},
    hovered_node::HoveredNode,
};

/// The object that the hovered name resolves to, if one of `references` is of its kind and the
/// object is in the snapshot. `position` is the cursor in `sql`, the statement.
pub(crate) fn resolved_hoverable<'a>(
    node: &HoveredNode,
    references: &[Reference],
    snapshot: &'a Snapshot,
    sql: &str,
    position: TextSize,
) -> Option<Hoverable<'a>> {
    references
        .iter()
        .find_map(|reference| match (node, reference) {
            (HoveredNode::Function(_), Reference::Function { function, .. }) => {
                find_function(snapshot, function).map(Hoverable::Function)
            }
            // The span of a column reference includes its qualifiers, like `u` in `u.name`.
            (HoveredNode::Column(_), Reference::Column { .. }) => {
                column_of(reference, snapshot, sql, position)
            }
            (HoveredNode::Table(_), Reference::Relation { relation, .. }) => snapshot
                .tables
                .iter()
                .find(|table| table.schema == relation.schema && table.name == relation.name)
                .map(Hoverable::from),
            _ => None,
        })
}

/// Whether the node under the cursor is a whole item of ORDER BY, GROUP BY or PARTITION BY.
pub(crate) fn is_sort_or_group_key(ctx: &TreesitterContext) -> bool {
    ["order_target", "group_by", "partition_by"]
        .iter()
        .any(|clause| ctx.history_ends_with(&[clause, "object_reference", "any_identifier"]))
}

/// The column that the name at `position` in `sql`, the statement, resolves to, where the name
/// alone doesn't tell what it is: in ORDER BY and GROUP BY, it can be an output column too.
pub(crate) fn resolved_column<'a>(
    references: &[Reference],
    snapshot: &'a Snapshot,
    sql: &str,
    position: TextSize,
) -> Option<Hoverable<'a>> {
    references
        .iter()
        .find_map(|reference| column_of(reference, snapshot, sql, position))
}

/// The column that `reference` references, if `position` is on its name.
fn column_of<'a>(
    reference: &Reference,
    snapshot: &'a Snapshot,
    sql: &str,
    position: TextSize,
) -> Option<Hoverable<'a>> {
    let Reference::Column {
        source,
        column,
        span,
        ..
    } = reference
    else {
        return None;
    };
    if !span.is_some_and(|span| is_in_last_part(sql, span, position)) {
        return None;
    }
    match source {
        ColumnSource::Relation { schema, name } => snapshot
            .find_cols(&column.name, Some(name), Some(schema))
            .into_iter()
            .next()
            .map(Hoverable::Column),
        ColumnSource::Cte { .. } | ColumnSource::Subquery { .. } => Some(Hoverable::DerivedColumn(
            DerivedColumn::new(source.clone(), column),
        )),
    }
}

/// The function that a call resolves to, for statements whose names the editor grammar doesn't
/// classify, like `CALL`. On the schema of a qualified name, like `public` in
/// `call public.proc()`, the schema. `position` is the cursor in `sql`, the statement.
pub(crate) fn resolved_function<'a>(
    references: &[Reference],
    snapshot: &'a Snapshot,
    sql: &str,
    position: TextSize,
) -> Option<Hoverable<'a>> {
    references.iter().find_map(|reference| match reference {
        Reference::Function { function, span, .. } => {
            if span.is_some_and(|span| !is_in_last_part(sql, span, position)) {
                snapshot.find_schema(&function.schema).map(Hoverable::from)
            } else {
                find_function(snapshot, function).map(Hoverable::Function)
            }
        }
        _ => None,
    })
}

/// The parameter, PL/pgSQL variable or label that the name at `position` references, if one of
/// `references` is one, of `function`, the function whose body the statement is in. On the label
/// of a qualified name, like `outer` in `outer.total`, the label.
pub(crate) fn resolved_variable(
    references: &[Reference],
    function: Option<&FunctionContext>,
    sql: &str,
    position: TextSize,
) -> Option<Hoverable<'static>> {
    let function = function?;
    references
        .iter()
        .find_map(|reference| match reference {
            Reference::Parameter { span, index, .. }
                if span.is_some_and(|span| is_in_last_part(sql, span, position)) =>
            {
                Variable::parameter(function, *index)
            }
            Reference::Variable { span, index, .. }
                if span.is_some_and(|span| is_in_last_part(sql, span, position)) =>
            {
                Variable::plpgsql(function, *index)
            }
            Reference::Label { span, index, .. }
                if span.is_some_and(|span| span.contains_inclusive(position)) =>
            {
                Variable::label(function, *index)
            }
            _ => None,
        })
        .map(Hoverable::Variable)
}

/// The column of the field of a record that one of `references` references, like `price` of
/// `r.price` and of `r.price := ...`, see [`FunctionContext::plpgsql_field`]: the column of the
/// relation whose row type the record has, or else of the composite type. `function` is the
/// function whose body the statement is in, and `catalog` the catalog as the statement sees it.
pub(crate) fn resolved_field<'a>(
    references: &[Reference],
    function: Option<&FunctionContext>,
    catalog: Option<&Catalog>,
    search_path: &[String],
    snapshot: &'a Snapshot,
) -> Option<Hoverable<'a>> {
    let (function, catalog) = (function?, catalog?);
    references.iter().find_map(|reference| {
        let (row, column) = function.plpgsql_field(reference, catalog, search_path)?;
        let in_snapshot = snapshot.find_cols(&column.name, Some(&row.name), Some(&row.schema));
        let hoverable = match in_snapshot.into_iter().next() {
            Some(column) => Hoverable::Column(column),
            None => Hoverable::DerivedColumn(DerivedColumn::new(
                ColumnSource::Relation {
                    schema: row.schema,
                    name: row.name,
                },
                &column,
            )),
        };
        Some(hoverable)
    })
}

/// Whether `position` is in the last part of the qualified name at `span`, like `name` in
/// `u.name`, rather than in a qualifier.
fn is_in_last_part(sql: &str, span: TextRange, position: TextSize) -> bool {
    let Some(text) = sql.get(std::ops::Range::<usize>::from(span)) else {
        return false;
    };
    let mut quoted = false;
    let mut last_dot = None;
    for (offset, byte) in text.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b'.' if !quoted => last_dot = Some(offset),
            _ => {}
        }
    }
    let offset = usize::from(position.checked_sub(span.start()).unwrap_or_default());
    last_dot.is_none_or(|dot| offset > dot)
}

/// The snapshot function with the schema, name, and input argument types of `function`, if
/// exactly one matches.
fn find_function<'a>(snapshot: &'a Snapshot, function: &FunctionInfo) -> Option<&'a Function> {
    let signature = function.signature.as_ref()?;
    let mut candidates = snapshot.functions.iter().filter(|candidate| {
        if candidate.schema != function.schema || candidate.name != function.name {
            return false;
        }
        // The signatures of procedures include their output arguments, which `CALL` passes.
        let inputs: Vec<_> = candidate.call_arguments().collect();
        inputs.len() == signature.arguments.len()
            && inputs
                .iter()
                .zip(&signature.arguments)
                .all(|(arg, parameter)| match &parameter.ty {
                    Some(TypeId::Snapshot(id)) => arg.type_id == *id,
                    // Types created in the file get negative ids in the snapshot.
                    Some(TypeId::File(_)) => arg.type_id < 0,
                    None => true,
                })
    });
    let found = candidates.next()?;
    candidates.next().is_none().then_some(found)
}
