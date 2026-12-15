use pgls_query::protobuf::PLpgSqlStmtRollback;

use super::prelude::*;

/// Emits `ROLLBACK [AND CHAIN]`.
pub(super) fn emit_plpgsql_stmt_rollback(e: &mut EventEmitter, n: &PLpgSqlStmtRollback) {
    emit_keyword(e, "ROLLBACK");
    if n.chain {
        e.space();
        emit_keywords(e, "AND CHAIN");
    }
}
