//! Options written as a list of `DefElem`s: `WITH (...)` storage parameters, `OPTIONS (...)` of
//! foreign data wrappers, and the options of databases, sequences and roles.

use pgls_query::protobuf::{DefElem, DefElemAction};

use crate::nodes::prelude::*;

/// Emits `WITH (option = value, ...)`.
pub(crate) fn emit_with_options(e: &mut EventEmitter, options: &[Node]) {
    e.token(TokenKind::WITH_KW);
    e.space();
    emit_parenthesized_list(e, options, emit_node);
}

/// Emits an option of `CREATE DATABASE` or `ALTER DATABASE`: `name value`, or `name = DEFAULT`,
/// which has no value (`createdb_opt_name opt_equal DEFAULT`). The parser makes a word, a keyword
/// (`true`, `on`) or a string constant all a string (`opt_boolean_or_string`), so a string prints
/// as a word where it can.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11405
pub(crate) fn emit_createdb_option(e: &mut EventEmitter, n: &Node) {
    let Some(NodeEnum::DefElem(def)) = n.node.as_ref() else {
        emit_node(e, n);
        return;
    };
    match def.arg.as_ref().and_then(|arg| arg.node.as_ref()) {
        Some(NodeEnum::String(value)) => {
            emit_label_maybe_quoted(e, &def.defname);
            e.space();
            e.token(TokenKind::IDENT("=".to_string()));
            e.space();
            emit_word_or_string(e, &value.sval);
        }
        Some(_) => emit_node(e, n),
        None => {
            emit_node(e, n);
            e.space();
            e.token(TokenKind::IDENT("=".to_string()));
            e.space();
            e.token(TokenKind::DEFAULT_KW);
        }
    }
}

/// Emits an option of `EXPLAIN (...)`, `VACUUM (...)`, `CLUSTER (...)` or `REINDEX (...)`:
/// `name [value]`. The parser makes a word, a keyword (`true`, `on`) or a string constant all a
/// string (`utility_option_arg`), so a string prints as a word where it can.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11992
pub(crate) fn emit_utility_option(e: &mut EventEmitter, n: &Node) {
    let Some(NodeEnum::DefElem(def)) = n.node.as_ref() else {
        emit_node(e, n);
        return;
    };
    emit_with_comments_at(e, def.location, |e| {
        // The name is a `NonReservedWord` or `ANALYZE`, which the parser spells `analyze`. Any
        // other name was quoted, and keeps its quotes and its case.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L11986
        if def.defname != "analyze" && NamePosition::NonReservedWord.needs_quotes(&def.defname) {
            emit_identifier(e, &def.defname);
        } else {
            emit_keyword(e, &def.defname);
        }
        if let Some(ref arg) = def.arg {
            e.space();
            match arg.node.as_ref() {
                Some(NodeEnum::Boolean(b)) if b.boolval => e.token(TokenKind::TRUE_KW),
                Some(NodeEnum::Boolean(_)) => e.token(TokenKind::FALSE_KW),
                Some(NodeEnum::String(s)) => emit_word_or_string(e, &s.sval),
                _ => emit_node(e, arg),
            }
        }
    });
}

/// Emits the value of a definition option, `name = value` in CREATE OPERATOR, CREATE AGGREGATE,
/// CREATE TYPE, a text search dictionary, ... (`def_arg`). The parser makes a reserved keyword and
/// a string constant both a string, which prints as a string constant: quoted as an identifier, it
/// would be a type name. An operator (`qual_all_Op`) is a list and prints as an operator, not as a
/// list of identifiers.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L6540
pub(crate) fn emit_def_arg(e: &mut EventEmitter, arg: &Node) {
    match arg.node.as_ref() {
        Some(NodeEnum::List(list)) => emit_operator(e, &list.items),
        Some(NodeEnum::String(s)) => emit_string_literal(e, s),
        _ => emit_node(e, arg),
    }
}

/// Emits the `HANDLER` and `VALIDATOR` functions of CREATE or ALTER FOREIGN DATA WRAPPER
/// (`fdw_option`), each on a line of its own when the statement breaks. A function is a qualified
/// name (`handler_name`), not a list.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L5461
pub(crate) fn emit_fdw_functions(e: &mut EventEmitter, functions: &[Node]) {
    if functions.is_empty() {
        return;
    }
    e.indent_start();
    for function in functions {
        e.line(LineType::SoftOrSpace);
        let Some(NodeEnum::DefElem(def)) = function.node.as_ref() else {
            emit_node(e, function);
            continue;
        };
        let keyword = match def.defname.as_str() {
            "handler" => TokenKind::HANDLER_KW,
            "validator" => TokenKind::VALIDATOR_KW,
            _ => {
                emit_node(e, function);
                continue;
            }
        };
        emit_with_comments_at(e, def.location, |e| match def.arg {
            Some(ref name) => {
                e.token(keyword);
                e.space();
                emit_any_name(e, name);
            }
            None => {
                e.token(TokenKind::NO_KW);
                e.space();
                e.token(keyword);
            }
        });
    }
    e.indent_end();
}

/// Emits `OPTIONS (option 'value', ...)` of a foreign data wrapper, server, table or user mapping.
pub(crate) fn emit_options_clause(e: &mut EventEmitter, options: &[Node]) {
    e.token(TokenKind::OPTIONS_KW);
    e.space();
    emit_parenthesized_list(e, options, |e, n| {
        let Some(NodeEnum::DefElem(def_elem)) = n.node.as_ref() else {
            emit_node(e, n);
            return;
        };
        emit_options_def_elem(e, def_elem);
    });
}

/// Emit options in OPTIONS clause (e.g., for foreign data wrappers, foreign servers, COPY)
/// Syntax: [SET|ADD|DROP] name value (no equals sign)
/// For ALTER statements, defaction indicates SET/ADD/DROP prefix
pub(crate) fn emit_options_def_elem(e: &mut EventEmitter, n: &DefElem) {
    emit_with_comments_at(e, n.location, |e| {
        e.group_start();

        // Emit SET/ADD/DROP prefix for ALTER statements
        // defaction: 1=DefelemUnspec, 2=DefelemSet, 3=DefelemAdd, 4=DefelemDrop
        match n.defaction() {
            DefElemAction::DefelemSet => {
                e.token(TokenKind::SET_KW);
                e.space();
            }
            DefElemAction::DefelemAdd => {
                e.token(TokenKind::ADD_KW);
                e.space();
            }
            DefElemAction::DefelemDrop => {
                e.token(TokenKind::DROP_KW);
                e.space();
            }
            _ => {}
        }

        // Emit the option name - use maybe_quoted to preserve case for mixed-case identifiers
        if !n.defname.is_empty() {
            emit_identifier_maybe_quoted(e, &n.defname);
        }

        // For DROP, there's no value
        if n.defaction() == DefElemAction::DefelemDrop {
            e.group_end();
            return;
        }

        // Emit the option value if present (no equals sign)
        if let Some(ref arg) = n.arg {
            e.space();

            // String values and booleans in OPTIONS should be quoted as string literals
            if let Some(node_enum) = &arg.node {
                match node_enum {
                    NodeEnum::String(s) => {
                        emit_string_literal(e, s);
                    }
                    NodeEnum::Boolean(b) => {
                        // Boolean values in COPY/FDW options need to use TRUE/FALSE keywords
                        // Using lowercase 'true' would parse back as a string identifier
                        if b.boolval {
                            e.token(TokenKind::TRUE_KW);
                        } else {
                            e.token(TokenKind::FALSE_KW);
                        }
                    }
                    _ => {
                        emit_node(e, arg);
                    }
                }
            }
        }

        e.group_end();
    });
}

/// Emit role options for GRANT...WITH syntax
/// Uses `NAME TRUE` / `NAME FALSE` syntax for INHERIT, SET, ADMIN, except `ADMIN OPTION`.
pub(crate) fn emit_grant_role_option(e: &mut EventEmitter, n: &DefElem) {
    emit_with_comments_at(e, n.location, |e| {
        e.group_start();

        let defname = n.defname.as_str();

        // Check if arg is a boolean
        let is_true = n.arg.as_ref().and_then(|arg| {
            if let Some(NodeEnum::Boolean(b)) = &arg.node {
                Some(b.boolval)
            } else if let Some(NodeEnum::Integer(i)) = &arg.node {
                Some(i.ival != 0)
            } else {
                None
            }
        });

        // `grant_role_opt: ColLabel grant_role_opt_value`
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L8071
        emit_keyword_or_quoted(e, defname, NamePosition::ColLabel);

        // Emit TRUE or FALSE
        if let Some(val) = is_true {
            e.space();
            // `admin option` and `admin true` parse the same, but Postgres 15 and older only accept
            // `with admin option`.
            if val && defname.eq_ignore_ascii_case("admin") {
                e.token(TokenKind::OPTION_KW);
            } else if val {
                e.token(TokenKind::TRUE_KW);
            } else {
                e.token(TokenKind::FALSE_KW);
            }
        }

        e.group_end();
    });
}

/// Emit role options with proper SQL syntax
/// Used by CREATE ROLE, ALTER ROLE, CREATE USER, etc.
/// Role options like SUPERUSER, NOSUPERUSER, etc. use special syntax
pub(crate) fn emit_role_option(e: &mut EventEmitter, n: &DefElem) {
    emit_with_comments_at(e, n.location, |e| {
        e.group_start();

        let defname = n.defname.as_str();

        // Check if arg is a boolean
        let is_true = n.arg.as_ref().and_then(|arg| {
            if let Some(NodeEnum::Boolean(b)) = &arg.node {
                Some(b.boolval)
            } else if let Some(NodeEnum::Integer(i)) = &arg.node {
                Some(i.ival != 0)
            } else {
                None
            }
        });

        match defname {
            "superuser" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("superuser".to_string()));
                } else {
                    e.token(TokenKind::IDENT("nosuperuser".to_string()));
                }
            }
            "createdb" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("createdb".to_string()));
                } else {
                    e.token(TokenKind::IDENT("nocreatedb".to_string()));
                }
            }
            "createrole" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("createrole".to_string()));
                } else {
                    e.token(TokenKind::IDENT("nocreaterole".to_string()));
                }
            }
            "inherit" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::INHERIT_KW);
                } else {
                    e.token(TokenKind::IDENT("noinherit".to_string()));
                }
            }
            "canlogin" | "login" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("login".to_string()));
                } else {
                    e.token(TokenKind::IDENT("nologin".to_string()));
                }
            }
            "isreplication" | "replication" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("replication".to_string()));
                } else {
                    e.token(TokenKind::IDENT("noreplication".to_string()));
                }
            }
            "bypassrls" => {
                if is_true.unwrap_or(true) {
                    e.token(TokenKind::IDENT("bypassrls".to_string()));
                } else {
                    e.token(TokenKind::IDENT("nobypassrls".to_string()));
                }
            }
            "connectionlimit" => {
                e.token(TokenKind::CONNECTION_KW);
                e.space();
                e.token(TokenKind::LIMIT_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "password" => {
                if n.arg.is_none() {
                    e.token(TokenKind::PASSWORD_KW);
                    e.space();
                    e.token(TokenKind::NULL_KW);
                } else {
                    e.token(TokenKind::PASSWORD_KW);
                    if let Some(ref arg) = n.arg {
                        e.space();
                        // Password values must be single-quoted strings
                        if let Some(NodeEnum::String(s)) = &arg.node {
                            emit_string_literal(e, s);
                        } else {
                            emit_node(e, arg);
                        }
                    }
                }
            }
            "encryptedPassword" | "unencryptedPassword" => {
                e.token(TokenKind::PASSWORD_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    // Password values must be single-quoted strings
                    if let Some(NodeEnum::String(s)) = &arg.node {
                        emit_string_literal(e, s);
                    } else {
                        emit_node(e, arg);
                    }
                }
            }
            "validUntil" => {
                e.token(TokenKind::VALID_KW);
                e.space();
                e.token(TokenKind::UNTIL_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    // VALID UNTIL values must be single-quoted strings
                    if let Some(NodeEnum::String(s)) = &arg.node {
                        emit_string_literal(e, s);
                    } else {
                        emit_node(e, arg);
                    }
                }
            }
            "rolemembers" => {
                e.token(TokenKind::ROLE_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "adminmembers" => {
                e.token(TokenKind::ADMIN_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "addroleto" => {
                e.token(TokenKind::IN_KW);
                e.space();
                e.token(TokenKind::ROLE_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "sysid" => {
                e.token(TokenKind::SYSID_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            _ => {
                // Fallback for unknown role options
                if !n.defname.is_empty() {
                    emit_keyword(e, &n.defname);
                }
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
        }

        e.group_end();
    });
}

/// Emit sequence options with proper SQL syntax
/// Used by CREATE SEQUENCE and ALTER SEQUENCE
pub(crate) fn emit_sequence_option(e: &mut EventEmitter, n: &DefElem) {
    emit_with_comments_at(e, n.location, |e| {
        e.group_start();

        let defname = n.defname.as_str();

        match defname {
            "increment" => {
                e.token(TokenKind::INCREMENT_KW);
                e.space();
                e.token(TokenKind::BY_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "minvalue" => {
                if let Some(ref arg) = n.arg {
                    e.token(TokenKind::MINVALUE_KW);
                    e.space();
                    emit_node(e, arg);
                } else {
                    e.token(TokenKind::NO_KW);
                    e.space();
                    e.token(TokenKind::MINVALUE_KW);
                }
            }
            "maxvalue" => {
                if let Some(ref arg) = n.arg {
                    e.token(TokenKind::MAXVALUE_KW);
                    e.space();
                    emit_node(e, arg);
                } else {
                    e.token(TokenKind::NO_KW);
                    e.space();
                    e.token(TokenKind::MAXVALUE_KW);
                }
            }
            "start" => {
                e.token(TokenKind::START_KW);
                e.space();
                e.token(TokenKind::WITH_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "restart" => {
                e.token(TokenKind::RESTART_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    e.token(TokenKind::WITH_KW);
                    e.space();
                    emit_node(e, arg);
                }
            }
            "cache" => {
                e.token(TokenKind::CACHE_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            "cycle" => {
                let cycles = n.arg.as_ref().and_then(|arg| match arg.node.as_ref() {
                    Some(NodeEnum::Boolean(boolean)) => Some(boolean.boolval),
                    Some(NodeEnum::Integer(integer)) => Some(integer.ival != 0),
                    _ => None,
                });

                if cycles.unwrap_or(false) {
                    e.token(TokenKind::CYCLE_KW);
                } else {
                    e.token(TokenKind::NO_KW);
                    e.space();
                    e.token(TokenKind::CYCLE_KW);
                }
            }
            "owned_by" => {
                e.token(TokenKind::OWNED_KW);
                e.space();
                e.token(TokenKind::BY_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    // `table.column`
                    emit_any_name(e, arg);
                }
            }
            "sequence_name" => {
                e.token(TokenKind::SEQUENCE_KW);
                e.space();
                e.token(TokenKind::NAME_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_any_name(e, arg);
                }
            }
            "as" => {
                e.token(TokenKind::AS_KW);
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
            _ => {
                // Fallback to default behavior for unknown sequence options
                if !n.defname.is_empty() {
                    e.token(TokenKind::IDENT(n.defname.clone()));
                }
                if let Some(ref arg) = n.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
        }

        e.group_end();
    });
}
