use pgls_query::{PLpgSqlExprSql, protobuf::PLpgSqlStmtExecsql};

use super::prelude::*;

/// Emits a SQL statement, with its `INTO [STRICT] target`. A `SELECT` writes `INTO` after its
/// select list, any other statement at its end: PL/pgSQL takes `INTO` from anywhere in the
/// statement.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3028
pub(super) fn emit_plpgsql_stmt_execsql(e: &mut EventEmitter, n: &PLpgSqlStmtExecsql) {
    let Some(sql) = &n.sqlstmt else {
        debug_assert!(false, "SQL statement without SQL");
        return;
    };
    let mut into = None;
    if n.into {
        let start = e.events.len();
        emit_plpgsql_into(e, n.target_dno, Strictness::of(n.strict));
        into = Some(e.events.split_off(start));
    }
    match sql.sql() {
        PLpgSqlExprSql::Statement(statement) if matches!(*statement, NodeEnum::SelectStmt(_)) => {
            e.set_select_into(into);
            emit_node_enum(e, &statement);
            into = e.take_select_into();
        }
        PLpgSqlExprSql::Statement(statement) => emit_node_enum(e, &statement),
        _ => emit_verbatim(e, &sql.query),
    }
    if let Some(into) = into {
        e.line(LineType::SoftOrSpace);
        e.events.extend(into);
    }
}
