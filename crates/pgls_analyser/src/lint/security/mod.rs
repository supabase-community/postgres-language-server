//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod no_unsafe_dynamic_sql;
pub(crate) mod require_function_search_path;
declare_lint_group! { pub Security { name : "security" , rules : [self :: no_unsafe_dynamic_sql :: NoUnsafeDynamicSql , self :: require_function_search_path :: RequireFunctionSearchPath ,] } }
