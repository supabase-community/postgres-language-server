//! The label of a PL/pgSQL block or loop, `<<outer>>`.

use crate::nodes::prelude::*;

/// Emits `<<label>>` on its own line, if there is a label.
pub(crate) fn emit_plpgsql_label(e: &mut EventEmitter, label: &str) {
    if label.is_empty() {
        return;
    }
    e.token(TokenKind::IDENT("<<".to_string()));
    emit_plpgsql_name(e, label);
    e.token(TokenKind::IDENT(">>".to_string()));
    e.line(LineType::Hard);
}
