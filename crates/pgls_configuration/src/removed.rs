//! The settings that 1.0 removed or renamed. A configuration that still sets one fails with an
//! error that names its replacement, instead of serde's unknown field error.

/// A setting of the configuration file that was removed or renamed.
#[derive(Debug, PartialEq, Eq)]
pub struct RemovedSetting {
    /// The keys from the root of the configuration to the setting.
    pub path: &'static [&'static str],
    /// What to do instead.
    pub replacement: &'static str,
}

impl RemovedSetting {
    pub const ALL: &[Self] = &[
        Self {
            path: &["plpgsqlCheck"],
            replacement: "PL/pgSQL bodies are checked by the linter's rules (see \
                docs/features/plpgsql.md). Remove it, and to keep plpgsql_check's other default \
                warnings, turn on `noShadowedParameters`, `noShadowedVariables`, \
                `noReservedKeywordNames`, `noQueryInExpression`, `noAutomaticVariableAssignment`, \
                `noUnusedFormatArguments`, `noUnusedExecuteParameters`, `noUnreadParameters` and \
                `volatilityMismatch`.",
        },
        Self {
            path: &["migrations", "sectionMarkers"],
            replacement: "Use `migrations.tool` instead.",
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

#[cfg(test)]
mod tests {
    use super::RemovedSetting;
    use crate::PartialConfiguration;

    fn error(json: &str) -> String {
        let configuration: serde_json::Value = serde_json::from_str(json).unwrap();
        let error = serde_json::from_str::<PartialConfiguration>(json).unwrap_err();
        RemovedSetting::error_message(&configuration, &error)
    }

    #[test]
    fn removed_settings_name_their_replacement() {
        assert_eq!(
            error(r#"{ "migrations": { "sectionMarkers": "goose" } }"#),
            "`migrations.sectionMarkers` was removed in 1.0. Use `migrations.tool` instead. \
             `postgres-language-server migrate` can rewrite it."
        );
        assert!(
            error(r#"{ "plpgsqlCheck": { "enabled": true } }"#)
                .starts_with("`plpgsqlCheck` was removed in 1.0. PL/pgSQL bodies are checked")
        );
    }

    /// Only the unknown field error of the setting at its path names a replacement.
    #[test]
    fn other_errors_keep_their_message() {
        for json in [
            r#"{ "sectionMarkers": "goose" }"#,
            r#"{ "migrations": { "tool": "flyway", "sectionMarkers": "goose" } }"#,
            r#"{ "linter": { "plpgsqlCheck": true } }"#,
        ] {
            assert!(!error(json).contains("removed in 1.0"), "{json}");
        }
    }
}
