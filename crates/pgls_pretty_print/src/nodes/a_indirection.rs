use pgls_query::protobuf::AIndirection;

use super::prelude::*;

pub(super) fn emit_a_indirection(e: &mut EventEmitter, n: &AIndirection) {
    e.group_start();

    let needs_parens = n
        .arg
        .as_ref()
        .is_some_and(|arg| base_needs_parens(arg.node.as_ref(), n));

    // A comment written after the subscripts, `a[1] -- x`, is attached to the last node of the
    // base, which would print it before them.
    let mut comments = Vec::new();
    if let Some(location) = n
        .arg
        .as_ref()
        .and_then(|arg| arg.node.as_ref())
        .and_then(|arg| crate::comments::last_node_location(arg.to_ref()))
    {
        let (after_brackets, rest) = e
            .remove_trailing_comments_at(location)
            .into_iter()
            .partition(|comment| comment.after_brackets);
        e.restore_trailing_comments_at(location, rest);
        comments = after_brackets;
    }

    if needs_parens {
        e.token(TokenKind::L_PAREN);
    }

    if let Some(ref arg) = n.arg {
        emit_node(e, arg);
    }

    if needs_parens {
        e.token(TokenKind::R_PAREN);
    }

    // Emit indirection operators (array subscripts, field selections)
    for indirection in &n.indirection {
        // Field selection and star expansion need a dot before them
        match &indirection.node {
            Some(NodeEnum::String(_)) | Some(NodeEnum::AStar(_)) => {
                e.token(TokenKind::DOT);
            }
            _ => {}
        }
        emit_node(e, indirection);
    }

    e.group_end();
    e.emit_trailing_comments(comments);
}

/// The parser only builds an `AIndirection` without parentheses for a parameter or for a column
/// reference whose indirection starts with a subscript: `r.f` and `r.*` stay a `ColumnRef`, and
/// `x[1][2]` is a single `AIndirection` while `(x[1])[2]` nests one in another. Everything else
/// keeps its shape only when the base is parenthesized.
fn base_needs_parens(arg: Option<&NodeEnum>, n: &AIndirection) -> bool {
    match arg {
        Some(NodeEnum::ParamRef(_)) => false,
        Some(NodeEnum::ColumnRef(_)) => !matches!(
            n.indirection.first().and_then(|node| node.node.as_ref()),
            Some(NodeEnum::AIndices(_))
        ),
        // `(SELECT ...)[1]` already carries its parentheses
        Some(NodeEnum::SubLink(sub_link)) => {
            sub_link.sub_link_type() != pgls_query::protobuf::SubLinkType::ExprSublink
        }
        Some(_) => true,
        None => false,
    }
}
