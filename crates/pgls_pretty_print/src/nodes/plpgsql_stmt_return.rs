use pgls_query::protobuf::PLpgSqlStmtReturn;

use super::prelude::*;

/// Emits `RETURN [value]`.
pub(super) fn emit_plpgsql_stmt_return(e: &mut EventEmitter, n: &PLpgSqlStmtReturn) {
    emit_keyword(e, "RETURN");
    emit_plpgsql_return_value(e, n.expr.as_ref(), n.retvarno);
}
