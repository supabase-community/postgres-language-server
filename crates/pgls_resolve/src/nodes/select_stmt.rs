//! SELECT, set operations, and VALUES.

use pgls_query::{
    Node, NodeEnum,
    protobuf::{CoercionForm, SelectStmt, SetOperation},
};

use super::{
    Resolver,
    column_ref::record_selected_column,
    from_clause::resolve_from_clause,
    record_unresolved_node,
    res_target::{infer_select_list, select_list_output},
    resolve_list, resolve_node,
    with_clause::resolve_with_clause,
};
use crate::{
    column_name::values_column_name,
    expr::infer_expr,
    lookups::record_sort_by,
    output::{QueryOutput, TargetOutput},
    scope::OutputNames,
    utils::{node_location, record_enum_values, resolve_expr},
};
use pgls_catalog::typing::TypedColumn;

#[cfg(test)]
thread_local! {
    /// How many queries this thread resolved, for tests of how much work a statement takes.
    pub(crate) static RESOLVED_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Resolves a query and returns its output columns.
pub(super) fn resolve_select_stmt(r: &mut Resolver, n: &SelectStmt) -> Option<QueryOutput> {
    resolve_query(r, n, false)
}

/// Resolves the source of an INSERT, like [`resolve_select_stmt`]. Except that the rows of a
/// plain `VALUES` are not coerced to a common type, but each row to the target columns
/// ([`transformInsertStmt`]).
///
/// [`transformInsertStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L838
pub(super) fn resolve_insert_source(r: &mut Resolver, n: &SelectStmt) -> Option<QueryOutput> {
    resolve_query(r, n, true)
}

fn resolve_query(r: &mut Resolver, n: &SelectStmt, insert_source: bool) -> Option<QueryOutput> {
    #[cfg(test)]
    RESOLVED_QUERIES.with(|count| count.set(count.get() + 1));
    r.with_ctes(|r| {
        if let Some(with) = &n.with_clause {
            resolve_with_clause(r, with);
        }

        if n.op() != SetOperation::SetopNone {
            resolve_set_operation(r, n)
        } else if !n.values_lists.is_empty() {
            resolve_values(r, n, !insert_source)
        } else {
            resolve_select(r, n)
        }
    })
}

/// Set operations take their column names from the left-most query and the common type of each
/// column pair. Their ORDER BY and LIMIT reference the output columns and are not checked. Only
/// the left-most select may have an `INTO`. Port of [`transformSetOperationStmt`] and
/// [`transformSetOperationTree`].
///
/// [`transformSetOperationStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L1751
/// [`transformSetOperationTree`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L2068
fn resolve_set_operation(r: &mut Resolver, n: &SelectStmt) -> Option<QueryOutput> {
    // Every select but the left-most one is the left-most select of the right arm of a set
    // operation.
    if let Some(into) = n
        .rarg
        .as_deref()
        .and_then(SelectStmt::leftmost)
        .and_then(|select| select.into_clause.as_deref())
    {
        let location = into.rel.as_ref().map_or(-1, |rel| rel.location);
        r.report(crate::FindingKind::IntoNotOnFirstSelect, location);
    }
    let left = n
        .larg
        .as_deref()
        .and_then(|left| resolve_select_stmt(r, left));
    let right = n
        .rarg
        .as_deref()
        .and_then(|right| resolve_select_stmt(r, right));
    // ORDER BY and LIMIT see only the output columns.
    let clauses = n
        .sort_clause
        .iter()
        .chain(n.limit_offset.as_deref())
        .chain(n.limit_count.as_deref());
    for node in clauses {
        record_unresolved_node(r, node, false);
    }
    let mut output = left?;
    let left = output.columns();
    let right = right.as_ref().and_then(QueryOutput::columns);
    match (left, right) {
        (Some(left), Some(right)) if left.len() == right.len() => {
            let types: Vec<_> = left
                .into_iter()
                .zip(right)
                .map(|(left, right)| match (left.ty, right.ty) {
                    (Some(left), Some(right)) => {
                        match pgls_catalog::typing::select_common_type(r.catalog, &[left, right]) {
                            pgls_catalog::typing::Selection::Match(ty) => Some(ty),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect();
            output.set_types(types);
        }
        // The names come from the left-most select, but the types are not known.
        _ => output.clear_types(),
    }
    Some(output)
}

/// `VALUES` names its columns `column1`, `column2`, ..., and types each as the common type of
/// its rows. With `coerce`, the values are coerced to it. Port of [`transformValuesClause`].
/// A value `x.*` or `(x).*` stands for the fields of `x` ([`transformExpressionList`]), like
/// `NEW.*` in a trigger function: its columns, and the width of the output, are unknown.
///
/// [`transformValuesClause`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L1532
/// [`transformExpressionList`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_target.c#L220
fn resolve_values(r: &mut Resolver, n: &SelectStmt, coerce: bool) -> Option<QueryOutput> {
    let mut first_row = None;
    for row in &n.values_lists {
        if let Some(NodeEnum::List(row)) = &row.node {
            first_row.get_or_insert(row);
            resolve_list(r, &row.items);
        }
    }
    let first_row = first_row?;
    let targets = first_row
        .items
        .iter()
        .enumerate()
        .map(|(index, first)| {
            let star = match first.node.as_ref() {
                Some(NodeEnum::ColumnRef(column)) => column.star_qualifier().is_some(),
                Some(NodeEnum::AIndirection(indirection)) => indirection.star_qualifier().is_some(),
                _ => false,
            };
            if star {
                let location = node_location(first).unwrap_or(-1);
                return TargetOutput {
                    location,
                    entry_location: location,
                    span: None,
                    star: None,
                    columns: None,
                };
            }
            let values: Vec<Option<&NodeEnum>> = n
                .values_lists
                .iter()
                .filter_map(|row| row.node.as_ref())
                .filter_map(|row| match row {
                    NodeEnum::List(row) => row.items.get(index),
                    _ => None,
                })
                .map(|node| node.node.as_ref())
                .collect();
            let types = values
                .iter()
                .map(|value| value.and_then(|expr| infer_expr(r, expr)))
                .collect::<Option<Vec<_>>>();
            let ty = types.and_then(|types| {
                match pgls_catalog::typing::select_common_type(r.catalog, &types) {
                    pgls_catalog::typing::Selection::Match(ty) => Some(ty),
                    _ => None,
                }
            });
            if coerce {
                record_enum_values(r, values, ty.as_ref());
            }
            let location = node_location(first).unwrap_or(-1);
            TargetOutput {
                location,
                entry_location: location,
                span: None,
                star: None,
                columns: Some(vec![TypedColumn {
                    name: values_column_name(index),
                    ty,
                }]),
            }
        })
        .collect();
    Some(QueryOutput::new(targets))
}

/// A plain SELECT: its FROM clause, select list, WHERE, GROUP BY, HAVING, window and ORDER BY
/// clauses, in the order of [`transformSelectStmt`].
///
/// [`transformSelectStmt`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/analyze.c#L1389
fn resolve_select(r: &mut Resolver, n: &SelectStmt) -> Option<QueryOutput> {
    let level = resolve_from_clause(r, &n.from_clause);
    let (output, _) = r.in_level(level, |r| {
        resolve_list(r, &n.target_list);
        // Named after resolving the select list, which names its scalar subqueries.
        let mut output = select_list_output(r, &n.target_list);
        let output_names = output.output_names();
        r.set_output_names(output_names.clone());
        r.record_star_references(&output);
        for node in n.where_clause.iter().chain(&n.having_clause) {
            resolve_expr(r, node);
        }
        // In `GROUP BY`, a column of FROM takes precedence over an output column with its name,
        // unlike in `ORDER BY` and `DISTINCT ON`.
        resolve_clause_items(r, &n.group_clause, OutputNames::AfterColumns, true, &[]);
        for node in &n.group_clause {
            if let Some(expr) = node.node.as_ref()
                && !is_output_reference(expr, &output_names)
            {
                infer_expr(r, expr);
            }
        }
        resolve_clause_items(
            r,
            &n.sort_clause,
            OutputNames::BeforeColumns,
            false,
            &n.target_list,
        );
        for node in &n.sort_clause {
            if let Some(expr) = node.node.as_ref().and_then(|sort| match sort {
                NodeEnum::SortBy(sort) => sort.node.as_deref().and_then(|node| node.node.as_ref()),
                _ => Some(sort),
            }) && !is_output_reference(expr, &output_names)
            {
                infer_expr(r, expr);
            }
        }
        resolve_clause_items(
            r,
            &n.distinct_clause,
            OutputNames::BeforeColumns,
            false,
            &n.target_list,
        );
        for node in &n.distinct_clause {
            if let Some(expr) = node.node.as_ref()
                && !is_output_reference(expr, &output_names)
            {
                infer_expr(r, expr);
            }
        }
        for node in &n.window_clause {
            resolve_node(r, node);
            if let Some(NodeEnum::WindowDef(window)) = node.node.as_ref() {
                for expr in window
                    .partition_clause
                    .iter()
                    .chain(&window.order_clause)
                    .chain(window.start_offset.iter().map(|offset| offset.as_ref()))
                    .chain(window.end_offset.iter().map(|offset| offset.as_ref()))
                {
                    if let Some(expr) = expr.node.as_ref() {
                        infer_expr(r, expr);
                    }
                }
            }
        }
        for node in n.limit_offset.iter().chain(&n.limit_count) {
            resolve_expr(r, node);
        }

        infer_select_list(r, &n.target_list, &mut output);
        output
    });
    Some(output)
}

/// Resolves the items of `GROUP BY`, `ORDER BY` or `DISTINCT ON`, where an item that is a bare
/// name can be an output column, with the precedence of `output_names` ([`findTargetlistEntrySQL92`]).
/// The names in an expression are columns, like elsewhere ([`findTargetlistEntrySQL99`]). In
/// `GROUP BY` (`grouping`), the items of grouping sets and of parenthesized lists are items of
/// their own ([`flatten_grouping_sets`]). Every node of the clause is visited once, without
/// recursion. Where output columns come first, `targets` is the select list: an item that names
/// a column of it that isn't renamed references that column.
///
/// [`findTargetlistEntrySQL92`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2006
/// [`findTargetlistEntrySQL99`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2172
/// [`flatten_grouping_sets`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2258
fn resolve_clause_items(
    r: &mut Resolver,
    items: &[Node],
    output_names: OutputNames,
    grouping: bool,
    targets: &[Node],
) {
    let mut pending: Vec<&Node> = items.iter().rev().collect();
    while let Some(node) = pending.pop() {
        let item = match node.node.as_ref() {
            Some(NodeEnum::GroupingSet(set)) if grouping => {
                pending.extend(set.content.iter().rev());
                continue;
            }
            Some(NodeEnum::RowExpr(row))
                if grouping && row.row_format() == CoercionForm::CoerceImplicitCast =>
            {
                pending.extend(row.args.iter().rev());
                continue;
            }
            Some(NodeEnum::SortBy(sort)) => {
                record_sort_by(r, sort);
                match sort.node.as_deref() {
                    Some(item) => item,
                    None => continue,
                }
            }
            _ => node,
        };
        let is_bare_name = matches!(
            item.node.as_ref(),
            Some(NodeEnum::ColumnRef(column)) if matches!(column.fields.as_slice(), [field] if field.string_value().is_some())
        );
        if is_bare_name {
            r.set_output_names_visible(output_names);
        }
        resolve_node(r, item);
        r.set_output_names_visible(OutputNames::Hidden);
        if is_bare_name && let Some(NodeEnum::ColumnRef(column)) = item.node.as_ref() {
            record_selected_column(r, column, targets);
        }
    }
}

/// Bare output names and ordinal references are resolved by Postgres against the target list
/// ([`findTargetlistEntrySQL92`]).
///
/// [`findTargetlistEntrySQL92`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_clause.c#L2006
fn is_output_reference(expr: &NodeEnum, output_names: &[String]) -> bool {
    match expr {
        NodeEnum::ColumnRef(column) => match column.fields.as_slice() {
            [field] => field
                .string_value()
                .is_some_and(|name| output_names.iter().any(|output| output == name)),
            _ => false,
        },
        NodeEnum::AConst(value) => value
            .val
            .as_ref()
            .is_some_and(|value| matches!(value, pgls_query::protobuf::a_const::Val::Ival(_))),
        _ => false,
    }
}
