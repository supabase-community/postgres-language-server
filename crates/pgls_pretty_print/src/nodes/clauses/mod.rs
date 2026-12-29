//! "Virtual nodes": constructs that several statements print the same way but that aren't a
//! parser node of their own, such as `IF NOT EXISTS`, a window frame or a FILTER clause.

pub(crate) mod case_result;
pub(crate) mod cast;
pub(crate) mod filter;
pub(crate) mod function_options;
pub(crate) mod grant;
pub(crate) mod group_by;
pub(crate) mod json;
pub(crate) mod modifiers;
pub(crate) mod object_type;
pub(crate) mod operator_class;
pub(crate) mod operators;
pub(crate) mod options;
pub(crate) mod plpgsql_condition;
pub(crate) mod plpgsql_cursor_arguments;
pub(crate) mod plpgsql_declaration;
pub(crate) mod plpgsql_for;
pub(crate) mod plpgsql_header;
pub(crate) mod plpgsql_into;
pub(crate) mod plpgsql_label;
pub(crate) mod plpgsql_loop_end;
pub(crate) mod plpgsql_return_value;
pub(crate) mod plpgsql_stmts;
pub(crate) mod plpgsql_target;
pub(crate) mod plpgsql_using;
pub(crate) mod set_clause;
pub(crate) mod transform;
pub(crate) mod window_frame;
