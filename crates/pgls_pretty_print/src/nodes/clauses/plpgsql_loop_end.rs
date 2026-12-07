//! The end of the PL/pgSQL loops: the statements and `END LOOP`.

use pgls_query::protobuf::PLpgSqlStmt;

use crate::nodes::prelude::*;

/// Emits the statements of a loop and `END LOOP [label]`.
pub(crate) fn emit_plpgsql_loop_end(e: &mut EventEmitter, body: &[PLpgSqlStmt], label: &str) {
    emit_plpgsql_stmts(e, body);
    e.line(LineType::Hard);
    emit_keywords(e, "END LOOP");
    if !label.is_empty() {
        e.space();
        emit_plpgsql_name(e, label);
    }
}
