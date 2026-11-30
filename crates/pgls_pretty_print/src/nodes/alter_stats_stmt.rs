use pgls_query::protobuf::AlterStatsStmt;

use super::prelude::*;

pub(super) fn emit_alter_stats_stmt(e: &mut EventEmitter, n: &AlterStatsStmt) {
    e.group_start();

    e.token(TokenKind::ALTER_KW);
    e.space();
    e.token(TokenKind::STATISTICS_KW);
    e.space();

    // IF EXISTS
    if n.missing_ok {
        emit_if_exists(e);
        e.space();
    }

    // Statistics name
    emit_dot_separated_list(e, &n.defnames);

    e.line(LineType::SoftOrSpace);
    e.token(TokenKind::SET_KW);
    e.space();
    e.token(TokenKind::STATISTICS_KW);
    e.space();
    match n.stxstattarget.as_deref() {
        Some(target) => emit_node(e, target),
        // `DEFAULT` parses to no target:
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L3135
        None => e.token(TokenKind::DEFAULT_KW),
    }

    e.group_end();
}
