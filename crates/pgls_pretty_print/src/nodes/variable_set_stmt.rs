use pgls_query::protobuf::VariableSetStmt;

use super::prelude::*;

/// Emit a SET statement argument
/// Special handling: AConst with string values should be emitted as unquoted identifiers
fn emit_set_arg(e: &mut EventEmitter, node: &Node) {
    if let Some(NodeEnum::AConst(a_const)) = &node.node
        && let Some(pgls_query::protobuf::a_const::Val::Sval(s)) = &a_const.val
    {
        // In SET statements, simple identifiers like schema names are stored as string constants
        // but should be emitted without quotes. A value that an unquoted word cannot spell keeps
        // its quotes: unquoted, `SET datestyle = German` would set `german`.
        e.group_start();
        emit_word_or_string(e, &s.sval);
        e.group_end();
        return;
    }

    // For all other cases (numbers, typed constants, etc.),
    // use the normal emission. The value is a constant, so an interval is `interval '1' hour`.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1848
    super::emit_constant(e, node);
}

pub(super) fn emit_variable_set_stmt(e: &mut EventEmitter, n: &VariableSetStmt) {
    e.group_start();
    emit_variable_set_stmt_inner(e, n);
    e.group_end();
}

fn emit_variable_set_stmt_inner(e: &mut EventEmitter, n: &VariableSetStmt) {
    // Handle different kinds of SET statements
    // kind 1 = VAR_SET_VALUE (most common)
    // kind 2 = VAR_SET_DEFAULT
    // kind 3 = VAR_SET_CURRENT
    // kind 4 = VAR_SET_MULTI
    // kind 5 = VAR_RESET
    // kind 6 = VAR_RESET_ALL

    if n.kind == 5 {
        // VAR_RESET - emit RESET variable_name
        e.token(TokenKind::RESET_KW);
        e.space();
        emit_variable_name(e, &n.name);
        return;
    } else if n.kind == 6 {
        // VAR_RESET_ALL - emit RESET ALL
        e.token(TokenKind::RESET_KW);
        e.space();
        e.token(TokenKind::ALL_KW);
        return;
    }

    // Emit SET keyword for other variants
    e.token(TokenKind::SET_KW);

    // The keywords have no node, so the comments written before them lead the first node of the
    // statement, its first value or transaction mode.
    let first = n.args.first();

    // Emit LOCAL if applicable
    if n.is_local {
        emit_comments_before_set_keyword(e, "local", first);
        e.space();
        e.token(TokenKind::LOCAL_KW);
    }

    // `SET TIME ZONE` takes a single value and no keyword such as `zone`, so it is only kept where
    // it was written. The grammar sets `jumble_args` for that spelling, not for `SET timezone = ...`.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1709
    let time_zone = n.jumble_args && n.name.eq_ignore_ascii_case("timezone");

    // The first keyword of the spellings whose keywords this emitter writes back.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L1631-L1650
    let first_keyword = match n.name.to_lowercase().as_str() {
        "timezone" if time_zone => Some("time"),
        "transaction" if n.kind == 4 => Some("transaction"),
        "session characteristics" if n.kind == 4 => Some("session"),
        _ => None,
    };
    if let Some(keyword) = first_keyword {
        emit_comments_before_set_keyword(e, keyword, first);
    }

    e.space();

    if n.kind == 1 {
        // Handle special PostgreSQL SET variants
        match n.name.to_lowercase().as_str() {
            "timezone" if time_zone => {
                e.token(TokenKind::TIME_KW);
                emit_comments_before_set_keyword(e, "zone", first);
                e.space();
                e.token(TokenKind::ZONE_KW);
            }
            "catalog" => {
                e.token(TokenKind::CATALOG_KW);
            }
            "names" => {
                // SET NAMES is parsed with name="names"
                e.token(TokenKind::NAMES_KW);
            }
            "client_encoding" => {
                // SET client_encoding should stay as client_encoding
                e.token(TokenKind::IDENT(n.name.clone()));
            }
            "role" => {
                e.token(TokenKind::ROLE_KW);
            }
            "session_authorization" => {
                e.token(TokenKind::SESSION_KW);
                e.space();
                e.token(TokenKind::AUTHORIZATION_KW);
            }
            "transaction_isolation" => {
                e.token(TokenKind::TRANSACTION_KW);
                e.space();
                e.token(TokenKind::ISOLATION_KW);
                e.space();
                e.token(TokenKind::LEVEL_KW);
            }
            _ => {
                // Generic variable name - may contain dots and special chars
                emit_variable_name(e, &n.name);
            }
        }

        // Emit value assignment
        if !n.args.is_empty() {
            // Determine whether to use = or TO or nothing
            // SESSION AUTHORIZATION uses no connector (just space)
            // SET TIME ZONE uses no connector (just space before value)
            // Most special variables use TO
            // Generic variables use =
            let uses_to = matches!(
                n.name.to_lowercase().as_str(),
                "catalog"
                    | "names"
                    | "client_encoding"
                    | "role"
                    | "transaction_isolation"
                    | "search_path"
            );

            let no_connector = time_zone || n.name.eq_ignore_ascii_case("session_authorization");

            e.space();
            if !no_connector {
                if uses_to {
                    e.token(TokenKind::TO_KW);
                } else {
                    e.token(TokenKind::IDENT("=".to_string()));
                }
                e.space();
            }
            // For SET statements, string constants should be emitted as identifiers (no quotes)
            // unless they're actual quoted strings in the original
            emit_comma_separated_list(e, &n.args, |e, arg| {
                // Only keywords precede the value of a spelling with `jumble_args`, such as
                // `SET TIME ZONE`, and a comma precedes every later value. After a name, a comment
                // leading the first value may have been written before the name, `SET -- x\n a =
                // b`, and taking it would move it past the name: such a statement is refused.
                if n.jumble_args || !first.is_some_and(|first| std::ptr::eq(first, arg)) {
                    emit_node_with(e, arg, |e, _| emit_set_arg(e, arg));
                } else {
                    emit_set_arg(e, arg);
                }
            });
        }
    } else if n.kind == 2 {
        // VAR_SET_DEFAULT
        // Special case: SET SESSION AUTHORIZATION DEFAULT (no TO keyword)
        if n.name.to_lowercase() == "session_authorization" {
            e.token(TokenKind::SESSION_KW);
            e.space();
            e.token(TokenKind::AUTHORIZATION_KW);
            e.space();
            e.token(TokenKind::DEFAULT_KW);
        } else {
            // Determine whether to use = or TO
            let uses_to = matches!(
                n.name.to_lowercase().as_str(),
                "timezone"
                    | "catalog"
                    | "names"
                    | "client_encoding"
                    | "role"
                    | "transaction_isolation"
                    | "search_path"
            );

            emit_variable_name(e, &n.name);
            e.space();
            if uses_to {
                e.token(TokenKind::TO_KW);
            } else {
                e.token(TokenKind::IDENT("=".to_string()));
            }
            e.space();
            e.token(TokenKind::DEFAULT_KW);
        }
    } else if n.kind == 3 {
        // VAR_SET_CURRENT
        emit_variable_name(e, &n.name);
        e.space();
        e.token(TokenKind::FROM_KW);
        e.space();
        e.token(TokenKind::CURRENT_KW);
    } else if n.kind == 4 {
        // VAR_SET_MULTI - used for SET TRANSACTION/SESSION CHARACTERISTICS
        // name = "TRANSACTION" or "SESSION CHARACTERISTICS" or "TRANSACTION SNAPSHOT"
        // args = list of DefElems with transaction options, or a string for SNAPSHOT
        if n.name.to_uppercase() == "SESSION CHARACTERISTICS" {
            // Special syntax: SET SESSION CHARACTERISTICS AS TRANSACTION ...
            e.token(TokenKind::SESSION_KW);
            emit_comments_before_set_keyword(e, "characteristics", first);
            e.space();
            emit_keyword(e, "characteristics");
            emit_comments_before_set_keyword(e, "as", first);
            e.space();
            e.token(TokenKind::AS_KW);
            emit_comments_before_set_keyword(e, "transaction", first);
            e.space();
            e.token(TokenKind::TRANSACTION_KW);

            // Emit transaction options from args (DefElems) with soft line breaks
            for arg in &n.args {
                if let Some(NodeEnum::DefElem(def)) = &arg.node {
                    e.line(crate::emitter::LineType::SoftOrSpace);
                    emit_transaction_option(e, def);
                }
            }
        } else if n.name.to_uppercase() == "TRANSACTION SNAPSHOT" {
            // SET TRANSACTION SNAPSHOT 'snapshot_id'
            e.token(TokenKind::TRANSACTION_KW);
            e.space();
            emit_keyword(e, "snapshot");
            e.space();
            // The snapshot id is in args as a string
            if let Some(first) = n.args.first() {
                emit_node(e, first);
            }
        } else {
            // SET TRANSACTION
            e.token(TokenKind::TRANSACTION_KW);

            // Emit transaction options from args (DefElems) with soft line breaks
            for arg in &n.args {
                if let Some(NodeEnum::DefElem(def)) = &arg.node {
                    e.line(crate::emitter::LineType::SoftOrSpace);
                    emit_transaction_option(e, def);
                }
            }
        }
    } else {
        // Other variants
        emit_variable_name(e, &n.name);
    }
}

/// Emits the comments written before `keyword`, which lead `first`, the first node of the
/// statement. Call it right before the space that precedes the keyword.
fn emit_comments_before_set_keyword(e: &mut EventEmitter, keyword: &str, first: Option<&Node>) {
    if let Some(first) = first {
        emit_comments_before_keyword(e, keyword, first);
    }
}

/// Emit a transaction option from a DefElem (used in SET TRANSACTION)
fn emit_transaction_option(e: &mut EventEmitter, def: &pgls_query::protobuf::DefElem) {
    // The statement emits its transaction modes itself rather than through emit_node, so this is
    // the only place that can emit the comments written next to one.
    emit_with_comments_at(e, def.location, |e| emit_transaction_option_tokens(e, def));
}

fn emit_transaction_option_tokens(e: &mut EventEmitter, def: &pgls_query::protobuf::DefElem) {
    match def.defname.as_str() {
        "transaction_isolation" => {
            e.token(TokenKind::ISOLATION_KW);
            e.space();
            e.token(TokenKind::LEVEL_KW);
            e.space();
            // Value is the isolation level name
            if let Some(ref arg) = def.arg
                && let Some(NodeEnum::AConst(a_const)) = &arg.node
                && let Some(pgls_query::protobuf::a_const::Val::Sval(s)) = &a_const.val
            {
                // Emit the isolation level as uppercase keywords
                let level = s.sval.to_uppercase();
                match level.as_str() {
                    "SERIALIZABLE" => {
                        e.token(TokenKind::SERIALIZABLE_KW);
                    }
                    "REPEATABLE READ" => {
                        e.token(TokenKind::REPEATABLE_KW);
                        e.space();
                        e.token(TokenKind::READ_KW);
                    }
                    "READ COMMITTED" => {
                        e.token(TokenKind::READ_KW);
                        e.space();
                        e.token(TokenKind::COMMITTED_KW);
                    }
                    "READ UNCOMMITTED" => {
                        e.token(TokenKind::READ_KW);
                        e.space();
                        e.token(TokenKind::UNCOMMITTED_KW);
                    }
                    _ => {
                        e.token(TokenKind::IDENT(level));
                    }
                }
            }
        }
        "transaction_read_only" => {
            // arg is boolean: true = READ ONLY, false = READ WRITE
            let is_read_only = if let Some(ref arg) = def.arg {
                if let Some(NodeEnum::Boolean(b)) = &arg.node {
                    b.boolval
                } else if let Some(NodeEnum::Integer(i)) = &arg.node {
                    i.ival != 0
                } else if let Some(NodeEnum::AConst(ac)) = &arg.node {
                    match &ac.val {
                        Some(pgls_query::protobuf::a_const::Val::Ival(i)) => i.ival != 0,
                        Some(pgls_query::protobuf::a_const::Val::Boolval(b)) => b.boolval,
                        _ => true,
                    }
                } else {
                    true
                }
            } else {
                true
            };
            e.token(TokenKind::READ_KW);
            e.space();
            if is_read_only {
                e.token(TokenKind::ONLY_KW);
            } else {
                e.token(TokenKind::WRITE_KW);
            }
        }
        "transaction_deferrable" => {
            // arg is boolean: true = DEFERRABLE, false = NOT DEFERRABLE
            let is_deferrable = if let Some(ref arg) = def.arg {
                if let Some(NodeEnum::Boolean(b)) = &arg.node {
                    b.boolval
                } else if let Some(NodeEnum::Integer(i)) = &arg.node {
                    i.ival != 0
                } else if let Some(NodeEnum::AConst(ac)) = &arg.node {
                    match &ac.val {
                        Some(pgls_query::protobuf::a_const::Val::Ival(i)) => i.ival != 0,
                        Some(pgls_query::protobuf::a_const::Val::Boolval(b)) => b.boolval,
                        _ => true,
                    }
                } else {
                    true
                }
            } else {
                true
            };
            if !is_deferrable {
                e.token(TokenKind::NOT_KW);
                e.space();
            }
            e.token(TokenKind::DEFERRABLE_KW);
        }
        _ => {
            // Unknown transaction option - emit as identifier
            emit_keyword(e, &def.defname);
            if let Some(ref arg) = def.arg {
                e.space();
                emit_node(e, arg);
            }
        }
    }
}
