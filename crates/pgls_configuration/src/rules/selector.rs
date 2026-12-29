use pgls_analyse::RuleFilter;

use std::str::FromStr;

/// Represents a rule group from any analyzer (linter, splinter, or pglinter)
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AnalyzerGroup {
    Linter(&'static str),
    Splinter(crate::splinter::RuleGroup),
    PgLinter(crate::pglinter::RuleGroup),
}

impl AnalyzerGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linter(group) => group,
            Self::Splinter(group) => group.as_str(),
            Self::PgLinter(group) => group.as_str(),
        }
    }

    pub const fn category_prefix(&self) -> &'static str {
        match self {
            Self::Linter(_) => "lint",
            Self::Splinter(_) => "splinter",
            Self::PgLinter(_) => "pglinter",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RuleSelector {
    Group(AnalyzerGroup),
    Rule(AnalyzerGroup, &'static str),
    /// Every linter rule: `lint`.
    AllLinterRules,
}

impl RuleSelector {
    /// The filters that select the same rules.
    pub fn filters(self) -> Vec<RuleFilter<'static>> {
        match self {
            RuleSelector::Group(group) => vec![RuleFilter::Group(group.as_str())],
            RuleSelector::Rule(group, name) => vec![RuleFilter::Rule(group.as_str(), name)],
            RuleSelector::AllLinterRules => crate::linter::LINTER_GROUPS
                .iter()
                .map(|group| RuleFilter::Group(group))
                .collect(),
        }
    }
}

impl FromStr for RuleSelector {
    type Err = String;
    fn from_str(selector: &str) -> Result<Self, Self::Err> {
        if let Some(rest) = selector.strip_prefix("splinter/") {
            return match rest.split_once('/') {
                Some((group_name, rule_name)) => {
                    let group = crate::splinter::RuleGroup::from_str(group_name)?;
                    crate::splinter::Rules::has_rule(group, rule_name)
                        .map(|rule| RuleSelector::Rule(AnalyzerGroup::Splinter(group), rule))
                        .ok_or_else(|| "This rule doesn't exist.".into())
                }
                None => crate::splinter::RuleGroup::from_str(rest)
                    .map(|group| RuleSelector::Group(AnalyzerGroup::Splinter(group)))
                    .map_err(|_| {
                        "This group doesn't exist. Use the syntax `<group>/<rule>` to specify a rule."
                            .into()
                    }),
            };
        }

        if let Some(rest) = selector.strip_prefix("pglinter/") {
            return match rest.split_once('/') {
                Some((group_name, rule_name)) => {
                    let group = crate::pglinter::RuleGroup::from_str(group_name)?;
                    crate::pglinter::Rules::has_rule(group, rule_name)
                        .map(|rule| RuleSelector::Rule(AnalyzerGroup::PgLinter(group), rule))
                        .ok_or_else(|| "This rule doesn't exist.".into())
                }
                None => crate::pglinter::RuleGroup::from_str(rest)
                    .map(|group| RuleSelector::Group(AnalyzerGroup::PgLinter(group)))
                    .map_err(|_| {
                        "This group doesn't exist. Use the syntax `<group>/<rule>` to specify a rule."
                            .into()
                    }),
            };
        }

        // Linter rules have flat IDs: `lint/<rule>` or `<rule>`. A group is selected by its name,
        // and every linter rule by `lint`.
        if selector == "lint" {
            return Ok(RuleSelector::AllLinterRules);
        }
        // `safety` selected every linter rule before 1.0, when all rules used to be in the
        // `safety` group. Selecting only the group now would silently select fewer rules.
        let replacement = match selector {
            "safety" => Some("lint".to_string()),
            _ => pgls_analyse::replacement_of_removed_id(
                selector,
                |name| crate::linter::LINTER_GROUPS.contains(&name),
                |name| {
                    crate::linter::LINTER_RULES
                        .iter()
                        .any(|rule| rule.name == name)
                },
            ),
        };
        if let Some(replacement) = replacement {
            return Err(format!(
                "`{selector}` was removed in 1.0. Use `{replacement}` instead."
            ));
        }
        let (prefixed, rest) = match selector.strip_prefix("lint/") {
            Some(rest) => (true, rest),
            None => (false, selector),
        };
        if let Some(rule) = crate::linter::LINTER_RULES
            .iter()
            .find(|rule| rule.name == rest)
        {
            return Ok(RuleSelector::Rule(
                AnalyzerGroup::Linter(rule.group),
                rule.name,
            ));
        }
        if prefixed || rest.contains('/') {
            return Err("This rule doesn't exist.".into());
        }
        crate::linter::LINTER_GROUPS
            .iter()
            .find(|group| **group == rest)
            .map(|group| RuleSelector::Group(AnalyzerGroup::Linter(group)))
            .ok_or_else(|| "This rule or group doesn't exist.".into())
    }
}

impl serde::Serialize for RuleSelector {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            RuleSelector::Group(AnalyzerGroup::Linter(group)) => serializer.serialize_str(group),
            RuleSelector::Group(group) => {
                let prefix = group.category_prefix();
                let group_name = group.as_str();
                serializer.serialize_str(&format!("{prefix}/{group_name}"))
            }
            RuleSelector::AllLinterRules => serializer.serialize_str("lint"),
            RuleSelector::Rule(group, rule_name) => {
                if matches!(group, AnalyzerGroup::Linter(_)) {
                    serializer.serialize_str(rule_name)
                } else {
                    let prefix = group.category_prefix();
                    let group_name = group.as_str();
                    serializer.serialize_str(&format!("{prefix}/{group_name}/{rule_name}"))
                }
            }
        }
    }
}

impl<'de> serde::Deserialize<'de> for RuleSelector {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = RuleSelector;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("<group>/<rule_name>")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match RuleSelector::from_str(v) {
                    Ok(result) => Ok(result),
                    Err(error) => Err(serde::de::Error::custom(error)),
                }
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for RuleSelector {
    fn schema_name() -> String {
        "RuleCode".to_string()
    }
    fn json_schema(r#gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        String::json_schema(r#gen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flat_selectors() {
        let rule = |name| {
            Ok(RuleSelector::Rule(
                AnalyzerGroup::Linter("destructive"),
                name,
            ))
        };
        assert_eq!(
            RuleSelector::from_str("banDropColumn"),
            rule("banDropColumn")
        );
        assert_eq!(
            RuleSelector::from_str("lint/banDropColumn"),
            rule("banDropColumn")
        );
        assert_eq!(
            RuleSelector::from_str("destructive"),
            Ok(RuleSelector::Group(AnalyzerGroup::Linter("destructive")))
        );
        assert_eq!(
            RuleSelector::from_str("lint"),
            Ok(RuleSelector::AllLinterRules)
        );
        assert_eq!(
            RuleSelector::AllLinterRules.filters().len(),
            crate::linter::LINTER_GROUPS.len()
        );
        assert!(RuleSelector::from_str("notARule").is_err());
        assert!(RuleSelector::from_str("lint/destructive/notARule").is_err());
    }

    #[test]
    fn removed_selectors_are_errors_that_name_the_replacement() {
        for (selector, replacement) in [
            ("safety", "lint"),
            ("lint/safety", "lint"),
            ("safety/banDropColumn", "banDropColumn"),
            ("lint/safety/banDropColumn", "banDropColumn"),
            ("lint/destructive", "destructive"),
            ("preferBigintOverInt", "preferBigInt"),
            ("lint/preferBigintOverSmallint", "preferBigInt"),
            (
                "safety/concurrentRefreshMatviewLock",
                "requireConcurrentRefreshMatview",
            ),
        ] {
            assert_eq!(
                RuleSelector::from_str(selector),
                Err(format!(
                    "`{selector}` was removed in 1.0. Use `{replacement}` instead."
                )),
                "{selector}"
            );
        }
    }

    #[test]
    fn serializes_to_parseable_selectors() {
        for selector in [
            RuleSelector::AllLinterRules,
            RuleSelector::Group(AnalyzerGroup::Linter("destructive")),
            RuleSelector::Rule(AnalyzerGroup::Linter("destructive"), "banDropColumn"),
        ] {
            let json = serde_json::to_string(&selector).unwrap();
            assert_eq!(
                serde_json::from_str::<RuleSelector>(&json).unwrap(),
                selector,
                "{json}"
            );
        }
    }
}
