use pgls_query::protobuf::PLpgSqlIfElsif;

use super::prelude::*;

/// Emits `ELSIF ... THEN ...`.
pub(super) fn emit_plpgsql_if_elsif(e: &mut EventEmitter, n: &PLpgSqlIfElsif) {
    e.line(LineType::Hard);
    match &n.cond {
        Some(cond) => emit_plpgsql_header(e, "ELSIF", cond, "THEN"),
        None => debug_assert!(false, "ELSIF without a condition"),
    }
    emit_plpgsql_stmts(e, &n.stmts);
}
