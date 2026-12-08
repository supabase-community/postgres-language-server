//! Questions about the shape of a node that decide how it is printed.

use pgls_query::protobuf::{
    AExpr, AExprKind, BoolExprType, SubLink, SubLinkType, XmlExprOp, a_const::Val,
};
use pgls_query::{Node, NodeEnum};

use crate::emitter::EventEmitter;

pub(crate) fn is_window_expression(node: &Node) -> bool {
    match node.node.as_ref() {
        Some(NodeEnum::FuncCall(call)) => call.over.is_some(),
        Some(NodeEnum::AExpr(expr)) => {
            expr.lexpr.as_deref().is_some_and(is_window_expression)
                || expr.rexpr.as_deref().is_some_and(is_window_expression)
        }
        _ => false,
    }
}

/// Whether a select item without an alias, which would continue on a line of its own, is written as
/// a name or keyword followed by
/// parentheses that hold everything that can break: a function call, `coalesce(...)`, `cast(...)`,
/// a subquery, ...
pub(crate) fn breaks_only_inside_its_parentheses(e: &EventEmitter, item: &Node) -> bool {
    let Some(NodeEnum::ResTarget(target)) = item.node.as_ref() else {
        return false;
    };
    if !target.name.is_empty() || !target.indirection.is_empty() {
        return false;
    }
    let Some(value) = target.val.as_deref() else {
        return false;
    };
    match value.node.as_ref() {
        // FILTER, WITHIN GROUP and OVER continue the call on lines of their own.
        Some(NodeEnum::FuncCall(call)) => {
            call.agg_filter.is_none() && call.over.is_none() && !call.agg_within_group
        }
        Some(NodeEnum::CoalesceExpr(_) | NodeEnum::MinMaxExpr(_) | NodeEnum::XmlSerialize(_)) => {
            true
        }
        Some(NodeEnum::TypeCast(_)) => matches!(e.config().cast_style, crate::CastStyle::Cast),
        Some(NodeEnum::SubLink(_)) => breaks_only_inside_a_subquery(value),
        _ => false,
    }
}

pub(crate) fn breaks_only_inside_a_subquery(node: &Node) -> bool {
    match node.node.as_ref() {
        Some(NodeEnum::SubLink(sub_link)) => {
            sub_link.sub_link_type != SubLinkType::MultiexprSublink as i32
        }
        Some(NodeEnum::AExpr(expr)) => {
            expr.kind() == AExprKind::AexprOp
                && expr.lexpr.as_deref().is_some_and(is_simple_operand)
                && expr.rexpr.as_deref().is_some_and(|rexpr| {
                    matches!(
                        rexpr.node.as_ref(),
                        Some(NodeEnum::SubLink(sub_link))
                            if sub_link.sub_link_type == SubLinkType::ExprSublink as i32
                                || sub_link.sub_link_type == SubLinkType::ArraySublink as i32
                    )
                })
        }
        Some(NodeEnum::BoolExpr(expr)) => {
            expr.boolop() == BoolExprType::NotExpr
                && matches!(expr.args.as_slice(), [arg] if breaks_only_inside_a_subquery(arg))
        }
        _ => false,
    }
}

/// A column reference, parameter or constant, which never breaks.
fn is_simple_operand(node: &Node) -> bool {
    matches!(
        node.node.as_ref(),
        Some(NodeEnum::ColumnRef(_) | NodeEnum::ParamRef(_) | NodeEnum::AConst(_))
    )
}

/// Where a node sits, which decides whether it needs parentheses.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Position {
    /// An operand of an operator, `parent`, on `side`.
    Operand {
        parent: Option<OperatorInfo>,
        side: OperandSide,
    },
    /// An operand of AND, OR or NOT.
    BoolOperand(BoolExprType),
    /// The operand of `::type` or of other high-precedence syntax such as `AT TIME ZONE`.
    Postfix,
    /// Where the grammar takes a `b_expr`: the lower bound of `BETWEEN`, a column's `DEFAULT`,
    /// the options of an `XMLTABLE` column. It has the arithmetic, comparison and generic
    /// operators and `IS [NOT] DISTINCT FROM`, but none of the keyword operators: no `AND`,
    /// `IS NULL`, `LIKE`, `IN`, `BETWEEN`, `op ANY`, `COLLATE` or `AT TIME ZONE` outside
    /// parentheses, at the top or in an operand.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15456
    BExpr,
}

/// Whether `node` needs parentheses at `position` to keep its meaning, or, for nested AND and OR,
/// to read clearly.
pub(crate) fn needs_parentheses(node: &Node, position: Position) -> bool {
    match position {
        Position::Operand { parent, side } => operand_needs_parentheses(node, parent, side),
        Position::BoolOperand(parent_kind) => bool_operand_needs_parentheses(node, parent_kind),
        Position::Postfix => postfix_operand_needs_parentheses(node),
        Position::BExpr => {
            // The walk follows the operands printed without parentheses, so the parser bounds it
            // like the depth of the AST.
            let mut pending = vec![node];
            while let Some(node) = pending.pop() {
                match node.node.as_ref() {
                    Some(NodeEnum::AExpr(expr))
                        if matches!(
                            expr.kind(),
                            AExprKind::AexprOp
                                | AExprKind::AexprDistinct
                                | AExprKind::AexprNotDistinct
                        ) =>
                    {
                        let parent = OperatorInfo::of_aexpr(expr);
                        let right_side = if expr.lexpr.is_some() {
                            OperandSide::Right
                        } else {
                            OperandSide::Unary
                        };
                        let operands = [
                            (expr.lexpr.as_deref(), OperandSide::Left),
                            (expr.rexpr.as_deref(), right_side),
                        ];
                        for (operand, side) in operands {
                            if let Some(operand) = operand
                                && !operand_needs_parentheses(operand, parent, side)
                            {
                                pending.push(operand);
                            }
                        }
                    }
                    // A negative number is `'-' b_expr`. The others are `c_expr`s the `::`
                    // whitelist below leaves out, written like function calls.
                    // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15812
                    Some(
                        NodeEnum::AConst(_)
                        | NodeEnum::SqlvalueFunction(_)
                        | NodeEnum::JsonFuncExpr(_)
                        | NodeEnum::JsonParseExpr(_)
                        | NodeEnum::JsonScalarExpr(_)
                        | NodeEnum::JsonSerializeExpr(_)
                        | NodeEnum::JsonObjectConstructor(_)
                        | NodeEnum::JsonArrayConstructor(_)
                        | NodeEnum::JsonArrayQueryConstructor(_)
                        | NodeEnum::JsonObjectAgg(_)
                        | NodeEnum::JsonArrayAgg(_)
                        | NodeEnum::XmlExpr(_)
                        | NodeEnum::GroupingFunc(_)
                        | NodeEnum::MergeSupportFunc(_),
                    ) => {}
                    Some(NodeEnum::AExpr(expr)) if expr.kind() == AExprKind::AexprNullif => {}
                    // A self-contained term, a `c_expr` or `b_expr::type`.
                    _ if !postfix_operand_needs_parentheses(node) => {}
                    _ => return true,
                }
            }
            false
        }
    }
}

pub(crate) const PREC_UNARY: u8 = 90;
pub(crate) const PREC_POWER: u8 = 80;
pub(crate) const PREC_MULTIPLICATIVE: u8 = 70;
pub(crate) const PREC_ADDITIVE: u8 = 60;
pub(crate) const PREC_OTHER: u8 = 55;
/// `BETWEEN`, `IN`, `LIKE`, `ILIKE` and `SIMILAR TO`.
pub(crate) const PREC_LIKE: u8 = 50;
pub(crate) const PREC_COMPARISON: u8 = 45;
pub(crate) const PREC_IS: u8 = 40;
pub(crate) const PREC_NOT: u8 = 35;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OperatorInfo {
    pub(crate) precedence: u8,
    pub(crate) associativity: OperatorAssociativity,
}

impl OperatorInfo {
    /// `IS NULL`, `IS TRUE`, `IS DISTINCT FROM`, ...: non-associative, and binding less tightly
    /// than every operator but AND, OR and NOT.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L830
    pub(crate) const IS: Self = Self {
        precedence: PREC_IS,
        associativity: OperatorAssociativity::None,
    };

    /// The precedence of an operator expression, from the precedence table of the grammar.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L825
    pub(crate) fn of_aexpr(expr: &AExpr) -> Option<Self> {
        match expr.kind() {
            AExprKind::AexprOp => operator_info(&expr.name, OperatorArity::from_aexpr(expr)),
            // The parser decides by the operator before `ANY` whether the left operand ends there.
            AExprKind::AexprOpAny | AExprKind::AexprOpAll => {
                operator_info(&expr.name, OperatorArity::Binary)
            }
            AExprKind::AexprDistinct | AExprKind::AexprNotDistinct => Some(Self::IS),
            AExprKind::AexprIn
            | AExprKind::AexprLike
            | AExprKind::AexprIlike
            | AExprKind::AexprSimilar
            | AExprKind::AexprBetween
            | AExprKind::AexprNotBetween
            | AExprKind::AexprBetweenSym
            | AExprKind::AexprNotBetweenSym => Some(Self {
                precedence: PREC_LIKE,
                associativity: OperatorAssociativity::None,
            }),
            // `nullif(a, b)` is written like a function call.
            AExprKind::AexprNullif | AExprKind::Undefined => None,
        }
    }

    /// The precedence of `a op ANY (subquery)`, `a op ALL (subquery)` and `a IN (subquery)`, written
    /// like the operator expressions of the same shape. The others are self-contained.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L15318
    pub(crate) fn of_sub_link(sub_link: &SubLink) -> Option<Self> {
        match sub_link.sub_link_type() {
            SubLinkType::AnySublink if sub_link.oper_name.is_empty() => Some(Self {
                precedence: PREC_LIKE,
                associativity: OperatorAssociativity::None,
            }),
            SubLinkType::AnySublink | SubLinkType::AllSublink => {
                operator_info(&sub_link.oper_name, OperatorArity::Binary)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperatorAssociativity {
    Left,
    Right,
    /// `a < b < c` and `a like b like c` are syntax errors, so a nested operator of the same
    /// precedence needs parentheses on either side.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperatorArity {
    Unary,
    Binary,
}

impl OperatorArity {
    pub(crate) fn from_aexpr(expr: &AExpr) -> Self {
        match (expr.lexpr.as_ref(), expr.rexpr.as_ref()) {
            (Some(_), Some(_)) => OperatorArity::Binary,
            (None, Some(_)) | (Some(_), None) => OperatorArity::Unary,
            (None, None) => OperatorArity::Unary,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperandSide {
    Left,
    Right,
    Unary,
}

pub(crate) fn node_operator_info(node: &Node) -> Option<OperatorInfo> {
    match node.node.as_ref()? {
        NodeEnum::AExpr(expr) => OperatorInfo::of_aexpr(expr),
        NodeEnum::NullTest(_) | NodeEnum::BooleanTest(_) | NodeEnum::JsonIsPredicate(_) => {
            Some(OperatorInfo::IS)
        }
        NodeEnum::XmlExpr(xml) if xml.op() == XmlExprOp::IsDocument => Some(OperatorInfo::IS),
        NodeEnum::SubLink(sub_link) => OperatorInfo::of_sub_link(sub_link),
        // Boolean expressions (AND/OR) need parens when nested in comparison
        // Use a low precedence so they get wrapped
        NodeEnum::BoolExpr(_) => Some(OperatorInfo {
            precedence: 20, // Lower than PREC_NOT (35)
            associativity: OperatorAssociativity::Left,
        }),
        _ => None,
    }
}

/// The precedence of an operator by its name. A qualified name is written `OPERATOR(schema.op)`,
/// which has the precedence of any other `Op` whatever its symbol, and so do prefix operators other
/// than `+` and `-`.
/// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L14972
pub(crate) fn operator_info(name: &[Node], arity: OperatorArity) -> Option<OperatorInfo> {
    let symbol = operator_symbol(name)?.to_ascii_lowercase();
    if name.len() > 1 {
        return Some(OperatorInfo {
            precedence: PREC_OTHER,
            associativity: OperatorAssociativity::Left,
        });
    }

    let (precedence, associativity) = match symbol.as_str() {
        "+" | "-" if matches!(arity, OperatorArity::Unary) => {
            (PREC_UNARY, OperatorAssociativity::Right)
        }
        "^" => (PREC_POWER, OperatorAssociativity::Left),
        "*" | "/" | "%" => (PREC_MULTIPLICATIVE, OperatorAssociativity::Left),
        "+" | "-" => (PREC_ADDITIVE, OperatorAssociativity::Left),
        "||" | "<<" | ">>" | "#" | "&" | "|" => (PREC_OTHER, OperatorAssociativity::Left),
        "not" => (PREC_NOT, OperatorAssociativity::Right),
        "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" => {
            (PREC_COMPARISON, OperatorAssociativity::None)
        }
        "is" | "isnull" | "notnull" => (PREC_IS, OperatorAssociativity::None),
        _ => (PREC_OTHER, OperatorAssociativity::Left),
    };

    Some(OperatorInfo {
        precedence,
        associativity,
    })
}

pub(crate) fn operator_symbol(name: &[Node]) -> Option<&str> {
    name.last().and_then(Node::string_value)
}

fn operand_needs_parentheses(node: &Node, parent: Option<OperatorInfo>, side: OperandSide) -> bool {
    let Some(parent_info) = parent else {
        return false;
    };

    let Some(child_info) = node_operator_info(node) else {
        return false;
    };

    if child_info.precedence < parent_info.precedence {
        return true;
    }

    if child_info.precedence > parent_info.precedence {
        return false;
    }

    if matches!(side, OperandSide::Unary) {
        // `| a || b` is `(| a) || b`: a prefix operator ends its operand before a binary operator
        // of the same precedence, unless it is right-associative like unary minus.
        let child_is_binary = matches!(
            node.node.as_ref(),
            Some(NodeEnum::AExpr(expr)) if expr.lexpr.is_some() && expr.rexpr.is_some()
        );
        return child_is_binary && parent_info.associativity != OperatorAssociativity::Right;
    }

    match parent_info.associativity {
        OperatorAssociativity::Left => matches!(side, OperandSide::Right),
        OperatorAssociativity::Right => matches!(side, OperandSide::Left),
        OperatorAssociativity::None => true,
    }
}

/// Whether an operand is wrapped in parentheses: a weaker operator always needs them, and an AND
/// inside an OR keeps them for readability, although AND already binds tighter.
fn bool_operand_needs_parentheses(node: &Node, parent_kind: BoolExprType) -> bool {
    match node.node.as_ref() {
        Some(NodeEnum::BoolExpr(child)) => {
            bool_precedence(child.boolop()) < bool_precedence(parent_kind)
                || (parent_kind == BoolExprType::OrExpr && child.boolop() == BoolExprType::AndExpr)
        }
        _ => false,
    }
}

fn bool_precedence(kind: BoolExprType) -> u8 {
    match kind {
        BoolExprType::NotExpr => 3,
        BoolExprType::AndExpr => 2,
        BoolExprType::OrExpr => 1,
        BoolExprType::Undefined => 0,
    }
}

/// Whitelist of self contained expressions that can carry a `::`, or be the operand of other
/// high-precedence syntax such as `AT TIME ZONE`, without parentheses.
///
/// Anything absent from this list is parenthesised, which is always valid SQL. Listing the unsafe
/// kinds instead would fail open on any node nobody thought about.
fn postfix_operand_needs_parentheses(node: &Node) -> bool {
    match node.node.as_ref() {
        Some(NodeEnum::AExpr(a_expr)) => a_expr.kind != AExprKind::AexprNullif as i32,
        // A negative constant is emitted with its sign, and `-1::int` casts 1 before negating it.
        Some(NodeEnum::AConst(a_const)) => match a_const.val.as_ref() {
            Some(Val::Ival(i)) => i.ival < 0,
            Some(Val::Fval(f)) => f.fval.starts_with('-'),
            _ => false,
        },
        Some(
            NodeEnum::ColumnRef(_)
            | NodeEnum::ParamRef(_)
            | NodeEnum::FuncCall(_)
            | NodeEnum::NullIfExpr(_)
            | NodeEnum::TypeCast(_)
            | NodeEnum::SubLink(_)
            | NodeEnum::CaseExpr(_)
            | NodeEnum::CoalesceExpr(_)
            | NodeEnum::MinMaxExpr(_)
            | NodeEnum::ArrayExpr(_)
            | NodeEnum::RowExpr(_)
            | NodeEnum::AIndirection(_)
            | NodeEnum::AArrayExpr(_),
        ) => false,
        _ => true,
    }
}
