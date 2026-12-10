//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod no_composite_out_parameter;
pub(crate) mod no_constant_execute;
pub(crate) mod no_implicit_assignment_cast;
pub(crate) mod prefer_assignment;
pub(crate) mod prefer_lower_volatility;
declare_lint_group! { pub Performance { name : "performance" , rules : [self :: no_composite_out_parameter :: NoCompositeOutParameter , self :: no_constant_execute :: NoConstantExecute , self :: no_implicit_assignment_cast :: NoImplicitAssignmentCast , self :: prefer_assignment :: PreferAssignment , self :: prefer_lower_volatility :: PreferLowerVolatility ,] } }
