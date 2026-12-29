mod categories;
mod filter;
mod linter_rules;
pub mod macros;
mod metadata;
pub mod options;
mod plpgsql_check;
mod registry;
mod removed;

// Re-exported for use in the `declare_group` macro
pub use pgls_diagnostics::category_concat;

pub use pgls_diagnostics::Applicability;

pub use crate::categories::{RuleCategories, RuleCategoriesBuilder, RuleCategory};
pub use crate::filter::{AnalysisFilter, RuleFilter, RuleKey};
pub use crate::linter_rules::{LinterRules, RuleOptions};
pub use crate::metadata::{
    AppliesTo, FixKind, GroupCategory, RuleGroup, RuleMeta, RuleMetadata, RuleSource,
};
pub use crate::plpgsql_check::{PlpgsqlCheckSwitch, PlpgsqlCheckSwitches};
pub use crate::registry::{MetadataRegistry, RegistryVisitor};
pub use crate::removed::{REMOVED_RULES, replacement_of_removed_id};
