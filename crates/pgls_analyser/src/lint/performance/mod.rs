//! Generated file, do not edit by hand, see `xtask/codegen`

use pgls_analyse::declare_lint_group;
pub(crate) mod prefer_lower_volatility;
declare_lint_group! { pub Performance { name : "performance" , rules : [self :: prefer_lower_volatility :: PreferLowerVolatility ,] } }
