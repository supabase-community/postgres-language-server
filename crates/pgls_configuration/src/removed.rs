//! The settings and command line flags that 1.0 removed or renamed. A configuration or command
//! line that still uses one fails with an error that names its replacement, instead of the
//! unknown field error of serde or the unknown flag error of bpaf.

use std::ffi::OsStr;

/// A setting of the configuration file that was removed or renamed.
#[derive(Debug, PartialEq, Eq)]
pub struct RemovedSetting {
    /// The keys from the root of the configuration to the setting.
    pub path: &'static [&'static str],
    /// What to do instead.
    pub replacement: &'static str,
    /// How `postgres-language-server migrate` rewrites it.
    pub migration: SettingMigration,
}

/// How `postgres-language-server migrate` rewrites a [`RemovedSetting`], see
/// [`crate::ConfigurationMigration`].
#[derive(Debug, PartialEq, Eq)]
pub enum SettingMigration {
    /// The setting moves to this path, unless the configuration sets that already.
    Move(&'static [&'static str]),
    /// The setting is deleted, and its replacement printed.
    Delete,
    /// The rules of `linter.rules.safety` move to `linter.rules`, under their current names.
    SafetyRules,
}

impl RemovedSetting {
    pub const ALL: &[Self] = &[
        Self {
            path: &["linter", "rules", "safety"],
            replacement: "Configure the rules directly in `linter.rules`, and groups in \
                `linter.groups`.",
            migration: SettingMigration::SafetyRules,
        },
        Self {
            path: &["plpgsqlCheck"],
            replacement: "PL/pgSQL bodies are checked by the linter's rules (see \
                docs/features/plpgsql.md). Remove it, and to keep plpgsql_check's other default \
                warnings, turn on `noShadowedParameters`, `noShadowedVariables`, \
                `noReservedKeywordNames`, `noQueryInExpression`, `noAutomaticVariableAssignment`, \
                `noUnusedFormatArguments`, `noUnusedExecuteParameters`, `noUnreadParameters` and \
                `volatilityMismatch`.",
            migration: SettingMigration::Delete,
        },
        Self {
            path: &["migrations", "sectionMarkers"],
            replacement: "Use `migrations.tool` instead.",
            migration: SettingMigration::Move(&["migrations", "tool"]),
        },
        Self {
            path: &["typecheck", "searchPath"],
            replacement: "Use `db.searchPath` instead.",
            migration: SettingMigration::Move(&["db", "searchPath"]),
        },
    ];

    /// The removed setting that `error` is about, if it is serde's unknown field error for one
    /// that `configuration` sets. `error` is the error of deserializing `configuration`.
    pub fn of_error(
        configuration: &serde_json::Value,
        error: &serde_json::Error,
    ) -> Option<&'static Self> {
        let message = error.to_string();
        Self::ALL.iter().find(|setting| {
            setting
                .path
                .last()
                .is_some_and(|name| message.starts_with(&format!("unknown field `{name}`")))
                && setting
                    .path
                    .iter()
                    .try_fold(configuration, |value, key| value.get(key))
                    .is_some()
        })
    }

    /// The message of `error`, the error of deserializing `configuration`: for a removed setting,
    /// one that names its replacement, see [`Self::message`].
    pub fn error_message(configuration: &serde_json::Value, error: &serde_json::Error) -> String {
        Self::of_error(configuration, error).map_or_else(|| error.to_string(), Self::message)
    }

    /// The error that a configuration which sets this setting fails with.
    pub fn message(&self) -> String {
        format!(
            "`{}` was removed in 1.0. {} `postgres-language-server migrate` can rewrite it.",
            self.path.join("."),
            self.replacement
        )
    }
}

/// A command line flag that was removed or renamed.
#[derive(Debug, PartialEq, Eq)]
pub struct RemovedFlag {
    pub flag: &'static str,
    /// The flag that replaces it.
    pub replacement: &'static str,
}

impl RemovedFlag {
    pub const ALL: &[Self] = &[
        Self {
            flag: "--section-markers",
            replacement: "--migration-tool",
        },
        Self {
            flag: "--search_path",
            replacement: "--search-path",
        },
        Self {
            flag: "--conn_timeout_secs",
            replacement: "--conn-timeout-secs",
        },
        Self {
            flag: "--allow_statement_executions_against",
            replacement: "--allow-statement-executions-against",
        },
    ];

    /// The first removed flag in `args`, the arguments of a command line without the program,
    /// up to `--`. A flag counts with and without `=` and its value. O(args).
    pub fn find(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Option<&'static Self> {
        for arg in args {
            let Some(arg) = arg.as_ref().to_str() else {
                continue;
            };
            if arg == "--" {
                break;
            }
            let name = arg.split_once('=').map_or(arg, |(name, _)| name);
            if let Some(flag) = Self::ALL.iter().find(|flag| flag.flag == name) {
                return Some(flag);
            }
        }
        None
    }

    /// The error that a command line which uses this flag fails with. `migrate` rewrites
    /// configuration files and SQL, not the scripts that run the CLI, so it doesn't mention it.
    pub fn message(&self) -> String {
        format!(
            "`{}` was removed in 1.0. Use `{}` instead.",
            self.flag, self.replacement
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{RemovedFlag, RemovedSetting};
    use crate::PartialConfiguration;

    fn error(json: &str) -> String {
        let configuration: serde_json::Value = serde_json::from_str(json).unwrap();
        let error = serde_json::from_str::<PartialConfiguration>(json).unwrap_err();
        RemovedSetting::error_message(&configuration, &error)
    }

    #[test]
    fn removed_settings_name_their_replacement() {
        assert_eq!(
            error(r#"{ "linter": { "rules": { "safety": { "banDropColumn": "off" } } } }"#),
            "`linter.rules.safety` was removed in 1.0. Configure the rules directly in \
             `linter.rules`, and groups in `linter.groups`. `postgres-language-server migrate` \
             can rewrite it."
        );
        assert_eq!(
            error(r#"{ "migrations": { "sectionMarkers": "goose" } }"#),
            "`migrations.sectionMarkers` was removed in 1.0. Use `migrations.tool` instead. \
             `postgres-language-server migrate` can rewrite it."
        );
        assert!(
            error(r#"{ "plpgsqlCheck": { "enabled": true } }"#)
                .starts_with("`plpgsqlCheck` was removed in 1.0. PL/pgSQL bodies are checked")
        );
        assert_eq!(
            error(r#"{ "typecheck": { "searchPath": ["app"] } }"#),
            "`typecheck.searchPath` was removed in 1.0. Use `db.searchPath` instead. \
             `postgres-language-server migrate` can rewrite it."
        );
    }

    /// Only the unknown field error of the setting at its path names a replacement.
    #[test]
    fn other_errors_keep_their_message() {
        for json in [
            r#"{ "sectionMarkers": "goose" }"#,
            r#"{ "migrations": { "tool": "flyway", "sectionMarkers": "goose" } }"#,
            r#"{ "linter": { "plpgsqlCheck": true } }"#,
            r#"{ "safety": {} }"#,
            r#"{ "linter": { "safety": {} } }"#,
            r#"{ "linter": { "rules": { "banDropColumn": 1, "safety": {} } } }"#,
            r#"{ "searchPath": ["app"] }"#,
            r#"{ "typecheck": { "enabled": 1, "searchPath": ["app"] } }"#,
            r#"{ "linter": { "searchPath": ["app"] } }"#,
        ] {
            assert!(!error(json).contains("removed in 1.0"), "{json}");
        }
    }

    #[test]
    fn removed_flags_are_found_before_the_end_of_the_options() {
        let find = |args: &[&str]| RemovedFlag::find(args).map(|flag| flag.flag);
        assert_eq!(
            find(&["check", "--section-markers", "dbmate", "a.sql"]),
            Some("--section-markers")
        );
        assert_eq!(
            find(&["check", "--section-markers=dbmate"]),
            Some("--section-markers")
        );
        assert_eq!(find(&["check", "--migration-tool", "dbmate"]), None);
        assert_eq!(find(&["check", "--", "--section-markers"]), None);
        assert_eq!(
            find(&["check", "--search_path", "app", "a.sql"]),
            Some("--search_path")
        );
        assert_eq!(
            find(&["check", "--conn_timeout_secs=5"]),
            Some("--conn_timeout_secs")
        );
        assert_eq!(find(&["check", "--search-path", "app"]), None);
        assert_eq!(find(&["check", "--", "--search_path"]), None);
    }
}
