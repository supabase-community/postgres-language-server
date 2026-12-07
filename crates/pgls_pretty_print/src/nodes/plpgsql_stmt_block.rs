use pgls_query::protobuf::PLpgSqlStmtBlock;

use super::prelude::*;

/// Emits `[<<label>>] [DECLARE ...] BEGIN ... [EXCEPTION ...] END [label]`. The variables the block
/// declares are those of `initvarnos` but the arguments of its cursors.
pub(super) fn emit_plpgsql_stmt_block(e: &mut EventEmitter, n: &PLpgSqlStmtBlock) {
    emit_plpgsql_label(e, &n.label);
    let declared: Vec<_> = n
        .initvarnos
        .iter()
        .copied()
        .filter(|dno| !e.is_plpgsql_cursor_argument(*dno))
        .filter_map(|dno| e.plpgsql_datum(dno).cloned())
        .collect();
    if !declared.is_empty() {
        emit_keyword(e, "DECLARE");
        e.indent_start();
        for datum in &declared {
            e.line(LineType::Hard);
            emit_plpgsql_datum(e, datum);
        }
        e.indent_end();
        e.line(LineType::Hard);
    }
    emit_keyword(e, "BEGIN");
    emit_plpgsql_stmts(e, &n.body);
    if let Some(exceptions) = &n.exceptions {
        super::emit_plpgsql_exception_block(e, exceptions);
    }
    e.line(LineType::Hard);
    emit_keyword(e, "END");
    if !n.label.is_empty() {
        e.space();
        emit_plpgsql_name(e, &n.label);
    }
}
