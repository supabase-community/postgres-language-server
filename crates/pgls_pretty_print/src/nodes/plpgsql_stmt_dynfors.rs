use pgls_query::protobuf::PLpgSqlStmtDynfors;

use super::prelude::*;

/// Emits `FOR target IN EXECUTE query [USING ...] LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_dynfors(e: &mut EventEmitter, n: &PLpgSqlStmtDynfors) {
    emit_plpgsql_label(e, &n.label);
    emit_plpgsql_for(e, n.var_dno, |e| {
        emit_keyword(e, "EXECUTE");
        e.space();
        match &n.query {
            Some(query) => emit_plpgsql_expr(e, query),
            None => debug_assert!(false, "FOR over EXECUTE without a query"),
        }
        emit_plpgsql_using(e, &n.params);
    });
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
