//! The settings and command line flags that 1.0 removed or renamed. A configuration or command
//! line that still uses one fails with an error that names its replacement, instead of the
//! unknown field error of serde or the unknown flag error of bpaf.

/// A setting of the configuration file that was removed or renamed.
#[derive(Debug, PartialEq, Eq)]
pub struct RemovedSetting {
    /// The keys from the root of the configuration to the setting.
    pub path: &'static [&'static str],
    /// What to do instead.
    pub replacement: &'static str,
}

impl RemovedSetting {
    pub const ALL: &[Self] = &[Self {
        path: &["linter", "rules", "safety"],
        replacement: "Configure the rules directly in `linter.rules`, and groups in \
            `linter.groups`.",
    }];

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
            error(r#"{ "linter": { "rules": { "safety": { "banDropColumn": "off" } } } }"#),
            "`linter.rules.safety` was removed in 1.0. Configure the rules directly in \
             `linter.rules`, and groups in `linter.groups`. `postgres-language-server migrate` \
             can rewrite it."
        );
    }

    /// Only the unknown field error of the setting at its path names a replacement.
    #[test]
    fn other_errors_keep_their_message() {
        for json in [
            r#"{ "safety": {} }"#,
            r#"{ "linter": { "safety": {} } }"#,
            r#"{ "linter": { "rules": { "banDropColumn": 1, "safety": {} } } }"#,
        ] {
            assert!(!error(json).contains("removed in 1.0"), "{json}");
        }
    }
}
