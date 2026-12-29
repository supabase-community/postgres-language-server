//! `USING a, b`, the parameters of PL/pgSQL's dynamic SQL.

use pgls_query::protobuf::PLpgSqlExpr;

use crate::nodes::prelude::*;

/// Emits `USING a, b`, if there are parameters.
pub(crate) fn emit_plpgsql_using(e: &mut EventEmitter, params: &[PLpgSqlExpr]) {
    if params.is_empty() {
        return;
    }
    e.line(LineType::SoftOrSpace);
    emit_keyword(e, "USING");
    e.space();
    for (index, param) in params.iter().enumerate() {
        if index > 0 {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
        }
        emit_plpgsql_expr(e, param);
    }
}
