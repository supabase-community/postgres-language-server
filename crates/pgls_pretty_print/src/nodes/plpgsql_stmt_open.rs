use pgls_query::protobuf::PLpgSqlStmtOpen;

use super::prelude::*;

/// `CURSOR_OPT_SCROLL` and `CURSOR_OPT_NO_SCROLL`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/nodes/parsenodes.h#L3381
const CURSOR_OPT_SCROLL: i32 = 0x0002;
const CURSOR_OPT_NO_SCROLL: i32 = 0x0004;

/// Emits `OPEN cursor [(arguments)]` of a bound cursor, or `OPEN cursor [[NO] SCROLL] FOR query`
/// or `... FOR EXECUTE query [USING ...]` of an unbound one.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2100
pub(super) fn emit_plpgsql_stmt_open(e: &mut EventEmitter, n: &PLpgSqlStmtOpen) {
    emit_keyword(e, "OPEN");
    e.space();
    emit_plpgsql_target(e, n.curvar);
    if let Some(argquery) = &n.argquery {
        emit_plpgsql_cursor_arguments(e, argquery);
        return;
    }
    if n.query.is_none() && n.dynquery.is_none() {
        return;
    }
    if n.cursor_options & CURSOR_OPT_NO_SCROLL != 0 {
        e.space();
        emit_keywords(e, "NO SCROLL");
    } else if n.cursor_options & CURSOR_OPT_SCROLL != 0 {
        e.space();
        emit_keyword(e, "SCROLL");
    }
    e.space();
    emit_keyword(e, "FOR");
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
        _ => debug_assert!(false, "OPEN has a query or a dynamic one"),
    }
}
