//! This module contains the configuration of `postgres-language-server.jsonc`
//!
//! The configuration is divided by "tool".

// Allow the crate to reference itself by name, needed by pgls_configuration_macros
// which generates `pgls_configuration::Merge` paths.
extern crate self as pgls_configuration;

pub mod database;
pub mod diagnostics;
pub mod files;
pub mod format;
pub mod inlay_hints;
pub mod linter;
pub mod migrations;
pub mod pglinter;
pub mod plpgsql_check;
pub mod removed;
pub mod rules;
pub mod semantic_tokens;
pub mod splinter;
pub mod templating;
pub mod typecheck;
pub mod utils;
pub mod vcs;

pub use utils::merge::Merge;
pub use utils::string_set::StringSet;

pub use crate::diagnostics::ConfigurationDiagnostic;

use std::path::PathBuf;

use crate::vcs::{PartialVcsConfiguration, VcsConfiguration, partial_vcs_configuration};
use bpaf::Bpaf;
use database::{
    DatabaseConfiguration, PartialDatabaseConfiguration, partial_database_configuration,
};
use files::{FilesConfiguration, PartialFilesConfiguration, partial_files_configuration};
pub use format::{
    FormatConfiguration, FunctionArgumentGroups, IndentStyle as FormatIndentStyle, KeywordCase,
    PartialFormatConfiguration, partial_format_configuration,
};
use inlay_hints::{
    InlayHintsConfiguration, PartialInlayHintsConfiguration, partial_inlay_hints_configuration,
};
pub use linter::{
    LinterConfiguration, LinterRuleSettings, PartialLinterConfiguration, Rules,
    partial_linter_configuration,
};
use migrations::{
    MigrationsConfiguration, PartialMigrationsConfiguration, partial_migrations_configuration,
};
use pglinter::{
    PartialPglinterConfiguration, PglinterConfiguration, partial_pglinter_configuration,
};
use pgls_configuration_macros::{Merge, Partial};
use pgls_env::{PGLS_WEBSITE, VERSION};
use plpgsql_check::{
    PartialPlPgSqlCheckConfiguration, PlPgSqlCheckConfiguration,
    partial_pl_pg_sql_check_configuration,
};
pub use rules::{
    AnalyzerGroup, RuleConfiguration, RuleFixConfiguration, RulePlainConfiguration, RuleSelector,
    RuleWithFixOptions, RuleWithOptions,
};
use semantic_tokens::{
    PartialSemanticTokensConfiguration, SemanticTokensConfiguration,
    partial_semantic_tokens_configuration,
};
use serde::{Deserialize, Serialize};
use splinter::{
    PartialSplinterConfiguration, SplinterConfiguration, partial_splinter_configuration,
};
use templating::{
    PartialTemplatingConfiguration, TemplatingConfiguration, partial_templating_configuration,
};
pub use typecheck::{
    PartialTypecheckConfiguration, TypecheckConfiguration, partial_typecheck_configuration,
};
use vcs::VcsClientKind;

/// The configuration that is contained inside the configuration file.
#[derive(Clone, Debug, Default, Deserialize, Eq, Partial, PartialEq, Serialize)]
#[partial(derive(Bpaf, Clone, Eq, PartialEq, Merge))]
#[partial(cfg_attr(feature = "schema", derive(schemars::JsonSchema)))]
#[partial(serde(deny_unknown_fields, rename_all = "camelCase"))]
pub struct Configuration {
    /// A field for the [JSON schema](https://json-schema.org/) specification
    #[partial(serde(rename = "$schema"))]
    #[partial(bpaf(hide))]
    pub schema: String,

    /// A list of paths to other JSON files, used to extends the current configuration.
    #[partial(bpaf(hide))]
    pub extends: StringSet,

    /// The configuration of the VCS integration
    #[partial(type, bpaf(external(partial_vcs_configuration), optional, hide_usage))]
    pub vcs: VcsConfiguration,

    /// The configuration of the filesystem
    #[partial(
        type,
        bpaf(external(partial_files_configuration), optional, hide_usage)
    )]
    pub files: FilesConfiguration,

    /// Configure migrations
    #[partial(
        type,
        bpaf(external(partial_migrations_configuration), optional, hide_usage)
    )]
    pub migrations: MigrationsConfiguration,

    /// The configuration of SQL files that are format strings of a host language
    #[partial(
        type,
        bpaf(external(partial_templating_configuration), optional, hide_usage)
    )]
    pub templating: TemplatingConfiguration,

    /// The configuration for the linter
    #[partial(type, bpaf(external(partial_linter_configuration), optional))]
    pub linter: LinterConfiguration,

    /// The configuration for splinter
    #[partial(type, bpaf(external(partial_splinter_configuration), optional))]
    pub splinter: SplinterConfiguration,

    /// The configuration for the SQL formatter
    #[partial(type, bpaf(external(partial_format_configuration), optional))]
    pub format: FormatConfiguration,

    /// The configuration for pglinter
    #[partial(type, bpaf(external(partial_pglinter_configuration), optional))]
    pub pglinter: PglinterConfiguration,

    /// The configuration for type checking
    #[partial(type, bpaf(external(partial_typecheck_configuration), optional))]
    pub typecheck: TypecheckConfiguration,

    /// Deprecated and ignored: PL/pgSQL bodies are checked by the linter's rules, see
    /// docs/features/plpgsql.md.
    #[partial(type, bpaf(external(partial_pl_pg_sql_check_configuration), optional))]
    pub plpgsql_check: PlPgSqlCheckConfiguration,

    /// The configuration of the database connection
    #[partial(
        type,
        bpaf(external(partial_database_configuration), optional, hide_usage)
    )]
    pub db: DatabaseConfiguration,

    /// The configuration for inlay hints in editors
    #[partial(
        type,
        bpaf(external(partial_inlay_hints_configuration), optional, hide_usage)
    )]
    pub inlay_hints: InlayHintsConfiguration,

    /// The configuration for semantic highlighting in editors
    #[partial(
        type,
        bpaf(external(partial_semantic_tokens_configuration), optional, hide_usage)
    )]
    pub semantic_tokens: SemanticTokensConfiguration,
}

impl PartialConfiguration {
    /// Returns the initial configuration.
    pub fn init() -> Self {
        Self {
            // The docs site publishes the schema of every release under its version.
            schema: Some(format!(
                "{PGLS_WEBSITE}/{}/schema.json",
                if pgls_env::is_unstable() {
                    "latest"
                } else {
                    VERSION
                }
            )),
            extends: Some(StringSet::default()),
            files: Some(PartialFilesConfiguration {
                ignore: Some(Default::default()),
                ..Default::default()
            }),
            migrations: None,
            templating: None,
            vcs: Some(PartialVcsConfiguration {
                enabled: Some(false),
                client_kind: Some(VcsClientKind::Git),
                use_ignore_file: Some(false),
                ..Default::default()
            }),
            linter: Some(PartialLinterConfiguration {
                enabled: Some(true),
                rules: Some(Rules {
                    recommended: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            splinter: Some(PartialSplinterConfiguration {
                enabled: Some(true),
                ..Default::default()
            }),
            format: Some(PartialFormatConfiguration {
                enabled: Some(false), // Disabled by default during beta
                ..Default::default()
            }),
            pglinter: Some(PartialPglinterConfiguration {
                enabled: Some(false), // Disabled by default since pglinter extension might not be installed
                ..Default::default()
            }),
            typecheck: Some(PartialTypecheckConfiguration {
                enabled: Some(true),
            }),
            plpgsql_check: None,
            db: Some(PartialDatabaseConfiguration {
                connection_string: None,
                host: Some("127.0.0.1".to_string()),
                port: Some(5432),
                username: Some("postgres".to_string()),
                password: Some("postgres".to_string()),
                database: Some("postgres".to_string()),
                search_path: None,
                allow_statement_executions_against: Default::default(),
                conn_timeout_secs: Some(10),
                statement_timeout_secs: None,
                disable_connection: Some(false),
            }),
            inlay_hints: None,
            semantic_tokens: None,
        }
    }

    /// A message for each deprecated setting in use.
    pub fn deprecations(&self) -> Vec<String> {
        let mut deprecations = match &self.linter {
            Some(linter) => {
                let rules = linter.get_rules();
                let groups = linter.groups.clone().unwrap_or_default();
                LinterRuleSettings::new(&rules, &groups).deprecations()
            }
            None => Vec::new(),
        };
        if self
            .migrations
            .as_ref()
            .is_some_and(|migrations| migrations.section_markers.is_some())
        {
            deprecations.push(
                "`migrations.sectionMarkers` is deprecated. Use `migrations.tool` instead.".into(),
            );
        }
        if self.plpgsql_check.is_some() {
            deprecations.push(PartialPlPgSqlCheckConfiguration::DEPRECATION.into());
        }
        deprecations
    }
}

pub struct ConfigurationPayload {
    /// The result of the deserialization
    pub deserialized: PartialConfiguration,
    /// The path of where the configuration file that was found. This contains the file name.
    pub configuration_file_path: PathBuf,
    /// The base path where the external configuration in a package should be resolved from
    pub external_resolution_base_path: PathBuf,
}

#[derive(Debug, Default, PartialEq, Clone)]
pub enum ConfigurationPathHint {
    /// The default mode, not having a configuration file is not an error.
    /// The path will be filled with the working directory if it is not filled at the time of usage.
    #[default]
    None,

    /// Very similar to [ConfigurationPathHint::None]. However, the path provided by this variant
    /// will be used as **working directory**: the configuration file is searched from it upwards,
    /// and the globs of the user configuration use **this path** as base path. The globs of a
    /// configuration file use its folder.
    FromWorkspace(PathBuf),

    /// The configuration path provided by the LSP, not having a configuration file is not an error.
    /// The path will always be a directory path.
    FromLsp(PathBuf),
    /// The configuration path provided by the user, not having a configuration file is an error.
    /// The path can either be a directory path or a file path.
    /// Throws any kind of I/O errors.
    FromUser(PathBuf),
}

impl ConfigurationPathHint {
    pub const fn is_from_user(&self) -> bool {
        matches!(self, Self::FromUser(_))
    }
    pub const fn is_from_lsp(&self) -> bool {
        matches!(self, Self::FromLsp(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_config_has_no_empty_objects() {
        let config = PartialConfiguration::init();
        let json_value: serde_json::Value =
            serde_json::to_value(&config).expect("failed to serialize config");

        fn find_empty_objects(value: &serde_json::Value, path: &str) -> Vec<String> {
            let mut empty_paths = Vec::new();
            if let serde_json::Value::Object(map) = value {
                if map.is_empty() && !path.is_empty() {
                    empty_paths.push(path.to_string());
                }
                for (key, val) in map {
                    let new_path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    empty_paths.extend(find_empty_objects(val, &new_path));
                }
            }
            empty_paths
        }

        let empty_objects = find_empty_objects(&json_value, "");
        assert!(
            empty_objects.is_empty(),
            "init() configuration should not contain empty objects. Found at: {empty_objects:?}"
        );
    }

    #[test]
    fn section_markers_are_deprecated() {
        let config: PartialConfiguration =
            serde_json::from_str(r#"{ "migrations": { "sectionMarkers": "goose" } }"#).unwrap();
        assert_eq!(
            config.deprecations(),
            ["`migrations.sectionMarkers` is deprecated. Use `migrations.tool` instead."]
        );

        let config: PartialConfiguration =
            serde_json::from_str(r#"{ "migrations": { "tool": "goose" } }"#).unwrap();
        assert!(config.deprecations().is_empty());
    }

    /// A configuration that sets `plpgsqlCheck` still loads, and the setting is reported.
    #[test]
    fn plpgsql_check_is_deprecated() {
        let config: PartialConfiguration = serde_json::from_str(
            r#"{ "plpgsqlCheck": { "enabled": true, "extraWarnings": false } }"#,
        )
        .unwrap();
        assert_eq!(
            config.deprecations(),
            [PartialPlPgSqlCheckConfiguration::DEPRECATION]
        );

        assert!(PartialConfiguration::init().deprecations().is_empty());
    }
}
