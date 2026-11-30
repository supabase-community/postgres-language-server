use pgls_query::protobuf::CommentStmt;

use super::prelude::*;

pub(super) fn emit_comment_stmt(e: &mut EventEmitter, n: &CommentStmt) {
    e.group_start();

    emit_keyword(e, "COMMENT");
    e.space();
    e.token(TokenKind::ON_KW);
    e.space();

    let object_type = n.objtype();
    emit_keywords(e, object_type_keywords(object_type).unwrap_or("OBJECT"));
    e.space();

    if let Some(ref object) = n.object {
        emit_object_name(e, object_type, object);
    }

    // A comment that doesn't fit goes on its own line, one level in.
    e.indent_start();
    e.line(LineType::SoftOrSpace);
    e.token(TokenKind::IS_KW);
    e.space();

    // Comment text
    if n.comment.is_empty() {
        e.token(TokenKind::NULL_KW);
    } else {
        emit_single_quoted_str(e, &n.comment);
    }
    e.indent_end();

    e.group_end();
}
