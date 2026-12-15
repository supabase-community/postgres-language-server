use pgls_query::protobuf::PLpgSqlStmtFori;

use super::prelude::*;

/// Emits `FOR i IN [REVERSE] lower..upper [BY step] LOOP ... END LOOP`.
pub(super) fn emit_plpgsql_stmt_fori(e: &mut EventEmitter, n: &PLpgSqlStmtFori) {
    emit_plpgsql_label(e, &n.label);
    emit_plpgsql_for(e, n.var_dno, |e| {
        if n.reverse != 0 {
            emit_keyword(e, "REVERSE");
            e.space();
        }
        let (Some(lower), Some(upper)) = (&n.lower, &n.upper) else {
            debug_assert!(false, "integer FOR without bounds");
            return;
        };
        emit_plpgsql_expr(e, lower);
        e.token(TokenKind::IDENT("..".to_string()));
        emit_plpgsql_expr(e, upper);
        if let Some(step) = &n.step {
            e.line(LineType::SoftOrSpace);
            emit_keyword(e, "BY");
            e.space();
            emit_plpgsql_expr(e, step);
        }
    });
    emit_plpgsql_loop_end(e, &n.body, &n.label);
}
