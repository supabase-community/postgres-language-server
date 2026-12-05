//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod no_implicit_assignment_cast;
declare_lint_group! { pub Performance { name : "performance" , rules : [self :: no_implicit_assignment_cast :: NoImplicitAssignmentCast ,] } }
