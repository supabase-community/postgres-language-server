use pgls_query::protobuf::PLpgSqlStmtClose;

use super::prelude::*;

/// Emits `CLOSE cursor`.
pub(super) fn emit_plpgsql_stmt_close(e: &mut EventEmitter, n: &PLpgSqlStmtClose) {
    emit_keyword(e, "CLOSE");
    e.space();
    emit_plpgsql_target(e, n.curvar);
}
