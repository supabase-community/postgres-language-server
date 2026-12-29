use pgls_query::protobuf::RangeTableFunc;

use super::prelude::*;

pub(super) fn emit_range_table_func(e: &mut EventEmitter, n: &RangeTableFunc) {
    e.group_start();

    if n.lateral {
        e.token(TokenKind::LATERAL_KW);
        e.space();
    }

    e.token(TokenKind::XMLTABLE_KW);
    e.token(TokenKind::L_PAREN);
    // XMLNAMESPACES has no node, so the comments written before it lead the first namespace.
    if let Some(first) = n.namespaces.first() {
        emit_comments_before_keyword(e, "xmlnamespaces", first);
    }
    e.line(LineType::Soft);
    e.indent_start();

    // XMLNAMESPACES clause - emitted before row expression
    // Namespaces are stored as ResTarget nodes with name=prefix, val=URI
    if !n.namespaces.is_empty() {
        e.token(TokenKind::XMLNAMESPACES_KW);
        emit_parenthesized_list(e, &n.namespaces, |emitter, node| {
            // Each namespace is a ResTarget with val=URI, name=prefix
            // If name is empty, it's a DEFAULT namespace
            if let Some(NodeEnum::ResTarget(rt)) = node.node.as_ref() {
                if rt.name.is_empty() {
                    // DEFAULT namespace. The ResTarget is at DEFAULT and printed without
                    // emit_node, so this is the only place that can emit the comments written
                    // before DEFAULT and between DEFAULT and the URI.
                    emitter.take_leading_comments_at(rt.location);
                    emitter.token(TokenKind::DEFAULT_KW);
                    emitter.take_trailing_comments_at(rt.location);
                    emitter.space();
                    if let Some(ref val) = rt.val {
                        emit_b_expr(emitter, val);
                    }
                } else {
                    // Named namespace: 'uri' AS prefix
                    if let Some(ref val) = rt.val {
                        emit_b_expr(emitter, val);
                    }
                    emitter.space();
                    emitter.token(TokenKind::AS_KW);
                    emitter.space();
                    emit_identifier_maybe_quoted(emitter, &rt.name);
                }
            } else {
                emit_node(emitter, node);
            }
        });
        e.token(TokenKind::COMMA);
    }

    // Row expression (XPath for rows)
    // Wrap complex expressions in parentheses to keep them together
    if let Some(ref rowexpr) = n.rowexpr {
        if !n.namespaces.is_empty() {
            e.line(LineType::SoftOrSpace);
        }
        // Check if rowexpr is a complex expression that needs wrapping
        let needs_parens = matches!(
            rowexpr.node.as_ref(),
            Some(NodeEnum::AExpr(_)) | Some(NodeEnum::FuncCall(_)) | Some(NodeEnum::BoolExpr(_))
        );
        if needs_parens {
            e.token(TokenKind::L_PAREN);
        }
        emit_node(e, rowexpr);
        if needs_parens {
            e.token(TokenKind::R_PAREN);
        }
    }

    // PASSING clause (document expression)
    if let Some(ref docexpr) = n.docexpr {
        e.line(LineType::SoftOrSpace);
        e.token(TokenKind::PASSING_KW);
        e.space();
        emit_node(e, docexpr);
    }

    // COLUMNS clause
    if !n.columns.is_empty() {
        e.line(LineType::SoftOrSpace);
        e.token(TokenKind::COLUMNS_KW);
        e.indent_start();
        e.line(LineType::SoftOrSpace);
        emit_comma_separated_list(e, &n.columns, |emitter, node| {
            if let Some(NodeEnum::RangeTableFuncCol(col)) = node.node.as_ref() {
                super::emit_range_table_func_col(emitter, col);
            } else {
                emit_node(emitter, node);
            }
        });
        e.indent_end();
    }

    e.indent_end();
    e.line(LineType::Soft);
    e.token(TokenKind::R_PAREN);

    // Alias (emit_alias includes the AS keyword)
    if let Some(ref alias) = n.alias {
        e.line(LineType::SoftOrSpace);
        super::emit_alias(e, alias);
    }

    e.group_end();
}
