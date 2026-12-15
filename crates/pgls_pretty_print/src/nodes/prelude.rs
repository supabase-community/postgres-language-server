//! What a node emitter needs, imported with `use super::prelude::*;`: the emitter, the tokens, the
//! dispatch to child nodes, the helpers in `utils` and the shared constructs in `clauses`.

pub(super) use pgls_query::{Node, NodeEnum};
pub(super) use pgls_tokenizer::NamePosition;

pub(super) use crate::TokenKind;
pub(super) use crate::emitter::{EventEmitter, LineType};

pub(super) use super::utils::comments::*;
pub(super) use super::utils::layout::*;
pub(super) use super::utils::lists::*;
pub(super) use super::utils::predicates::*;
pub(super) use super::utils::tokens::*;
pub(super) use super::{
    emit_node, emit_node_enum, emit_plpgsql_datum, emit_plpgsql_expr, emit_plpgsql_stmt,
};

pub(super) use super::clauses::case_result::*;
pub(super) use super::clauses::cast::*;
pub(super) use super::clauses::filter::*;
pub(super) use super::clauses::function_options::*;
pub(super) use super::clauses::grant::*;
pub(super) use super::clauses::group_by::*;
pub(super) use super::clauses::json::*;
pub(super) use super::clauses::modifiers::*;
pub(super) use super::clauses::object_type::*;
pub(super) use super::clauses::operator_class::*;
pub(super) use super::clauses::operators::*;
pub(super) use super::clauses::options::*;
pub(super) use super::clauses::plpgsql_condition::*;
pub(super) use super::clauses::plpgsql_cursor_arguments::*;
pub(super) use super::clauses::plpgsql_declaration::*;
pub(super) use super::clauses::plpgsql_for::*;
pub(super) use super::clauses::plpgsql_header::*;
pub(super) use super::clauses::plpgsql_into::*;
pub(super) use super::clauses::plpgsql_label::*;
pub(super) use super::clauses::plpgsql_loop_end::*;
pub(super) use super::clauses::plpgsql_return_value::*;
pub(super) use super::clauses::plpgsql_stmts::*;
pub(super) use super::clauses::plpgsql_target::*;
pub(super) use super::clauses::plpgsql_using::*;
pub(super) use super::clauses::set_clause::*;
pub(super) use super::clauses::transform::*;
pub(super) use super::clauses::window_frame::*;
