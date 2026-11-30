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
pub(crate) mod set_clause;
pub(crate) mod transform;
pub(crate) mod window_frame;
