use pgls_query::protobuf::PLpgSqlStmtIf;

use super::prelude::*;

/// Emits `IF ... THEN ... [ELSIF ...] [ELSE ...] END IF`. An empty `ELSE` is no `ELSE` to PL/pgSQL.
pub(super) fn emit_plpgsql_stmt_if(e: &mut EventEmitter, n: &PLpgSqlStmtIf) {
    match &n.cond {
        Some(cond) => emit_plpgsql_header(e, "IF", cond, "THEN"),
        None => debug_assert!(false, "IF without a condition"),
    }
    emit_plpgsql_stmts(e, &n.then_body);
    for elsif in &n.elsif_list {
        super::emit_plpgsql_if_elsif(e, elsif);
    }
    if !n.else_body.is_empty() {
        e.line(LineType::Hard);
        emit_keyword(e, "ELSE");
        emit_plpgsql_stmts(e, &n.else_body);
    }
    e.line(LineType::Hard);
    emit_keywords(e, "END IF");
}
