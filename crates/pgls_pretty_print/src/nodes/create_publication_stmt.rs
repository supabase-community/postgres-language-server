use pgls_query::protobuf::CreatePublicationStmt;

use super::prelude::*;

pub(super) fn emit_create_publication_stmt(e: &mut EventEmitter, n: &CreatePublicationStmt) {
    e.group_start();

    e.token(TokenKind::CREATE_KW);
    e.space();
    e.token(TokenKind::PUBLICATION_KW);
    e.space();
    emit_identifier_maybe_quoted(e, &n.pubname);

    if n.for_all_tables {
        e.space();
        e.token(TokenKind::FOR_KW);
        e.space();
        e.token(TokenKind::ALL_KW);
        e.space();
        e.token(TokenKind::TABLES_KW);
    } else if !n.pubobjects.is_empty() {
        e.line(LineType::SoftOrSpace);
        e.token(TokenKind::FOR_KW);
        e.space();
        // Through `emit_node`, like ALTER PUBLICATION, so that each object takes its comments.
        emit_comma_separated_list(e, &n.pubobjects, emit_node);
    }

    if !n.options.is_empty() {
        e.line(LineType::SoftOrSpace);
        emit_with_options(e, &n.options);
    }

    e.group_end();
}
