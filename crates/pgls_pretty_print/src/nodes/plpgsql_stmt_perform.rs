use pgls_query::protobuf::PLpgSqlStmtPerform;

use super::prelude::*;
use crate::emitter::LayoutEvent;

/// Emits `PERFORM ...`, which PL/pgSQL keeps as `SELECT ...`: the `SELECT` with its first keyword
/// replaced.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L896
pub(super) fn emit_plpgsql_stmt_perform(e: &mut EventEmitter, n: &PLpgSqlStmtPerform) {
    let Some(expr) = &n.expr else {
        debug_assert!(false, "PERFORM without a query");
        return;
    };
    let start = e.events.len();
    emit_plpgsql_expr(e, expr);
    let first = e
        .events
        .iter()
        .skip(start)
        .position(|event| !matches!(event, LayoutEvent::GroupStart));
    match first.and_then(|offset| e.events.get_mut(start + offset)) {
        Some(event @ LayoutEvent::Token(TokenKind::SELECT_KW)) => {
            *event = LayoutEvent::Token(TokenKind::WORD("PERFORM".to_string()));
        }
        _ => {
            e.events.truncate(start);
            emit_keyword(e, "PERFORM");
            match expr.query.strip_prefix("SELECT") {
                Some(rest) => emit_verbatim(e, rest),
                None => debug_assert!(false, "PL/pgSQL writes PERFORM as SELECT"),
            }
        }
    }
}
