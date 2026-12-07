use pgls_query::protobuf::PLpgSqlRec;

use super::prelude::*;

/// Emits the declaration of a record, `r record;` or `r t%rowtype;`.
pub(super) fn emit_plpgsql_rec(e: &mut EventEmitter, n: &PLpgSqlRec) {
    let Some(declaration) = e.plpgsql_declaration(n.dno).cloned() else {
        debug_assert!(false, "record {} has no declaration", n.refname);
        return;
    };
    emit_plpgsql_declaration(e, &declaration, &n.refname, n.default_val.as_ref());
}
