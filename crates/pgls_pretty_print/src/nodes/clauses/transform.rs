//! The name of a transform in DDL: `FOR type LANGUAGE lang`.

use crate::nodes::prelude::*;

/// Emits a transform as DDL names it, `FOR type LANGUAGE lang`. The parser stores it as
/// `[type, lang]`:
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L9276
pub(crate) fn emit_transform_object(e: &mut EventEmitter, node: &Node) {
    if let Some(NodeEnum::List(list)) = node.node.as_ref()
        && let [type_name, language] = list.items.as_slice()
    {
        e.token(TokenKind::FOR_KW);
        e.space();
        emit_node(e, type_name);
        e.space();
        e.token(TokenKind::LANGUAGE_KW);
        e.space();
        emit_node(e, language);
        return;
    }

    // Fallback for unexpected structure
    emit_node(e, node);
}
