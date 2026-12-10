//! Combines rule, group, and preset settings into the effective configuration of each linter
//! rule.
//!
//! Precedence, from highest to lowest:
//! 1. `linter.rules.<rule>`
//! 2. `linter.groups.<group>`
//! 3. the presets `linter.rules.all` and `linter.rules.recommended` (never enabling `nursery`)

use pgls_analyse::{MetadataRegistry, RuleFilter};
use pgls_analyser::{LinterRules, RuleOptions};
use pgls_diagnostics::{Category, Severity};
use rustc_hash::FxHashSet;

use super::{Groups, LINTER_RULES, LinterRuleMetadata, Rules};
use crate::rules::RulePlainConfiguration;

/// The rule settings of the linter.
#[derive(Clone, Copy, Debug)]
pub struct LinterRuleSettings<'a> {
    rules: &'a Rules,
    groups: &'a Groups,
}

impl<'a> LinterRuleSettings<'a> {
    pub fn new(rules: &'a Rules, groups: &'a Groups) -> Self {
        Self { rules, groups }
    }

    /// The effective level of a rule. `None` if the rule doesn't exist.
    pub fn level(&self, rule: &str) -> Option<RulePlainConfiguration> {
        let metadata = find_rule(rule)?;
        Some(
            self.configured_level(metadata)
                .unwrap_or_else(|| self.preset_level(metadata)),
        )
    }

    /// The rules that are enabled.
    pub fn as_enabled_rules(&self) -> FxHashSet<RuleFilter<'static>> {
        LINTER_RULES
            .iter()
            .filter(|metadata| self.level(metadata.name) != Some(RulePlainConfiguration::Off))
            .map(|metadata| RuleFilter::Rule(metadata.group, metadata.name))
            .collect()
    }

    /// The rules that are explicitly turned off by a rule or group setting.
    pub fn as_disabled_rules(&self) -> FxHashSet<RuleFilter<'static>> {
        LINTER_RULES
            .iter()
            .filter(|metadata| self.configured_level(metadata) == Some(RulePlainConfiguration::Off))
            .map(|metadata| RuleFilter::Rule(metadata.group, metadata.name))
            .collect()
    }

    /// The severity of a diagnostic of the category `lint/<rule>`. Also accepts the former
    /// `lint/<group>/<rule>`.
    pub fn get_severity_from_code(&self, category: &Category) -> Option<Severity> {
        let mut parts = category.name().split('/');
        if parts.next() != Some("lint") {
            return None;
        }
        let rule = parts.next_back()?;
        let metadata = find_rule(rule)?;
        match self.level(rule)? {
            RulePlainConfiguration::Off => Some(metadata.severity),
            level => Some(level.into()),
        }
    }

    /// Passes the configured rule options to the analyser.
    pub fn push_to_analyser_rules(
        &self,
        metadata: &MetadataRegistry,
        analyser_rules: &mut LinterRules,
    ) {
        for rule in LINTER_RULES {
            let Some(options) = self.rule_options(rule.name) else {
                continue;
            };
            if let Some(key) = metadata.find_rule(rule.group, rule.name) {
                analyser_rules.push_rule(key, options);
            }
        }
    }

    /// The level set by a rule or group setting.
    fn configured_level(&self, rule: &LinterRuleMetadata) -> Option<RulePlainConfiguration> {
        self.rules
            .rule_level(rule.name)
            .or_else(|| self.groups.level(rule.group))
    }

    fn preset_level(&self, rule: &LinterRuleMetadata) -> RulePlainConfiguration {
        let all = self.rules.all;
        let recommended = self.rules.recommended;

        let enabled = rule.group != "nursery"
            && (all == Some(true) || (recommended != Some(false) && rule.recommended));
        if enabled {
            severity_level(rule.severity)
        } else {
            RulePlainConfiguration::Off
        }
    }

    fn rule_options(&self, rule: &str) -> Option<RuleOptions> {
        self.rules.rule_options(rule)
    }
}

/// The nested `linter.rules.safety` from before rule IDs were flat, which 1.0 removed. It isn't
/// in the JSON schema, and setting it fails with an error that names what replaces it, since the
/// rules it configures would otherwise silently fall back to their defaults.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RemovedSafetyRules;

impl RemovedSafetyRules {
    /// The error for a configuration that sets it.
    pub const ERROR: &str = "`linter.rules.safety` was removed in 1.0. Configure the rules \
        directly in `linter.rules`, and groups in `linter.groups`; \
        `postgres-language-server migrate` can rewrite it.";
}

impl<'de> serde::Deserialize<'de> for RemovedSafetyRules {
    fn deserialize<D: serde::Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        Err(serde::de::Error::custom(Self::ERROR))
    }
}

impl crate::Merge for RemovedSafetyRules {
    fn merge_with(&mut self, _: Self) {}
}

fn find_rule(rule: &str) -> Option<&'static LinterRuleMetadata> {
    LINTER_RULES
        .binary_search_by(|metadata| metadata.name.cmp(rule))
        .ok()
        .and_then(|index| LINTER_RULES.get(index))
}

fn severity_level(severity: Severity) -> RulePlainConfiguration {
    match severity {
        Severity::Error | Severity::Fatal => RulePlainConfiguration::Error,
        Severity::Warning => RulePlainConfiguration::Warn,
        Severity::Hint | Severity::Information => RulePlainConfiguration::Info,
    }
}

#[cfg(test)]
mod tests {
    use pgls_diagnostics::category;

    use super::*;

    fn settings(json: serde_json::Value) -> (Rules, Groups) {
        let rules = serde_json::from_value(json["rules"].clone()).unwrap();
        let groups = json
            .get("groups")
            .map(|groups| serde_json::from_value(groups.clone()).unwrap())
            .unwrap_or_default();
        (rules, groups)
    }

    fn enabled(rules: &Rules, groups: &Groups, rule: &str) -> bool {
        LinterRuleSettings::new(rules, groups)
            .as_enabled_rules()
            .iter()
            .any(|filter| matches!(filter, RuleFilter::Rule(_, name) if *name == rule))
    }

    #[test]
    fn recommended_rules_are_enabled_by_default() {
        let (rules, groups) = settings(serde_json::json!({ "rules": {} }));
        assert!(enabled(&rules, &groups, "banDropColumn"));
        assert!(!enabled(&rules, &groups, "preferBigInt"));

        let (rules, groups) = settings(serde_json::json!({ "rules": { "recommended": false } }));
        assert!(!enabled(&rules, &groups, "banDropColumn"));

        let (rules, groups) = settings(serde_json::json!({ "rules": { "all": true } }));
        assert!(enabled(&rules, &groups, "preferBigInt"));
    }

    #[test]
    fn flat_rules_with_options() {
        let (rules, groups) = settings(serde_json::json!({
            "rules": {
                "banDropColumn": "off",
                "preferBigInt": { "level": "warn", "options": { "checkSmallint": false } }
            }
        }));
        let settings = LinterRuleSettings::new(&rules, &groups);
        assert_eq!(
            settings.level("banDropColumn"),
            Some(RulePlainConfiguration::Off)
        );
        assert_eq!(
            settings.level("preferBigInt"),
            Some(RulePlainConfiguration::Warn)
        );
        assert!(
            settings
                .as_disabled_rules()
                .contains(&RuleFilter::Rule("destructive", "banDropColumn"))
        );

        let options = rules
            .prefer_big_int
            .as_ref()
            .unwrap()
            .get_options_ref()
            .unwrap();
        assert!(options.check_int);
        assert!(!options.check_smallint);
    }

    #[test]
    fn groups_apply_unless_a_rule_is_configured() {
        let (rules, groups) = settings(serde_json::json!({
            "rules": { "banTruncate": "error" },
            "groups": { "destructive": "off", "style": "info" }
        }));
        let settings = LinterRuleSettings::new(&rules, &groups);
        assert_eq!(
            settings.level("banDropColumn"),
            Some(RulePlainConfiguration::Off)
        );
        assert_eq!(
            settings.level("banTruncate"),
            Some(RulePlainConfiguration::Error)
        );
        assert_eq!(
            settings.level("preferBigInt"),
            Some(RulePlainConfiguration::Info)
        );
        assert!(
            settings
                .as_disabled_rules()
                .contains(&RuleFilter::Rule("destructive", "banDropColumn"))
        );
    }

    #[test]
    fn severity_from_code() {
        let (rules, groups) = settings(serde_json::json!({
            "rules": { "banDropColumn": "info" }
        }));
        let settings = LinterRuleSettings::new(&rules, &groups);
        assert_eq!(
            settings.get_severity_from_code(category!("lint/banDropColumn")),
            Some(Severity::Information)
        );
        assert_eq!(
            settings.get_severity_from_code(category!("lint/banTruncate")),
            find_rule("banTruncate").map(|rule| rule.severity)
        );
    }

    #[test]
    fn removed_safety_rules_are_an_error() {
        let error = serde_json::from_value::<Rules>(serde_json::json!({
            "safety": { "banDropColumn": "off" }
        }))
        .unwrap_err();
        assert!(
            error.to_string().starts_with(RemovedSafetyRules::ERROR),
            "{error}"
        );
    }
}
