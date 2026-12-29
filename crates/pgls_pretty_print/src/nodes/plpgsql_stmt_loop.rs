use pgls_query::protobuf::PLpgSqlStmtLoop;

use super::prelude::*;

/// Emits `LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_loop(e: &mut EventEmitter, n: &PLpgSqlStmtLoop) {
    emit_plpgsql_label(e, &n.label);
    emit_keyword(e, "LOOP");
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
