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
            emit_aggregate_args(e, &n.args);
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

fn emit_aggregate_args(e: &mut EventEmitter, args: &[Node]) {
    // Aggregate args can have ORDER BY for ordered-set aggregates
    // The args list is: [direct_args..., sentinel_int, order_by_args...]
    // where sentinel_int indicates the number of direct args
    // A negative integer means ORDER BY args follow, positive is a type count

    let mut first = true;
    let mut i = 0;

    while let Some(arg) = args.get(i) {
        match arg.node.as_ref() {
            Some(NodeEnum::TypeName(type_name)) => {
                if !first {
                    emit_list_comma(e, Some(arg), ListSeparatorSpacing::SoftOrSpace);
                }
                super::emit_type_name(e, type_name);
                first = false;
            }
            Some(NodeEnum::Integer(int_node)) => {
                // An integer signals ORDER BY boundary
                // Positive integer followed by more args means ORDER BY
                // Negative integers are skipped
                if int_node.ival >= 0 && i + 1 < args.len() {
                    // There are more args after this, so emit ORDER BY
                    e.space();
                    e.token(TokenKind::ORDER_KW);
                    e.space();
                    e.token(TokenKind::BY_KW);
                    e.space();
                    first = true; // Reset for ORDER BY args
                }
                // else: skip the integer sentinel
            }
            None => {
                // A None node in aggregate args represents * (any type)
                // e.g., CREATE AGGREGATE my_agg (*)
                if !first {
                    emit_list_comma(e, None, ListSeparatorSpacing::SoftOrSpace);
                }
                e.token(TokenKind::IDENT("*".to_string()));
                first = false;
            }
            Some(_) => {
                if !first {
                    emit_list_comma(e, Some(arg), ListSeparatorSpacing::SoftOrSpace);
                }
                emit_node(e, arg);
                first = false;
            }
        }
        i += 1;
    }
}
