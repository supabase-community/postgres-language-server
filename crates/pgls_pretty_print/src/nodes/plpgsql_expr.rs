use pgls_query::{PLpgSqlExprSql, protobuf::PLpgSqlExpr};

use super::prelude::*;

/// Emits an expression or a statement of PL/pgSQL through the emitters of its SQL, or as written
/// when it has a comment or isn't a lone value, see [`PLpgSqlExpr::sql`].
pub(super) fn emit_plpgsql_expr(e: &mut EventEmitter, n: &PLpgSqlExpr) {
    match n.sql() {
        PLpgSqlExprSql::Statement(statement) => emit_node_enum(e, &statement),
        PLpgSqlExprSql::Select(select) => match select.select_list_values().as_deref() {
            Some([value]) => emit_node(e, value),
            _ => emit_verbatim(e, &n.query),
        },
        PLpgSqlExprSql::Assignment { .. } | PLpgSqlExprSql::Written(_) => {
            emit_verbatim(e, &n.query);
        }
    }
}
