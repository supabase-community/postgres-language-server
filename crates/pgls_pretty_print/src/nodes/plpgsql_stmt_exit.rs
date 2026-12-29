use pgls_query::protobuf::PLpgSqlStmtExit;

use super::prelude::*;

/// Emits `EXIT` or `CONTINUE`, `[label] [WHEN condition]`.
pub(super) fn emit_plpgsql_stmt_exit(e: &mut EventEmitter, n: &PLpgSqlStmtExit) {
    emit_keyword(e, if n.is_exit { "EXIT" } else { "CONTINUE" });
    if !n.label.is_empty() {
        e.space();
        emit_plpgsql_name(e, &n.label);
    }
    if let Some(cond) = &n.cond {
        e.line(LineType::SoftOrSpace);
        emit_keyword(e, "WHEN");
        e.space();
        emit_plpgsql_expr(e, cond);
    }
}
