use pgls_query::protobuf::AccessPriv;

use super::prelude::*;

/// Emits a privilege of GRANT, REVOKE or ALTER DEFAULT PRIVILEGES: `select`, `update (a, b)`, or
/// `all privileges (a, b)` for all privileges on some columns.
pub(super) fn emit_access_priv(e: &mut EventEmitter, n: &AccessPriv) {
    if n.priv_name.is_empty() {
        e.token(TokenKind::ALL_KW);
        e.space();
        e.token(TokenKind::PRIVILEGES_KW);
    } else if matches!(
        n.priv_name.as_str(),
        "select" | "references" | "create" | "alter system"
    ) {
        // Privilege names, `alter system` included, follow the keyword case.
        emit_keywords(e, &n.priv_name);
    } else {
        // Any other privilege, and a role of GRANT role, is a `ColId`, like `usage` or `")"`.
        // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L7730
        emit_keyword_or_quoted(e, &n.priv_name, NamePosition::ColId);
    }

    if !n.cols.is_empty() {
        e.space();
        emit_parenthesized_list(e, &n.cols, emit_node);
    }
}
