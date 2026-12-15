use pgls_query::{PLpgSqlExprSql, protobuf::PLpgSqlStmtAssign};

use super::prelude::*;

/// Emits `target := value`. A value with clauses, `x := a FROM t`, stays as written.
pub(super) fn emit_plpgsql_stmt_assign(e: &mut EventEmitter, n: &PLpgSqlStmtAssign) {
    let Some(expr) = &n.expr else {
        debug_assert!(false, "assignment without an expression");
        return;
    };
    let sql = expr.sql();
    let (target, values) = match &sql {
        PLpgSqlExprSql::Assignment { target, value } => (target, value.select_list_values()),
        _ => {
            emit_verbatim(e, &expr.query);
            return;
        }
    };
    match values.as_deref() {
        Some([value]) => {
            e.token(TokenKind::IDENT(target.to_string()));
            e.space();
            e.token(TokenKind::IDENT(":=".to_string()));
            e.space();
            emit_node(e, value);
        }
        _ => emit_verbatim(e, &expr.query),
    }
}
