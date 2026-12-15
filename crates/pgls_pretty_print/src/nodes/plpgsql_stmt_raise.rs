use pgls_query::protobuf::PLpgSqlStmtRaise;

use super::prelude::*;

/// The `elog_level`s of `RAISE`, with the word that sets each.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/utils/elog.h#L26
const RAISE_LEVELS: &[(i32, &str)] = &[
    (21, "EXCEPTION"),
    (19, "WARNING"),
    (18, "NOTICE"),
    (17, "INFO"),
    (15, "LOG"),
    (14, "DEBUG"),
];

/// Emits `RAISE;`, which raises the current error again, or `RAISE level` with a condition or a
/// message and its parameters, and `USING` options.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L1810
pub(super) fn emit_plpgsql_stmt_raise(e: &mut EventEmitter, n: &PLpgSqlStmtRaise) {
    emit_keyword(e, "RAISE");
    let rethrows = n.condname.is_empty()
        && n.message.is_empty()
        && n.params.is_empty()
        && n.options.is_empty();
    if rethrows {
        return;
    }
    match RAISE_LEVELS
        .iter()
        .find(|(level, _)| *level == n.elog_level)
    {
        Some((_, level)) => {
            e.space();
            emit_keyword(e, level);
        }
        None => debug_assert!(false, "unknown RAISE level {}", n.elog_level),
    }
    if !n.condname.is_empty() {
        e.space();
        emit_plpgsql_condition(e, &n.condname);
    } else if !n.message.is_empty() {
        e.space();
        emit_single_quoted_str(e, &n.message);
        for param in &n.params {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
            emit_plpgsql_expr(e, param);
        }
    }
    if !n.options.is_empty() {
        e.line(LineType::SoftOrSpace);
        emit_keyword(e, "USING");
        e.indent_start();
        for (index, option) in n.options.iter().enumerate() {
            if index > 0 {
                e.token(TokenKind::COMMA);
            }
            super::emit_plpgsql_raise_option(e, option);
        }
        e.indent_end();
    }
}
