use pgls_query::{
    PLpgSqlExprSql,
    protobuf::{PLpgSqlCaseWhen, PLpgSqlExpr},
};

use super::prelude::*;

/// `RAW_PARSE_PLPGSQL_EXPR`, the `parse_mode` of an expression.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/include/parser/parser.h#L42
const RAW_PARSE_PLPGSQL_EXPR: i32 = 2;

/// Emits `WHEN ... THEN ...` of a `CASE` statement. With an `operand`, the name of the variable
/// PL/pgSQL compares the values with, the expression is `"operand" IN (values)`, and the values are
/// written.
pub(super) fn emit_plpgsql_case_when(
    e: &mut EventEmitter,
    n: &PLpgSqlCaseWhen,
    operand: Option<&str>,
) {
    e.line(LineType::Hard);
    e.group_start();
    emit_keyword(e, "WHEN");
    e.space();
    match (&n.expr, operand) {
        (Some(expr), Some(operand)) => {
            let values = expr
                .query
                .strip_prefix(&format!("\"{operand}\" IN ("))
                .and_then(|values| values.strip_suffix(')'));
            match values {
                Some(values) => emit_values(e, values),
                None => {
                    debug_assert!(false, "a WHEN of CASE with an operand compares with IN");
                    emit_verbatim(e, &expr.query);
                }
            }
        }
        (Some(expr), None) => emit_plpgsql_expr(e, expr),
        (None, _) => debug_assert!(false, "WHEN without an expression"),
    }
    e.space();
    emit_keyword(e, "THEN");
    e.group_end();
    emit_plpgsql_stmts(e, &n.stmts);
}

/// Emits the values of a `WHEN` of a `CASE` statement with an operand, `1, 2`.
fn emit_values(e: &mut EventEmitter, values: &str) {
    let expr = PLpgSqlExpr {
        query: values.to_string(),
        parse_mode: RAW_PARSE_PLPGSQL_EXPR,
        ..Default::default()
    };
    let PLpgSqlExprSql::Select(select) = expr.sql() else {
        return emit_verbatim(e, values);
    };
    let Some(values) = select.select_list_values() else {
        return emit_verbatim(e, &expr.query);
    };
    for (index, value) in values.into_iter().enumerate() {
        if index > 0 {
            e.token(TokenKind::COMMA);
            e.line(LineType::SoftOrSpace);
        }
        emit_node(e, value);
    }
}
