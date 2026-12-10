use pgls_query::protobuf::PLpgSqlVar;

use pgls_statement_splitter::plpgsql::PlpgsqlDeclarationKind;

use super::prelude::*;

/// Emits the declaration of a variable or a cursor, with what the tree lacks as written.
pub(super) fn emit_plpgsql_var(e: &mut EventEmitter, n: &PLpgSqlVar) {
    let Some(declaration) = e.plpgsql_declaration(n.dno) else {
        debug_assert!(false, "variable {} has no declaration", n.refname);
        return;
    };
    let value = match declaration.kind {
        PlpgsqlDeclarationKind::Cursor => n.cursor_explicit_expr.as_ref(),
        _ => n.default_val.as_ref(),
    };
    emit_plpgsql_declaration(e, &declaration, &n.refname, value);
}
