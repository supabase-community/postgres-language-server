use pgls_query::protobuf::PLpgSqlStmtDynexecute;

use super::prelude::*;

/// Emits `EXECUTE query [INTO [STRICT] target] [USING ...]`.
pub(super) fn emit_plpgsql_stmt_dynexecute(e: &mut EventEmitter, n: &PLpgSqlStmtDynexecute) {
    emit_keyword(e, "EXECUTE");
    e.space();
    match &n.query {
        Some(query) => emit_plpgsql_expr(e, query),
        None => debug_assert!(false, "EXECUTE without a query"),
    }
    if n.into {
        e.line(LineType::SoftOrSpace);
        emit_plpgsql_into(e, n.target_dno, Strictness::of(n.strict));
    }
    emit_plpgsql_using(e, &n.params);
}
