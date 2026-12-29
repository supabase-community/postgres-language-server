use pgls_query::protobuf::PLpgSqlStmtReturnNext;

use super::prelude::*;

/// Emits `RETURN NEXT [value]`.
pub(super) fn emit_plpgsql_stmt_return_next(e: &mut EventEmitter, n: &PLpgSqlStmtReturnNext) {
    emit_keywords(e, "RETURN NEXT");
    emit_plpgsql_return_value(e, n.expr.as_ref(), n.retvarno);
}
