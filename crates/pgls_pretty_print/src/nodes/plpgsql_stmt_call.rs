use pgls_query::protobuf::PLpgSqlStmtCall;

use super::prelude::*;

/// Emits `CALL ...` or `DO ...`, which PL/pgSQL keeps as the statement.
pub(super) fn emit_plpgsql_stmt_call(e: &mut EventEmitter, n: &PLpgSqlStmtCall) {
    match &n.expr {
        Some(expr) => emit_plpgsql_expr(e, expr),
        None => debug_assert!(false, "CALL without a statement"),
    }
}
