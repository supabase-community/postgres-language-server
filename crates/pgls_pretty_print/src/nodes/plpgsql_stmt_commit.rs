use pgls_query::protobuf::PLpgSqlStmtCommit;

use super::prelude::*;

/// Emits `COMMIT [AND CHAIN]`.
pub(super) fn emit_plpgsql_stmt_commit(e: &mut EventEmitter, n: &PLpgSqlStmtCommit) {
    emit_keyword(e, "COMMIT");
    if n.chain {
        e.space();
        emit_keywords(e, "AND CHAIN");
    }
}
