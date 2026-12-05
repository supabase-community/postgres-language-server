//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod no_composite_out_parameter;
declare_lint_group! { pub Performance { name : "performance" , rules : [self :: no_composite_out_parameter :: NoCompositeOutParameter ,] } }
