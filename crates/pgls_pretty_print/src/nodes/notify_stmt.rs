use pgls_query::protobuf::NotifyStmt;

use super::prelude::*;

pub(super) fn emit_notify_stmt(e: &mut EventEmitter, n: &NotifyStmt) {
    e.group_start();

    e.token(TokenKind::NOTIFY_KW);

    if !n.conditionname.is_empty() {
        e.space();
        emit_identifier_maybe_quoted(e, &n.conditionname);
    }

    // Optional payload: a string, or a parameter like `$1`
    if let Some(param) = &n.payload_param {
        e.token(TokenKind::COMMA);
        e.line(LineType::SoftOrSpace);
        emit_node(e, param);
    } else if !n.payload.is_empty() {
        e.token(TokenKind::COMMA);
        e.line(LineType::SoftOrSpace);
        emit_single_quoted_str(e, &n.payload);
    }

    e.group_end();
}
