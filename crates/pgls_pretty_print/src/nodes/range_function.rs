use pgls_query::protobuf::RangeFunction;

use super::prelude::*;

/// Emits a function of a `FROM` item. A cast there must keep the `CAST(...)` spelling.
fn emit_function(e: &mut EventEmitter, node: &pgls_query::Node) {
    match node.node.as_ref() {
        // Printed without emit_node, so this is the only place that can emit the comments
        // written next to the cast.
        Some(pgls_query::NodeEnum::TypeCast(type_cast)) => emit_node_with(e, node, |e, _| {
            super::emit_type_cast_as(e, type_cast, super::CastSpelling::Call)
        }),
        _ => emit_node(e, node),
    }
}

pub(super) fn emit_range_function(e: &mut EventEmitter, n: &RangeFunction) {
    e.group_start();

    if n.lateral {
        e.token(TokenKind::LATERAL_KW);
        e.space();
    }

    if n.is_rowsfrom {
        e.token(TokenKind::ROWS_KW);
        e.space();
        e.token(TokenKind::FROM_KW);
        e.space();
        e.token(TokenKind::L_PAREN);

        emit_comma_separated_list(e, &n.functions, |e, node| {
            // Each item is a List containing function + optional column definitions
            if let Some(pgls_query::NodeEnum::List(func_list)) = node.node.as_ref() {
                if let [first, rest @ ..] = func_list.items.as_slice() {
                    // Emit the function call (first item)
                    emit_function(e, first);

                    // Emit column definitions if present (items after first)
                    // Check that there are actual non-empty column definitions
                    let col_defs: Vec<pgls_query::Node> = rest
                        .iter()
                        .filter(|item| item.node.is_some())
                        .cloned()
                        .collect();
                    if !col_defs.is_empty() {
                        e.space();
                        e.token(TokenKind::AS_KW);
                        e.space();
                        emit_parenthesized_list(e, &col_defs, emit_node);
                    }
                }
            } else {
                emit_function(e, node);
            }
        });

        e.token(TokenKind::R_PAREN);
    } else {
        // Simple function call - Functions contains a single List with one function
        if let Some(first) = n.functions.first() {
            // For non-ROWS FROM, functions[0] is the List containing the function
            if let Some(pgls_query::NodeEnum::List(func_list)) = first.node.as_ref() {
                if let Some(function) = func_list.items.first() {
                    emit_function(e, function);
                }
            } else {
                emit_function(e, first);
            }
        }
    }

    if n.ordinality {
        e.line(LineType::SoftOrSpace);
        e.token(TokenKind::WITH_KW);
        e.space();
        e.token(TokenKind::ORDINALITY_KW);
    }

    // Handle alias and coldeflist
    // For RangeFunction, when we have both alias and coldeflist:
    // Correct syntax: func(...) AS aliasname (col1 type1, col2 type2, ...)
    if let Some(ref alias) = n.alias {
        if !n.coldeflist.is_empty() {
            // Has both alias and coldeflist - emit alias name first, then coldeflist
            e.line(LineType::SoftOrSpace);
            e.token(TokenKind::AS_KW);
            e.space();
            emit_identifier_maybe_quoted(e, &alias.aliasname);
            // Allow line break before column definition list for narrow widths
            e.line(LineType::SoftOrSpace);
            e.group_start();
            e.token(TokenKind::L_PAREN);
            e.line(LineType::Soft);
            e.indent_start();
            emit_comma_separated_list(e, &n.coldeflist, emit_node);
            e.indent_end();
            e.line(LineType::Soft);
            e.token(TokenKind::R_PAREN);
            e.group_end();
        } else {
            // Just alias with potential colnames - use emit_alias
            e.line(LineType::SoftOrSpace);
            super::emit_alias(e, alias);
        }
    } else if !n.coldeflist.is_empty() {
        // No alias but has coldeflist - emit with AS
        e.space();
        e.token(TokenKind::AS_KW);
        e.line(LineType::SoftOrSpace);
        e.group_start();
        e.token(TokenKind::L_PAREN);
        e.line(LineType::Soft);
        e.indent_start();
        emit_comma_separated_list(e, &n.coldeflist, emit_node);
        e.indent_end();
        e.line(LineType::Soft);
        e.token(TokenKind::R_PAREN);
        e.group_end();
    }

    e.group_end();
}
