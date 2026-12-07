use pgls_query::protobuf::PLpgSqlExceptionBlock;

use super::prelude::*;

/// Emits `EXCEPTION` and its handlers.
pub(super) fn emit_plpgsql_exception_block(e: &mut EventEmitter, n: &PLpgSqlExceptionBlock) {
    e.line(LineType::Hard);
    emit_keyword(e, "EXCEPTION");
    e.indent_start();
    for handler in &n.exc_list {
        super::emit_plpgsql_exception(e, handler);
    }
    e.indent_end();
}
