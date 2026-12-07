//! The arguments of a bound cursor in `OPEN` and `FOR ... IN cursor`.

use pgls_query::{PLpgSqlExprSql, protobuf::PLpgSqlExpr};

use crate::nodes::prelude::*;

/// Emits `(a, b)` or `(k := a)`, which PL/pgSQL keeps as the select list `a, b` or `a AS k`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
pub(crate) fn emit_plpgsql_cursor_arguments(e: &mut EventEmitter, argquery: &PLpgSqlExpr) {
    let PLpgSqlExprSql::Select(select) = argquery.sql() else {
        debug_assert!(false, "PL/pgSQL keeps cursor arguments as a select list");
        return;
    };
    e.token(TokenKind::L_PAREN);
    for (index, target) in select.target_list.iter().enumerate() {
        let Some(NodeEnum::ResTarget(target)) = &target.node else {
            debug_assert!(false, "a select list holds targets");
            continue;
        };
        if index > 0 {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
        }
        if !target.name.is_empty() {
            emit_plpgsql_name(e, &target.name);
            e.space();
            e.token(TokenKind::IDENT(":=".to_string()));
            e.space();
        }
        match &target.val {
            Some(value) => emit_node(e, value),
            None => debug_assert!(false, "a cursor argument has a value"),
        }
    }
    e.token(TokenKind::R_PAREN);
}
