//! The value of `RETURN` and `RETURN NEXT`.

use pgls_query::protobuf::PLpgSqlExpr;

use crate::nodes::prelude::*;

/// Emits the value of `RETURN` and `RETURN NEXT`: an expression, a variable, which PL/pgSQL keeps
/// as its number, or nothing, also in a function with output parameters, where it returns them.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3355
pub(crate) fn emit_plpgsql_return_value(
    e: &mut EventEmitter,
    expr: Option<&PLpgSqlExpr>,
    retvarno: i32,
) {
    if let Some(expr) = expr {
        e.space();
        emit_plpgsql_expr(e, expr);
    } else if retvarno >= 0 && retvarno != e.plpgsql_out_param_varno() {
        e.space();
        emit_plpgsql_target(e, retvarno);
    }
}
