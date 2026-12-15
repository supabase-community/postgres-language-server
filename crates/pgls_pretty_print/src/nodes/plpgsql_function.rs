use pgls_query::protobuf::{PLpgSqlFunction, PLpgSqlStmt, p_lpg_sql_stmt::Node as Stmt};

use super::prelude::*;

/// Emits the body of a PL/pgSQL function: its block and the `;` after it, without the block and
/// the `RETURN` that PL/pgSQL adds around and after it, which have no line.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
pub(crate) fn emit_plpgsql_function(e: &mut EventEmitter, n: &PLpgSqlFunction) {
    let Some(action) = &n.action else {
        debug_assert!(false, "PL/pgSQL function without a body");
        return;
    };
    let block = if action.lineno == 0 {
        let mut written = action.body.iter().filter(|stmt| stmt.lineno() != 0);
        match (written.next(), written.next()) {
            (
                Some(PLpgSqlStmt {
                    node: Some(Stmt::StmtBlock(block)),
                }),
                None,
            ) => block,
            _ => {
                debug_assert!(false, "PL/pgSQL wraps the body in one block");
                return;
            }
        }
    } else {
        action
    };
    super::emit_plpgsql_stmt_block(e, block);
    e.token(TokenKind::SEMICOLON);
}
