use pgls_query::protobuf::{ObjectType, ObjectWithArgs};

use super::prelude::*;

/// What an object with arguments is, and how its arguments follow its name. `ObjectWithArgs`
/// doesn't say whether it names a function or an operator, so the statement around it does.
#[derive(Clone, Copy)]
pub(super) enum ObjectArguments {
    /// A function, procedure or routine: its name is quoted if it needs quotes, like `"+"`, and
    /// followed by `(type, ...)`, or `()` without arguments.
    Signature,
    /// Like `Signature`, except that an aggregate without arguments is written `(*)`, which means
    /// any arguments.
    AggregateSignature,
    /// An operator: `schema.+`, written as is, and `(left, right)`.
    Operator,
    /// An operator without arguments, such as the operator of an operator class item.
    Omitted,
}

impl ObjectArguments {
    /// The arguments of an object of `object_type`, as DROP, COMMENT ON, ... name it.
    pub(super) fn of(object_type: ObjectType) -> Self {
        match object_type {
            ObjectType::ObjectAggregate => Self::AggregateSignature,
            ObjectType::ObjectOperator => Self::Operator,
            _ => Self::Signature,
        }
    }

    fn is_operator(self) -> bool {
        matches!(self, Self::Operator | Self::Omitted)
    }
}

pub(super) fn emit_object_with_args(e: &mut EventEmitter, n: &ObjectWithArgs) {
    emit_object_with_args_as(e, n, ObjectArguments::Signature);
}

pub(super) fn emit_object_with_args_as(
    e: &mut EventEmitter,
    n: &ObjectWithArgs,
    arguments: ObjectArguments,
) {
    e.group_start();

    if arguments.is_operator() {
        emit_operator_name(e, &n.objname);
    } else {
        emit_dot_separated_list(e, &n.objname);
    }

    if !matches!(arguments, ObjectArguments::Omitted) {
        let space_before_paren = arguments.is_operator();
        // A function signature keeps its parameters as written, with their names and modes.
        // `objargs` only holds their types, and is all an operator has.
        let args = if n.objfuncargs.is_empty() {
            &n.objargs
        } else {
            &n.objfuncargs
        };
        if !args.is_empty() {
            if space_before_paren {
                e.space();
            }
            e.token(TokenKind::L_PAREN);
            if args.len() > 1 {
                e.indent_start();
                e.line(LineType::Soft);
                // For operators, NONE is represented by a Node with node: None
                emit_comma_separated_list(e, args, emit_objarg_or_none);
                e.indent_end();
            } else {
                emit_comma_separated_list(e, args, emit_objarg_or_none);
            }
            e.token(TokenKind::R_PAREN);
        } else if !n.args_unspecified {
            // Empty objargs with args_unspecified=false means:
            // - For aggregates: (*) meaning "any argument types"
            // - For functions: () meaning "no arguments"
            if space_before_paren {
                e.space();
            }
            e.token(TokenKind::L_PAREN);
            if matches!(arguments, ObjectArguments::AggregateSignature) {
                e.token(TokenKind::IDENT("*".to_string()));
            }
            e.token(TokenKind::R_PAREN);
        }
    }

    e.group_end();
}

/// Emit an operator argument, with NONE for missing types
fn emit_objarg_or_none(e: &mut EventEmitter, node: &pgls_query::Node) {
    if node.node.is_some() {
        emit_node(e, node);
    } else {
        // A Node with node: None represents NONE (no argument type)
        // Used for unary operators
        e.token(TokenKind::NONE_KW);
    }
}
