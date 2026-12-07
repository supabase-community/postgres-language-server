use pgls_query::protobuf::{PLpgSqlStmtCase, p_lpg_sql_datum};

use super::prelude::*;

/// Emits `CASE [operand] WHEN ... THEN ... [ELSE ...] END CASE`. `have_else` tells an empty `ELSE`
/// from none, which raises `CASE_NOT_FOUND`.
pub(super) fn emit_plpgsql_stmt_case(e: &mut EventEmitter, n: &PLpgSqlStmtCase) {
    e.group_start();
    emit_keyword(e, "CASE");
    // With an operand, PL/pgSQL compares it with the values of each `WHEN` through a variable it
    // adds: `"__Case__Variable_3__" IN (1, 2)`.
    // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4169
    let operand = match &n.t_expr {
        Some(t_expr) => {
            e.line(LineType::SoftOrSpace);
            emit_plpgsql_expr(e, t_expr);
            match e
                .plpgsql_datum(n.t_varno)
                .and_then(|datum| datum.node.as_ref())
            {
                Some(p_lpg_sql_datum::Node::Var(var)) => Some(var.refname.clone()),
                _ => {
                    debug_assert!(false, "the operand of CASE has no variable");
                    None
                }
            }
        }
        None => None,
    };
    e.group_end();
    e.indent_start();
    for when in &n.case_when_list {
        super::emit_plpgsql_case_when(e, when, operand.as_deref());
    }
    if n.have_else {
        e.line(LineType::Hard);
        emit_keyword(e, "ELSE");
        emit_plpgsql_stmts(e, &n.else_stmts);
    }
    e.indent_end();
    e.line(LineType::Hard);
    emit_keywords(e, "END CASE");
}
