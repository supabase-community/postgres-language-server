//! A variable that a PL/pgSQL statement writes or reads by its number: the target of an
//! assignment, a loop or `INTO`, or a cursor.

use pgls_query::protobuf::p_lpg_sql_datum;

use crate::nodes::prelude::*;

/// Emits the variable `dno`: its name, the names of a list of variables, which PL/pgSQL keeps as
/// they were written, or the field of a record.
pub(crate) fn emit_plpgsql_target(e: &mut EventEmitter, dno: i32) {
    let Some(datum) = e.plpgsql_datum(dno).and_then(|datum| datum.node.clone()) else {
        debug_assert!(false, "no variable {dno}");
        return;
    };
    match datum {
        p_lpg_sql_datum::Node::Var(var) => emit_plpgsql_name(e, &var.refname),
        p_lpg_sql_datum::Node::Rec(rec) => emit_plpgsql_name(e, &rec.refname),
        p_lpg_sql_datum::Node::Row(row) => {
            // A list of variables, `(unnamed row)`.
            // https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3590
            debug_assert!(
                !row.fields.is_empty() && row.refname == "(unnamed row)",
                "a row target is a list of variables"
            );
            for (index, field) in row.fields.iter().enumerate() {
                if index > 0 {
                    e.token(TokenKind::COMMA);
                    e.space();
                }
                for (part, name) in field.name.split('.').enumerate() {
                    if part > 0 {
                        e.token(TokenKind::DOT);
                    }
                    emit_plpgsql_name(e, name);
                }
            }
        }
        p_lpg_sql_datum::Node::Recfield(field) => {
            match e
                .plpgsql_datum(field.recparentno)
                .and_then(|datum| datum.node.as_ref())
            {
                Some(p_lpg_sql_datum::Node::Rec(rec)) => {
                    let parent = rec.refname.clone();
                    emit_plpgsql_name(e, &parent);
                }
                _ => debug_assert!(false, "the field {} has no record", field.fieldname),
            }
            e.token(TokenKind::DOT);
            emit_plpgsql_name(e, &field.fieldname);
        }
    }
}
