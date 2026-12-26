use pgls_query::NodeRef;
use pgls_query::protobuf::{DefElem, DefineStmt, ObjectType};

use super::prelude::*;

/// Emit collation definition (FROM clause or parenthesized options)
fn emit_collation_definition(e: &mut EventEmitter, definition: &[Node]) {
    // Check if there's a FROM element with List argument (special FROM syntax)
    // If FROM has a TypeName argument, it's the parenthesized option syntax
    let has_special_from = definition.iter().any(|def_node| {
        if let Some(pgls_query::NodeEnum::DefElem(def_elem)) = &def_node.node
            && def_elem.defname == "from"
            && let Some(ref arg) = def_elem.arg
        {
            return matches!(arg.node, Some(pgls_query::NodeEnum::List(_)));
        }
        false
    });

    if has_special_from {
        // Special FROM collation syntax: CREATE COLLATION name FROM other_collation
        for def_node in definition {
            if let Some(pgls_query::NodeEnum::DefElem(def_elem)) = &def_node.node
                && def_elem.defname == "from"
            {
                emit_comments_before_keyword(e, "from", def_node);
                e.space();
                e.token(TokenKind::FROM_KW);
                e.space();
                // The arg is a List containing String nodes with the collation name
                if let Some(ref arg) = def_elem.arg
                    && let Some(pgls_query::NodeEnum::List(list)) = &arg.node
                {
                    // Emit the strings in the list as dot-separated qualified name with quotes
                    for (i, item) in list.items.iter().enumerate() {
                        if i > 0 {
                            e.token(TokenKind::DOT);
                        }
                        if let Some(pgls_query::NodeEnum::String(s)) = &item.node {
                            emit_string_identifier(e, s);
                        } else {
                            emit_node(e, item);
                        }
                    }
                }
                // The option is at the name, and this is the only place that can emit the
                // comments written after it. A comment leading it may have been written after
                // FROM or before the new collation's name, `CREATE COLLATION -- x\n a FROM b`,
                // and is left to refuse the statement.
                e.take_trailing_comments_at(def_elem.location);
            }
        }
    } else {
        // Parenthesized options syntax - emit all options in single parentheses
        e.space();
        e.token(TokenKind::L_PAREN);
        e.indent_start();
        e.line(LineType::Soft);
        let mut first = true;
        for def_node in definition {
            if let Some(pgls_query::NodeEnum::DefElem(_)) = &def_node.node {
                if !first {
                    emit_list_comma(e, Some(def_node), ListSeparatorSpacing::SoftOrSpace);
                }
                emit_node(e, def_node);
                first = false;
            }
        }
        e.indent_end();
        e.line(LineType::Soft);
        e.token(TokenKind::R_PAREN);
    }
}

pub(super) fn emit_define_stmt(e: &mut EventEmitter, n: &DefineStmt) {
    e.group_start();

    e.token(TokenKind::CREATE_KW);

    if n.replace {
        e.space();
        emit_or_replace(e);
    }

    let kind = n.kind();

    // The object type has no node, so the comments written before it lead the first node of the
    // statement.
    if let Some(keyword) = object_type_keywords(kind).and_then(|words| words.split(' ').next())
        && let Some(location) = crate::comments::first_node_location(NodeRef::DefineStmt(n))
    {
        e.take_comments_before_keyword_at(location, &keyword.to_ascii_lowercase());
    }

    e.space();

    match object_type_keywords(kind) {
        Some(keywords) => emit_keywords(e, keywords),
        None => e.token(TokenKind::IDENT(format!("{kind:?}"))),
    }

    if n.if_not_exists {
        e.space();
        emit_if_not_exists(e);
    }

    let is_operator = kind == ObjectType::ObjectOperator;

    if !n.defnames.is_empty() {
        e.space();
        if is_operator {
            emit_operator_name(e, &n.defnames);
        } else {
            emit_dot_separated_list(e, &n.defnames);
        }
    }

    // Args (for operators/aggregates) - keep paren on same line as name
    if !n.args.is_empty() {
        e.space();
        e.token(TokenKind::L_PAREN);
        e.indent_start();
        e.line(LineType::Soft);
        if kind == ObjectType::ObjectAggregate {
            e.group_start();
            emit_aggregate_args(e, &n.args);
            e.group_end();
        } else {
            emit_comma_separated_list(e, &n.args, emit_node);
        }
        e.indent_end();
        e.line(LineType::Soft);
        e.token(TokenKind::R_PAREN);
    }

    if is_operator {
        if !n.definition.is_empty() {
            e.space();
            emit_parenthesized_list(e, &n.definition, |emitter, node| {
                if let Some(NodeEnum::DefElem(def)) = node.node.as_ref() {
                    emit_operator_def_elem(emitter, def);
                } else {
                    emit_node(emitter, node);
                }
            });
        }
    } else if kind == ObjectType::ObjectCollation && !n.definition.is_empty() {
        emit_collation_definition(e, &n.definition);
    } else if !n.definition.is_empty() {
        e.space();
        e.token(TokenKind::L_PAREN);
        e.indent_start();
        e.line(LineType::Soft);
        emit_comma_separated_list(e, &n.definition, emit_node);
        e.indent_end();
        e.line(LineType::Soft);
        e.token(TokenKind::R_PAREN);
    }

    e.group_end();
}

fn emit_operator_def_elem(e: &mut EventEmitter, def: &DefElem) {
    emit_with_comments_at(e, def.location, |e| {
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6529
        emit_keyword_or_quoted(e, &def.defname, NamePosition::ColLabel);

        if let Some(ref arg) = def.arg {
            e.space();
            e.token(TokenKind::IDENT("=".to_string()));
            e.space();
            emit_def_arg(e, arg);
        }
    });
}

/// Emits the arguments of an aggregate. The parser stores them as their list, which is missing for
/// `*`, and the number of direct arguments, which `ORDER BY` follows, or -1 without `ORDER BY`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8720
fn emit_aggregate_args(e: &mut EventEmitter, args: &[Node]) {
    let mut items: &[Node] = &[];
    let mut direct_args = None;
    for arg in args {
        match arg.node.as_ref() {
            Some(NodeEnum::List(list)) => items = &list.items,
            Some(NodeEnum::Integer(count)) => direct_args = usize::try_from(count.ival).ok(),
            _ => {}
        }
    }

    if items.is_empty() {
        e.token(TokenKind::IDENT("*".to_string()));
        return;
    }
    let Some((direct, ordered)) = direct_args.and_then(|count| items.split_at_checked(count))
    else {
        emit_comma_separated_list(e, items, emit_node);
        return;
    };
    // A `VARIADIC` direct argument requires the same aggregated argument, which the parser drops.
    let ordered = if ordered.is_empty() {
        items.last().map_or(ordered, std::slice::from_ref)
    } else {
        ordered
    };

    if !direct.is_empty() {
        emit_comma_separated_list(e, direct, emit_node);
        e.line(LineType::SoftOrSpace);
    }
    e.token(TokenKind::ORDER_KW);
    e.space();
    e.token(TokenKind::BY_KW);
    e.space();
    emit_comma_separated_list(e, ordered, emit_node);
}
