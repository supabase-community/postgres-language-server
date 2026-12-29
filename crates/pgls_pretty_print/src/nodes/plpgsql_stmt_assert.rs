use pgls_query::protobuf::PLpgSqlStmtAssert;

use super::prelude::*;

/// Emits `ASSERT condition [, message]`.
pub(super) fn emit_plpgsql_stmt_assert(e: &mut EventEmitter, n: &PLpgSqlStmtAssert) {
    emit_keyword(e, "ASSERT");
    e.space();
    match &n.cond {
        Some(cond) => emit_plpgsql_expr(e, cond),
        None => debug_assert!(false, "ASSERT without a condition"),
    }
    if let Some(message) = &n.message {
        e.token(TokenKind::COMMA);
        e.line(LineType::SoftOrSpace);
        emit_plpgsql_expr(e, message);
    }
}
