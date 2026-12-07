use pgls_query::protobuf::{FetchDirection, FetchStmt, PLpgSqlStmtFetch};

use super::prelude::*;

/// Emits `FETCH [direction FROM] cursor INTO target` or `MOVE [direction FROM] cursor`.
pub(super) fn emit_plpgsql_stmt_fetch(e: &mut EventEmitter, n: &PLpgSqlStmtFetch) {
    emit_keyword(e, if n.is_move { "MOVE" } else { "FETCH" });
    if emit_direction(e, n) {
        e.space();
        emit_keyword(e, "FROM");
    }
    e.space();
    emit_plpgsql_target(e, n.curvar);
    if !n.is_move {
        e.line(LineType::SoftOrSpace);
        emit_plpgsql_into(e, n.target_dno, Strictness::NotStrict);
    }
}

/// Emits the direction of `FETCH` and `MOVE`, and whether it wrote one, which `FROM` then
/// follows. A count is an expression, the counts of the words are in `how_many`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3197
fn emit_direction(e: &mut EventEmitter, n: &PLpgSqlStmtFetch) -> bool {
    let direction = n.direction();
    if let Some(count) = &n.expr {
        let keyword = match direction {
            FetchDirection::FetchForward => "FORWARD",
            FetchDirection::FetchBackward => "BACKWARD",
            FetchDirection::FetchAbsolute => "ABSOLUTE",
            FetchDirection::FetchRelative => "RELATIVE",
            FetchDirection::Undefined => {
                debug_assert!(false, "FETCH count without a direction");
                return false;
            }
        };
        e.space();
        emit_keyword(e, keyword);
        e.space();
        emit_plpgsql_expr(e, count);
        return true;
    }
    let words = match (direction, n.how_many) {
        (FetchDirection::FetchForward, 1) => return false,
        (FetchDirection::FetchBackward, 1) => "PRIOR",
        (FetchDirection::FetchAbsolute, 1) => "FIRST",
        (FetchDirection::FetchAbsolute, -1) => "LAST",
        (FetchDirection::FetchForward, FetchStmt::ALL) => "ALL",
        (FetchDirection::FetchBackward, FetchStmt::ALL) => "BACKWARD ALL",
        (direction, how_many) => {
            debug_assert!(false, "no FETCH direction {direction:?} {how_many}");
            return false;
        }
    };
    e.space();
    emit_keywords(e, words);
    true
}
