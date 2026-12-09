use pgls_query::protobuf::PLpgSqlStmtFors;

use super::prelude::*;

/// Emits `FOR target IN query LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_fors(e: &mut EventEmitter, n: &PLpgSqlStmtFors) {
    emit_plpgsql_label(e, &n.label);
    emit_plpgsql_for(e, n.var_dno, |e| match &n.query {
        Some(query) => emit_plpgsql_expr(e, query),
        None => debug_assert!(false, "FOR over a query without one"),
    });
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
