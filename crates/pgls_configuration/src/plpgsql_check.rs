//! The configuration of the removed plpgsql_check integration. It is still parsed, so that the
//! configurations that set it keep loading, and reported as deprecated, see
//! [`PartialPlPgSqlCheckConfiguration::DEPRECATION`]. Remove it in the release after the one that
//! deprecated it.

#![allow(deprecated, reason = "the generated code reads the deprecated fields")]

use bpaf::Bpaf;
use pgls_configuration_macros::{Merge, Partial};
use serde::{Deserialize, Serialize};

/// Deprecated and ignored: PL/pgSQL bodies are checked by the linter's rules, see
/// docs/features/plpgsql.md.
#[derive(Clone, Debug, Deserialize, Eq, Partial, PartialEq, Serialize)]
#[partial(derive(Bpaf, Clone, Eq, PartialEq, Merge))]
#[partial(cfg_attr(feature = "schema", derive(schemars::JsonSchema)))]
#[partial(serde(rename_all = "camelCase", default, deny_unknown_fields))]
pub struct PlPgSqlCheckConfiguration {
    /// Deprecated and ignored. Turned the plpgsql_check integration on or off.
    #[partial(bpaf(hide), deprecated)]
    pub enabled: bool,

    /// Deprecated and ignored. Stopped plpgsql_check at the first error.
    #[partial(bpaf(hide), deprecated)]
    pub fatal_errors: bool,

    /// Deprecated and ignored. Showed plpgsql_check's other warnings.
    #[partial(bpaf(hide), deprecated)]
    pub other_warnings: bool,

    /// Deprecated and ignored. Showed plpgsql_check's extra warnings.
    #[partial(bpaf(hide), deprecated)]
    pub extra_warnings: bool,

    /// Deprecated and ignored. Showed plpgsql_check's performance warnings.
    #[partial(bpaf(hide), deprecated)]
    pub performance_warnings: bool,

    /// Deprecated and ignored. Showed plpgsql_check's security warnings.
    #[partial(bpaf(hide), deprecated)]
    pub security_warnings: bool,

    /// Deprecated and ignored. Showed plpgsql_check's compatibility warnings.
    #[partial(bpaf(hide), deprecated)]
    pub compatibility_warnings: bool,

    /// Deprecated and ignored. Turned all of plpgsql_check's warnings off.
    #[partial(bpaf(hide), deprecated)]
    pub without_warnings: bool,

    /// Deprecated and ignored. Turned all of plpgsql_check's warnings on.
    #[partial(bpaf(hide), deprecated)]
    pub all_warnings: bool,

    /// Deprecated and ignored. Read plpgsql_check's in-comment options.
    #[partial(bpaf(hide), deprecated)]
    pub use_incomment_options: bool,

    /// Deprecated and ignored. Warned about plpgsql_check's in-comment options.
    #[partial(bpaf(hide), deprecated)]
    pub incomment_options_usage_warning: bool,

    /// Deprecated and ignored. Traced constant values in plpgsql_check.
    #[partial(bpaf(hide), deprecated)]
    pub constant_tracing: bool,
}

impl Default for PlPgSqlCheckConfiguration {
    fn default() -> Self {
        Self {
            enabled: true,
            fatal_errors: true,
            other_warnings: true,
            extra_warnings: true,
            performance_warnings: false,
            security_warnings: false,
            compatibility_warnings: false,
            without_warnings: false,
            all_warnings: false,
            use_incomment_options: true,
            incomment_options_usage_warning: false,
            constant_tracing: true,
        }
    }
}

impl PartialPlPgSqlCheckConfiguration {
    /// What [`crate::PartialConfiguration::deprecations`] reports for a configuration that sets
    /// `plpgsqlCheck`.
    pub const DEPRECATION: &str = "`plpgsqlCheck` is deprecated and ignored: PL/pgSQL bodies are checked by the linter's rules (see docs/features/plpgsql.md).";
}
