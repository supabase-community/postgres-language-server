use pgls_query::protobuf::PLpgSqlStmtForeachA;

use super::prelude::*;

/// Emits `FOREACH target [SLICE n] IN ARRAY expr LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_foreach_a(e: &mut EventEmitter, n: &PLpgSqlStmtForeachA) {
    emit_plpgsql_label(e, &n.label);
    e.group_start();
    emit_keyword(e, "FOREACH");
    e.space();
    emit_plpgsql_target(e, n.varno);
    if n.slice > 0 {
        e.space();
        emit_keyword(e, "SLICE");
        e.space();
        e.token(TokenKind::INT_NUMBER(i64::from(n.slice)));
    }
    e.space();
    emit_keywords(e, "IN ARRAY");
    e.indent_start();
    e.line(LineType::SoftOrSpace);
    match &n.expr {
        Some(expr) => emit_plpgsql_expr(e, expr),
        None => debug_assert!(false, "FOREACH without an array"),
    }
    e.indent_end();
    e.line(LineType::SoftOrSpace);
    emit_keyword(e, "LOOP");
    e.group_end();
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
