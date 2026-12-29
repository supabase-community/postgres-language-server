use pgls_query::protobuf::ReindexStmt;

use super::prelude::*;

pub(super) fn emit_reindex_stmt(e: &mut EventEmitter, n: &ReindexStmt) {
    e.group_start();

    e.token(TokenKind::REINDEX_KW);

    // Handle options (CONCURRENTLY, VERBOSE, TABLESPACE, etc.)
    if !n.params.is_empty() {
        e.space();
        emit_parenthesized_list(e, &n.params, emit_utility_option);
    }

    e.line(LineType::SoftOrSpace);

    // ReindexObjectType enum:
    // 0: Undefined
    // 1: REINDEX_OBJECT_INDEX
    // 2: REINDEX_OBJECT_TABLE
    // 3: REINDEX_OBJECT_SCHEMA
    // 4: REINDEX_OBJECT_SYSTEM
    // 5: REINDEX_OBJECT_DATABASE
    match n.kind {
        1 => e.token(TokenKind::INDEX_KW),
        2 => e.token(TokenKind::TABLE_KW),
        3 => e.token(TokenKind::SCHEMA_KW),
        4 => e.token(TokenKind::SYSTEM_KW),
        5 => e.token(TokenKind::DATABASE_KW),
        _ => e.token(TokenKind::TABLE_KW), // default
    }

    // Either relation or name is used. DATABASE and SYSTEM can have neither.
    if let Some(ref relation) = n.relation {
        e.space();
        super::emit_range_var(e, relation);
    } else if !n.name.is_empty() {
        e.space();
        emit_identifier_maybe_quoted(e, &n.name);
    }

    e.group_end();
}
