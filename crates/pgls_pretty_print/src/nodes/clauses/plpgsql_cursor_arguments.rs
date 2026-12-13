//! The arguments of a bound cursor in `OPEN` and `FOR ... IN cursor`.

use pgls_query::{PLpgSqlExprSql, protobuf::PLpgSqlExpr};

use crate::nodes::prelude::*;

/// Emits `(a, b)` or `(k := a)`, which PL/pgSQL keeps as the select list `a, b` or `a AS k`.
/// PL/pgSQL checks the syntax of each argument but not of the list it builds, which may not parse:
/// `(lo from t, 2)` builds `lo from t, 2` and `(k := materialized p)` builds
/// `materialized p AS k`. Such a list stays as PL/pgSQL keeps it, which compiles to the same
/// query where each of its arguments parses alone, and else leaves the body as written.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3908
pub(crate) fn emit_plpgsql_cursor_arguments(e: &mut EventEmitter, argquery: &PLpgSqlExpr) {
    e.token(TokenKind::L_PAREN);
    let PLpgSqlExprSql::Select(select) = argquery.sql() else {
        emit_verbatim(e, &argquery.query);
        e.token(TokenKind::R_PAREN);
        return;
    };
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
