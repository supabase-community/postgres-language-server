use pgls_query::protobuf::PLpgSqlStmtForc;

use super::prelude::*;

/// Emits `FOR r IN cursor [(arguments)] LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_forc(e: &mut EventEmitter, n: &PLpgSqlStmtForc) {
    emit_plpgsql_label(e, &n.label);
    emit_plpgsql_for(e, n.var_dno, |e| {
        emit_plpgsql_target(e, n.curvar);
        if let Some(argquery) = &n.argquery {
            emit_plpgsql_cursor_arguments(e, argquery);
        }
    });
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
