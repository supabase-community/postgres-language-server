use pgls_query::protobuf::UnlistenStmt;

use super::prelude::*;

pub(super) fn emit_unlisten_stmt(e: &mut EventEmitter, n: &UnlistenStmt) {
    e.group_start();

    e.token(TokenKind::UNLISTEN_KW);
    e.space();

    // The channel of `UNLISTEN *` is empty; `*` is the one written `"*"`.
    if n.conditionname.is_empty() {
        e.token(TokenKind::IDENT("*".to_string()));
    } else {
        emit_identifier_maybe_quoted(e, &n.conditionname);
    }

    e.group_end();
}
