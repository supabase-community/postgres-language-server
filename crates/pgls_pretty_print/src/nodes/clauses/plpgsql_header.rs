//! The header of `IF`, `ELSIF` and `WHILE`: a keyword, a condition and a closing keyword.

use pgls_query::protobuf::PLpgSqlExpr;

use crate::nodes::prelude::*;

/// Emits `keyword <condition> closing`, like `IF x > 0 THEN`, with the condition's continuation
/// lines one level in.
pub(crate) fn emit_plpgsql_header(
    e: &mut EventEmitter,
    keyword: &str,
    condition: &PLpgSqlExpr,
    closing: &str,
) {
    e.group_start();
    emit_keyword(e, keyword);
    e.space();
    e.indent_start();
    emit_plpgsql_expr(e, condition);
    e.indent_end();
    e.space();
    emit_keyword(e, closing);
    e.group_end();
}
