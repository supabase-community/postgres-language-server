//! The statements of a PL/pgSQL block, branch, loop or handler.

use pgls_query::protobuf::PLpgSqlStmt;

use crate::nodes::prelude::*;

/// Emits statements each on its own line, one level in, without the ones PL/pgSQL adds, which
/// have no line. `NULL;` stands for none: PL/pgSQL drops the statement.
pub(crate) fn emit_plpgsql_stmts(e: &mut EventEmitter, stmts: &[PLpgSqlStmt]) {
    e.indent_start();
    let mut written = stmts.iter().filter(|stmt| stmt.lineno() != 0).peekable();
    if written.peek().is_none() {
        e.line(LineType::Hard);
        emit_keyword(e, "NULL");
        e.token(TokenKind::SEMICOLON);
    }
    for stmt in written {
        e.line(LineType::Hard);
        emit_plpgsql_stmt(e, stmt);
    }
    e.indent_end();
}
