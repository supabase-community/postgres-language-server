use pgls_query::protobuf::CreateExtensionStmt;

use super::prelude::*;

pub(super) fn emit_create_extension_stmt(e: &mut EventEmitter, n: &CreateExtensionStmt) {
    e.group_start();

    e.token(TokenKind::CREATE_KW);
    e.space();
    e.token(TokenKind::EXTENSION_KW);
    e.space();

    if n.if_not_exists {
        emit_if_not_exists(e);
        e.space();
    }

    emit_identifier_maybe_quoted(e, &n.extname);

    if !n.options.is_empty() {
        e.line(LineType::SoftOrSpace);
        e.token(TokenKind::WITH_KW);

        for opt in &n.options {
            let Some(NodeEnum::DefElem(def)) = opt.node.as_ref() else {
                emit_node(e, opt);
                continue;
            };
            e.space();
            emit_extension_option(e, def);
        }
    }

    e.group_end();
}

/// Emit a CREATE EXTENSION option.
/// Options use keyword syntax (no equals sign):
///   SCHEMA schema_name
///   VERSION 'version'
///   CASCADE
fn emit_extension_option(e: &mut EventEmitter, def: &pgls_query::protobuf::DefElem) {
    emit_with_comments_at(e, def.location, |e| {
        match def.defname.as_str() {
            "schema" => {
                e.token(TokenKind::SCHEMA_KW);
                if let Some(ref arg) = def.arg {
                    e.space();
                    // Schema name is a String node - emit_node dispatches to
                    // emit_string which uses emit_identifier_maybe_quoted
                    emit_node(e, arg);
                }
            }
            "new_version" => {
                e.token(TokenKind::VERSION_KW);
                if let Some(ref arg) = def.arg {
                    e.space();
                    // Version must be a quoted string literal
                    if let Some(NodeEnum::String(s)) = &arg.node {
                        emit_string_literal(e, s);
                    } else {
                        emit_node(e, arg);
                    }
                }
            }
            "cascade" => {
                e.token(TokenKind::CASCADE_KW);
            }
            _ => {
                // Fallback for unknown options
                emit_keyword(e, &def.defname);
                if let Some(ref arg) = def.arg {
                    e.space();
                    emit_node(e, arg);
                }
            }
        }
    });
}
