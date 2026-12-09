use pgls_query::protobuf::CallStmt;

use super::prelude::*;

pub(super) fn emit_call_stmt(e: &mut EventEmitter, n: &CallStmt) {
    e.group_start();

    e.token(TokenKind::CALL_KW);

    // Emit the function call
    if let Some(ref funccall) = n.funccall {
        e.space();
        // The statement emits its call itself rather than through emit_node, so this is the only
        // place that can emit the comments written next to it.
        emit_with_comments_at(e, funccall.location, |e| super::emit_func_call(e, funccall));
    }

    e.group_end();
}
