use pgls_query::protobuf::PLpgSqlStmtReturnQuery;

use super::prelude::*;

/// Emits `RETURN QUERY query` or `RETURN QUERY EXECUTE query [USING ...]`.
pub(super) fn emit_plpgsql_stmt_return_query(e: &mut EventEmitter, n: &PLpgSqlStmtReturnQuery) {
    emit_keywords(e, "RETURN QUERY");
    match (&n.query, &n.dynquery) {
        (Some(query), None) => {
            e.indent_start();
            e.line(LineType::SoftOrSpace);
            emit_plpgsql_expr(e, query);
            e.indent_end();
        }
        (None, Some(dynquery)) => {
            e.space();
            emit_keyword(e, "EXECUTE");
            e.space();
            emit_plpgsql_expr(e, dynquery);
            emit_plpgsql_using(e, &n.params);
        }
        _ => debug_assert!(false, "RETURN QUERY has a query or a dynamic one"),
    }
}
