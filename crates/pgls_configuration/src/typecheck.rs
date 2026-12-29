use bpaf::Bpaf;
use pgls_configuration_macros::{Merge, Partial};
use serde::{Deserialize, Serialize};

/// The configuration for type checking.
#[derive(Clone, Debug, Deserialize, Eq, Partial, PartialEq, Serialize)]
#[partial(derive(Bpaf, Clone, Eq, PartialEq, Merge))]
#[partial(cfg_attr(feature = "schema", derive(schemars::JsonSchema)))]
#[partial(serde(rename_all = "camelCase", default, deny_unknown_fields))]
pub struct TypecheckConfiguration {
    /// if `false`, it disables the feature and the typechecker won't be executed. `true` by default
    #[partial(bpaf(hide))]
    pub enabled: bool,
}

impl Default for TypecheckConfiguration {
    fn default() -> Self {
        Self { enabled: true }
    }
}
