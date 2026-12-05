//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod no_constant_execute;
declare_lint_group! { pub Performance { name : "performance" , rules : [self :: no_constant_execute :: NoConstantExecute ,] } }
