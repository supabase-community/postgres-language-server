use pgls_query::protobuf::PLpgSqlStmtWhile;

use super::prelude::*;

/// Emits `WHILE ... LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_while(e: &mut EventEmitter, n: &PLpgSqlStmtWhile) {
    emit_plpgsql_label(e, &n.label);
    match &n.cond {
        Some(cond) => emit_plpgsql_header(e, "WHILE", cond, "LOOP"),
        None => debug_assert!(false, "WHILE without a condition"),
    }
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
