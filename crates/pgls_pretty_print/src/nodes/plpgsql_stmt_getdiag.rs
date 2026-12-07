use pgls_query::protobuf::PLpgSqlStmtGetdiag;

use super::prelude::*;

/// Emits `GET [STACKED] DIAGNOSTICS target = item, ...`.
pub(super) fn emit_plpgsql_stmt_getdiag(e: &mut EventEmitter, n: &PLpgSqlStmtGetdiag) {
    emit_keyword(e, "GET");
    if n.is_stacked {
        e.space();
        emit_keyword(e, "STACKED");
    }
    e.space();
    emit_keyword(e, "DIAGNOSTICS");
    e.indent_start();
    for (index, item) in n.diag_items.iter().enumerate() {
        if index > 0 {
            e.token(TokenKind::COMMA);
        }
        super::emit_plpgsql_diag_item(e, item);
    }
    e.indent_end();
}
