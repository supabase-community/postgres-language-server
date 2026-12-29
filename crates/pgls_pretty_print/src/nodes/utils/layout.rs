//! Breaks and indentation shared by several nodes: call arguments, clause conditions and the
//! break between statement clauses.

use pgls_query::protobuf::XmlExprOp;
use pgls_query::{Node, NodeEnum};

use crate::emitter::{EventEmitter, LineType};
use crate::nodes::{emit_node, emit_node_enum};
use crate::{ClauseBodyStyle, Layout, TokenKind};

use super::comments::emit_node_with;
use super::predicates::{
    OperandSide, OperatorInfo, Position, breaks_only_inside_a_subquery, needs_parentheses,
};

/// Opens the argument list of a call whose arguments the emitter writes itself: `(`, and when the
/// call doesn't fit, a break and one more level of indent.
pub(crate) fn open_call_arguments(e: &mut EventEmitter) {
    e.token(TokenKind::L_PAREN);
    e.indent_start();
    e.line(LineType::Soft);
}

/// Closes an argument list opened with `open_call_arguments`, with `)` back on the call's indent.
pub(crate) fn close_call_arguments(e: &mut EventEmitter) {
    e.indent_end();
    e.line(LineType::Soft);
    e.token(TokenKind::R_PAREN);
}

pub(crate) fn emit_clause_condition(e: &mut EventEmitter, clause: &Node) {
    // Compact keeps the condition on the keyword line. The indent stays in both cases so that the
    // condition's own continuation lines, the second AND of a chain for instance, sit under it.
    match e.config().clause_body_style {
        ClauseBodyStyle::Compact => {
            e.space();
            emit_condition_on_keyword_line(e, clause);
        }
        ClauseBodyStyle::Break => {
            e.line(LineType::SoftOrSpace);
            e.indent_start();
            emit_node(e, clause);
            e.indent_end();
        }
    }
}

/// Emits a condition that starts on its keyword's line, `where` or `on`, indenting its
/// continuation lines.
///
/// A condition that only breaks inside the parentheses of a subquery, `exists (...)` or
/// `a = (...)`, has no continuation lines of its own. Indenting it would put the subquery two
/// levels in and the closing parenthesis one level in, so it keeps the keyword's indent and closes
/// under the keyword.
pub(crate) fn emit_condition_on_keyword_line(e: &mut EventEmitter, condition: &Node) {
    if breaks_only_inside_a_subquery(condition) {
        emit_node(e, condition);
    } else {
        e.indent_start();
        emit_node(e, condition);
        e.indent_end();
    }
}

/// Emits an expression where the grammar takes a `b_expr`, in parentheses unless it is one.
pub(crate) fn emit_b_expr(e: &mut EventEmitter, node: &Node) {
    if needs_parentheses(node, Position::BExpr) {
        e.token(TokenKind::L_PAREN);
        emit_node(e, node);
        e.token(TokenKind::R_PAREN);
    } else {
        emit_node(e, node);
    }
}

/// Emits an expression where the grammar takes a `c_expr`, in parentheses unless it is one: the row
/// expression and the document of `XMLTABLE`, or the count of `FETCH FIRST ... ROWS` and
/// `OFFSET ... ROWS`, which also takes a signed number.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L13413
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14135
pub(crate) fn emit_c_expr(e: &mut EventEmitter, node: &Node) {
    // `a::int` can be the operand of another `::`, but is no `c_expr`.
    let is_operator_cast = matches!(node.node.as_ref(), Some(NodeEnum::TypeCast(_)))
        && e.config().cast_style == crate::CastStyle::Operator;
    // `xmlparse(document a)` and the like are, unlike `a is document`.
    let is_xml_function = matches!(
        node.node.as_ref(),
        Some(NodeEnum::XmlExpr(xml)) if xml.op() != XmlExprOp::IsDocument
    );
    if is_operator_cast || (!is_xml_function && needs_parentheses(node, Position::Postfix)) {
        e.token(TokenKind::L_PAREN);
        emit_node(e, node);
        e.token(TokenKind::R_PAREN);
    } else {
        emit_node(e, node);
    }
}

/// Emits an operand of an operator, `parent`, in parentheses where it would otherwise bind
/// differently.
pub(crate) fn emit_operand_with_parens(
    e: &mut EventEmitter,
    node: &Node,
    parent: Option<OperatorInfo>,
    side: OperandSide,
) {
    if needs_parentheses(node, Position::Operand { parent, side }) {
        e.token(TokenKind::L_PAREN);
        emit_node(e, node);
        e.token(TokenKind::R_PAREN);
    } else {
        emit_node(e, node);
    }
}

/// Emits a condition wrapped in parentheses, such as the `USING (...)` of a policy.
///
/// It stays on the keyword line when it fits. Otherwise the condition breaks onto its own lines,
/// indented like a WHERE condition, and the closing parenthesis returns to the keyword's indent.
pub(crate) fn emit_parenthesized_condition(e: &mut EventEmitter, condition: &Node) {
    emit_parenthesized_condition_with(e, condition, emit_node_enum);
}

/// Like `emit_parenthesized_condition`, with `emit` emitting the condition itself.
pub(crate) fn emit_parenthesized_condition_with(
    e: &mut EventEmitter,
    condition: &Node,
    emit: impl FnOnce(&mut EventEmitter, &NodeEnum),
) {
    e.group_start();
    e.token(TokenKind::L_PAREN);
    e.indent_start();
    e.line(LineType::Soft);
    emit_node_with(e, condition, emit);
    e.indent_end();
    e.line(LineType::Soft);
    e.token(TokenKind::R_PAREN);
    e.group_end();
}

/// Emits the break that separates a statement clause from the previous one.
///
/// In expanded layout it is a `Hard` line, which `try_single_line` refuses to collapse, so the
/// break propagates to every enclosing group and the whole statement opens up. That propagation is
/// why expanded layout needs no renderer change.
pub(crate) fn emit_layout_break(e: &mut EventEmitter) {
    match e.config().layout {
        Layout::Expanded => e.line(LineType::Hard),
        Layout::Fit => e.line(LineType::SoftOrSpace),
    }
}

/// What separates a clause from the text before it.
#[derive(Clone, Copy)]
pub(crate) enum Separator {
    /// Always a space.
    Space,
    /// A break when the enclosing group breaks, a space otherwise.
    SoftOrSpace,
}

pub(crate) fn emit_separator(e: &mut EventEmitter, separator: Separator) {
    match separator {
        Separator::Space => e.space(),
        Separator::SoftOrSpace => e.line(LineType::SoftOrSpace),
    }
}
