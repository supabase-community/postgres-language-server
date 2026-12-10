use pgls_analyse::{PlpgsqlCheckSwitches, RegistryVisitor, RuleFilter, RuleGroup, RuleMeta};
use pgls_diagnostics::{Category, Diagnostic, MessageAndDescription, Severity};
use pgls_text_size::{TextRange, TextSize};

/// A problem with a suppression comment. A warning, except for a comment in a form that 1.0
/// removed, which is an error, since it suppresses nothing.
#[derive(Clone, Debug, Diagnostic, PartialEq)]
#[diagnostic(category = "lint")]
pub struct SuppressionDiagnostic {
    #[location(span)]
    pub span: TextRange,
    #[description]
    #[message]
    pub message: MessageAndDescription,
    #[severity]
    pub severity: Severity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SuppressionKind {
    File,
    Line,
    Start,
    End,
}

impl SuppressionKind {
    /// The kind of a suppression with the tag `tag`, like `pgls-ignore-all`.
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "pgls-ignore-all" => Some(Self::File),
            "pgls-ignore-start" => Some(Self::Start),
            "pgls-ignore-end" => Some(Self::End),
            "pgls-ignore" => Some(Self::Line),
            _ => None,
        }
    }

    /// The tag that replaces `tag`, a tag that 1.0 removed like `pgt-ignore-all`.
    pub(crate) fn replacement_of_removed_tag(tag: &str) -> Option<String> {
        let replacement = format!("pgls-{}", tag.strip_prefix("pgt-")?);
        Self::from_tag(&replacement).map(|_| replacement)
    }
}

#[derive(Debug, PartialEq, Clone, Eq)]
/// Represents the suppressed rule, as written in the suppression comment.
/// e.g. `banDropColumn`, or `lint/safety`, or just `lint`.
/// The format of a rule specifier string is `<category>(/<group>(/<rule>))`.
///
/// `RuleSpecifier` can only be constructed from a `&str` that matches a valid
/// [pgls_diagnostics::Category].
pub(crate) enum RuleSpecifier {
    Category(String),
    Group(String, String),
    Rule(String, String, String),
}

/// Whether the analyser has a group named `name`. It visits the groups but not their rules, and
/// doesn't allocate.
struct GroupLookup<'a> {
    name: &'a str,
    found: bool,
}

impl RegistryVisitor for GroupLookup<'_> {
    fn record_group<G: RuleGroup>(&mut self) {
        self.found |= G::NAME == self.name;
    }

    fn record_rule<R>(&mut self)
    where
        R: RuleMeta + 'static,
    {
    }
}

impl RuleSpecifier {
    /// The rule specifier of a diagnostic's category, if it has one that a suppression can name.
    pub(crate) fn of<D: Diagnostic>(diagnostic: &D) -> Option<Self> {
        Self::try_from(diagnostic.category()?.name()).ok()
    }

    fn is_lint_group(group: &str) -> bool {
        let mut lookup = GroupLookup {
            name: group,
            found: false,
        };
        pgls_analyser::visit_registry(&mut lookup);
        lookup.found || matches!(group, "typecheck" | "nursery")
    }

    pub(crate) fn category(&self) -> &str {
        match self {
            RuleSpecifier::Category(rule_category) => rule_category,
            RuleSpecifier::Group(rule_category, _) => rule_category,
            RuleSpecifier::Rule(rule_category, _, _) => rule_category,
        }
    }

    pub(crate) fn group(&self) -> Option<&str> {
        match self {
            RuleSpecifier::Category(_) => None,
            RuleSpecifier::Group(_, gr) => Some(gr),
            RuleSpecifier::Rule(_, gr, _) => Some(gr),
        }
    }

    pub(crate) fn rule(&self) -> Option<&str> {
        match self {
            RuleSpecifier::Rule(_, _, ru) => Some(ru),
            _ => None,
        }
    }

    /// Whether the switches of plpgsql_check turn off the lint rule of this specifier: any rule
    /// once `check` is off, otherwise a rule that ports a check of a class that is off.
    pub(crate) fn is_turned_off_by(&self, switches: &PlpgsqlCheckSwitches) -> bool {
        self.category() == "lint"
            && switches.turn_off(
                self.rule()
                    .and_then(|rule| pgls_analyser::METADATA.plpgsql_check_switch(rule)),
            )
    }

    pub(crate) fn is_disabled(&self, disabled_rules: &[RuleFilter<'_>]) -> bool {
        let (group, rule) = match self {
            RuleSpecifier::Rule(category, group, rule) if category == "lint" => {
                let actual_group: &str = if group.is_empty() {
                    pgls_analyser::METADATA.group_of(rule).unwrap_or("")
                } else {
                    group.as_str()
                };
                (Some(actual_group), Some(rule.as_str()))
            }
            RuleSpecifier::Group(category, group) if category == "lint" => {
                (Some(group.as_str()), None)
            }
            _ => (None, None),
        };
        disabled_rules.iter().any(|filter| match filter {
            RuleFilter::Group(g) => group == Some(*g),
            RuleFilter::Rule(g, r) => group == Some(*g) && rule == Some(*r),
        })
    }
}

impl From<&Category> for RuleSpecifier {
    fn from(category: &Category) -> Self {
        let mut specifiers = category.name().split('/').map(|s| s.to_string());

        let category_str = specifiers.next();
        let group = specifiers.next();
        let rule = specifiers.next();

        match (category_str, group, rule) {
            (Some(c), Some(g), Some(r)) => RuleSpecifier::Rule(c, g, r),
            (Some(c), Some(g), None) => RuleSpecifier::Group(c, g),
            (Some(c), None, None) => RuleSpecifier::Category(c),
            _ => unreachable!(),
        }
    }
}

impl TryFrom<&str> for RuleSpecifier {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let invalid = || "Invalid rule.".to_string();
        let parts: Vec<_> = value.split('/').collect();
        match parts.as_slice() {
            ["lint"] => Ok(Self::Category("lint".into())),
            ["lint", rule] => {
                if pgls_analyser::METADATA.group_of(rule).is_none() {
                    return Err(invalid());
                }
                Ok(Self::Rule("lint".into(), String::new(), (*rule).into()))
            }
            ["typecheck"] => Ok(Self::Category("typecheck".into())),
            [group] if RuleSpecifier::is_lint_group(group) => {
                Ok(Self::Group("lint".into(), (*group).into()))
            }
            [rule] if pgls_analyser::METADATA.group_of(rule).is_some() => {
                Ok(Self::Rule("lint".into(), String::new(), (*rule).into()))
            }
            [_] | [_, _] | [_, _, _] => value
                .parse::<&Category>()
                .map(RuleSpecifier::from)
                .map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suppression {
    pub(crate) suppression_range: TextRange,
    pub(crate) kind: SuppressionKind,
    pub(crate) rule_specifier: RuleSpecifier,
    #[allow(dead_code, reason = "parsed and tested, but not shown to the user yet")]
    pub(crate) explanation: Option<String>,
}

impl Suppression {
    /// The suppression comment on `line`: the line without its leading whitespace, if it then
    /// starts with `-- pgls-ignore`, or with the `-- pgt-ignore` that 1.0 removed, which
    /// [`Suppression::from_line`] reports. Whitespace is any Unicode whitespace, so
    /// that a comment indented with a non-breaking space (e.g. pasted from a web page) is a
    /// suppression too. The parser and [`Suppression::from_line`] both use this, so they agree on
    /// which lines are suppressions.
    pub(crate) fn comment_on(line: &str) -> Option<&str> {
        let comment = line.trim_start();
        (comment.starts_with("-- pgt-ignore") || comment.starts_with("-- pgls-ignore"))
            .then_some(comment)
    }

    /// Creates a suppression from a suppression comment line, which `line` must start with after
    /// leading whitespace (see [`Suppression::comment_on`]). Returns an error for any other line.
    pub(crate) fn from_line(line: &str, offset: &TextSize) -> Result<Self, SuppressionDiagnostic> {
        let Some(start_trimmed) = Self::comment_on(line) else {
            return Err(SuppressionDiagnostic {
                span: TextRange::at(*offset, TextSize::of(line)),
                message: MessageAndDescription::from(
                    "This is not a suppression comment.".to_string(),
                ),
                severity: Severity::Warning,
            });
        };
        let leading_whitespace_offset = TextSize::of(line) - TextSize::of(start_trimmed);
        let trimmed = start_trimmed.trim_end();

        let full_offset = *offset + leading_whitespace_offset;
        let span = TextRange::at(full_offset, TextSize::of(trimmed));

        let (line, explanation) = match trimmed.split_once(':') {
            Some((suppr, explanation)) => (suppr, Some(explanation.trim())),
            None => (trimmed, None),
        };

        let mut parts = line.split_whitespace();

        let _ = parts.next();
        // The line starts with `-- pgt-ignore` or `-- pgls-ignore`, so the tag is there.
        let tag = parts.next().unwrap_or_default();
        let Some(kind) = SuppressionKind::from_tag(tag) else {
            if let Some(replacement) = SuppressionKind::replacement_of_removed_tag(tag) {
                return Err(SuppressionDiagnostic::removed(span, tag, &replacement));
            }
            return Err(SuppressionDiagnostic {
                span,
                message: MessageAndDescription::from(format!(
                    "'{tag}' is not a valid suppression tag.",
                )),
                severity: Severity::Warning,
            });
        };

        let specifier_str = match parts.next() {
            Some(it) => it,
            None => {
                return Err(SuppressionDiagnostic {
                    span,
                    message: MessageAndDescription::from(
                        "You must specify which lints to suppress.".to_string(),
                    ),
                    severity: Severity::Warning,
                });
            }
        };

        // The category of the plpgsql_check integration, which 1.0 removed.
        if specifier_str == "plpgsql_check" {
            return Err(SuppressionDiagnostic {
                span,
                message: MessageAndDescription::from(
                    "`plpgsql_check` was removed in 1.0: the plpgsql_check integration no longer \
                     runs, and the rules that port its checks report under their own names. \
                     Suppress the rule that reports the finding instead, like \
                     `-- pgls-ignore noUnusedVariables`."
                        .to_string(),
                ),
                severity: Severity::Error,
            });
        }

        if let Some(replacement) = pgls_analyser::replacement_of_removed_id(specifier_str) {
            return Err(SuppressionDiagnostic::removed(
                span,
                specifier_str,
                &replacement,
            ));
        }
        let rule_specifier =
            RuleSpecifier::try_from(specifier_str).map_err(|e| SuppressionDiagnostic {
                span,
                message: MessageAndDescription::from(e),
                severity: Severity::Warning,
            })?;

        Ok(Self {
            rule_specifier,
            kind,
            suppression_range: span,
            explanation: explanation.map(|e| e.to_string()),
        })
    }

    pub(crate) fn matches(&self, diagnostic_specifier: &RuleSpecifier) -> bool {
        let d_category = diagnostic_specifier.category();
        let d_group = diagnostic_specifier.group();
        let d_rule = diagnostic_specifier.rule();

        match &self.rule_specifier {
            RuleSpecifier::Category(cat) if cat == "typecheck" => {
                d_category == "typecheck"
                    || (d_category == "lint"
                        && (d_group == Some("typecheck")
                            || d_rule.is_some_and(|rule| {
                                pgls_analyser::METADATA.group_of(rule) == Some("typecheck")
                            })))
            }
            RuleSpecifier::Category(cat) => cat == d_category,
            RuleSpecifier::Group(cat, group) if cat == "lint" => {
                (d_category == "typecheck" && group == "typecheck")
                    || (d_category == "lint"
                        && (d_group == Some(group.as_str())
                            || d_rule.is_some_and(|rule| {
                                pgls_analyser::METADATA.group_of(rule) == Some(group.as_str())
                            })))
            }
            RuleSpecifier::Group(cat, group) => {
                cat == d_category && Some(group.as_str()) == d_group
            }
            RuleSpecifier::Rule(cat, _, rule) if cat == "lint" => {
                d_category == "lint" && d_rule == Some(rule.as_str())
            }
            RuleSpecifier::Rule(cat, group, rule) => {
                cat == d_category
                    && Some(group.as_str()) == d_group
                    && Some(rule.as_str()) == d_rule
            }
        }
    }

    pub(crate) fn to_disabled_diagnostic(&self) -> SuppressionDiagnostic {
        SuppressionDiagnostic {
            span: self.suppression_range,
            message: MessageAndDescription::from(
                "This rule has been disabled via the configuration. The suppression has no effect."
                    .to_string(),
            ),
            severity: Severity::Warning,
        }
    }
}

impl SuppressionDiagnostic {
    /// The error for a suppression comment that writes `removed`, a form that 1.0 removed, where
    /// it now writes `replacement`. The comment suppresses nothing, so the diagnostics it meant to
    /// suppress are reported too.
    fn removed(span: TextRange, removed: &str, replacement: &str) -> Self {
        Self {
            span,
            message: MessageAndDescription::from(format!(
                "`{removed}` was removed in 1.0, so this comment suppresses nothing. Use \
                 `{replacement}` instead. `postgres-language-server migrate` can rewrite it."
            )),
            severity: Severity::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RangeSuppression {
    pub(crate) suppressed_range: TextRange,
    pub(crate) start_suppression: Suppression,
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgls_text_size::{TextRange, TextSize};

    #[test]
    fn test_suppression_from_line_rule() {
        let line = "-- pgls-ignore banDropColumn: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Rule(
                "lint".to_string(),
                "".to_string(),
                "banDropColumn".to_string()
            )
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_group() {
        let line = "-- pgls-ignore safety: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Group("lint".to_string(), "safety".to_string())
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_category() {
        let line = "-- pgls-ignore lint";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Category("lint".to_string())
        );
    }

    #[test]
    fn test_suppression_from_line_category_with_explanation() {
        let line = "-- pgls-ignore lint: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Category("lint".to_string())
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_file_kind() {
        let line = "-- pgls-ignore-all banDropColumn: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::File);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Rule(
                "lint".to_string(),
                "".to_string(),
                "banDropColumn".to_string()
            )
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_start_kind() {
        let line = "-- pgls-ignore-start banDropColumn: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Start);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Rule(
                "lint".to_string(),
                "".to_string(),
                "banDropColumn".to_string()
            )
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_end_kind() {
        let line = "-- pgls-ignore-end banDropColumn: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::End);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Rule(
                "lint".to_string(),
                "".to_string(),
                "banDropColumn".to_string()
            )
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_suppression_from_line_non_ascii_whitespace() {
        let line = "\u{00A0}-- pgls-ignore\u{00A0}banDropColumn";
        let suppression = Suppression::from_line(line, &TextSize::new(10)).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(suppression.rule_specifier.rule(), Some("banDropColumn"));
        assert_eq!(
            suppression.suppression_range,
            TextRange::new(TextSize::new(12), TextSize::new(10) + TextSize::of(line))
        );

        // Any other line is an error, not a panic.
        assert!(
            Suppression::from_line("select 1; -- pgls-ignore lint", &TextSize::new(0)).is_err()
        );
        assert!(Suppression::from_line("", &TextSize::new(0)).is_err());
    }

    #[test]
    fn test_suppression_span_with_offset() {
        let line = "    \n-- pgls-ignore banDropColumn: explanation";
        let offset = TextSize::new(5);
        let suppression = Suppression::from_line(line, &offset).unwrap();

        let expected_start = offset + TextSize::new(5);
        let expected_len = TextSize::new(line.trim_ascii().len() as u32);

        let expected_end = expected_start + expected_len;
        let expected_span = TextRange::new(expected_start, expected_end);

        assert_eq!(suppression.suppression_range, expected_span);
    }

    #[test]
    fn test_suppression_from_line_invalid_tag_and_missing_specifier() {
        let lines = vec![
            "-- pgls-ignore-foo banDropColumn: explanation",
            "-- pgls-ignore foo banDropColumn: explanation",
            "-- pgls-ignore xyz banDropColumn: explanation",
            "-- pgls-ignore",
        ];
        let offset = &TextSize::new(0);
        for line in lines {
            let result = Suppression::from_line(line, offset);
            assert!(result.is_err(), "Expected error for line: {line}");
        }
    }

    #[test]
    fn test_suppression_matches() {
        let cases = vec![
            // the category works for all groups & rules
            ("-- pgls-ignore lint", "lint/banDropNotNull", true),
            ("-- pgls-ignore lint", "lint/banDropColumn", true),
            // the group works for all rules in that group
            ("-- pgls-ignore destructive", "lint/banDropColumn", true),
            ("-- pgls-ignore lint", "typecheck", false),
            ("-- pgls-ignore safety", "typecheck", false),
            // a specific supppression only works for that same rule
            ("-- pgls-ignore banDropColumn", "lint/banDropColumn", true),
            ("-- pgls-ignore banDropColumn", "lint/banDropTable", false),
        ];

        let offset = &TextSize::new(0);

        for (suppr_line, specifier_str, expected) in cases {
            let suppression = Suppression::from_line(suppr_line, offset).unwrap();
            let specifier = RuleSpecifier::try_from(specifier_str).unwrap();
            assert_eq!(
                suppression.matches(&specifier),
                expected,
                "Suppression line '{suppr_line}' vs specifier '{specifier_str}' should be {expected}"
            );
        }
    }

    #[test]
    fn flat_specifiers_are_normalized_and_validated() {
        assert_eq!(
            RuleSpecifier::try_from("banDropColumn").unwrap(),
            RuleSpecifier::try_from("lint/banDropColumn").unwrap()
        );
        assert!(RuleSpecifier::try_from("notARule").is_err());
        assert_eq!(
            RuleSpecifier::try_from("destructive").unwrap(),
            RuleSpecifier::Group("lint".into(), "destructive".into())
        );
        assert_eq!(
            RuleSpecifier::try_from("nursery").unwrap(),
            RuleSpecifier::Group("lint".into(), "nursery".into())
        );
    }

    #[test]
    fn removed_forms_are_errors_that_name_the_replacement() {
        let cases = [
            ("-- pgt-ignore banDropColumn", "pgt-ignore", "pgls-ignore"),
            (
                "-- pgt-ignore-all lint",
                "pgt-ignore-all",
                "pgls-ignore-all",
            ),
            (
                "-- pgt-ignore-start lint",
                "pgt-ignore-start",
                "pgls-ignore-start",
            ),
            (
                "-- pgt-ignore-end lint",
                "pgt-ignore-end",
                "pgls-ignore-end",
            ),
            (
                "-- pgls-ignore lint/safety/banDropColumn",
                "lint/safety/banDropColumn",
                "banDropColumn",
            ),
            (
                "-- pgls-ignore lint/destructive/banDropColumn",
                "lint/destructive/banDropColumn",
                "banDropColumn",
            ),
            (
                "-- pgls-ignore lint/safety/concurrentRefreshMatviewLock",
                "lint/safety/concurrentRefreshMatviewLock",
                "requireConcurrentRefreshMatview",
            ),
            (
                "-- pgls-ignore preferBigintOverInt",
                "preferBigintOverInt",
                "preferBigInt",
            ),
            (
                "-- pgls-ignore lint/preferBigintOverSmallint",
                "lint/preferBigintOverSmallint",
                "preferBigInt",
            ),
            // All rules used to be in `lint/safety`.
            ("-- pgls-ignore lint/safety", "lint/safety", "lint"),
            (
                "-- pgls-ignore lint/destructive",
                "lint/destructive",
                "destructive",
            ),
            (
                "-- pgls-ignore lint/typecheck",
                "lint/typecheck",
                "typecheck",
            ),
        ];
        for (line, removed, replacement) in cases {
            let error = Suppression::from_line(line, &TextSize::new(0)).unwrap_err();
            assert_eq!(error.severity, Severity::Error, "{line}");
            assert_eq!(
                error.message.to_string(),
                format!(
                    "`{removed}` was removed in 1.0, so this comment suppresses nothing. Use \
                     `{replacement}` instead. `postgres-language-server migrate` can rewrite it."
                ),
                "{line}"
            );
        }
        // A former rule ID of a rule that doesn't exist names nothing to write instead.
        let error =
            Suppression::from_line("-- pgls-ignore lint/safety/notARule", &TextSize::new(0))
                .unwrap_err();
        assert_eq!(error.severity, Severity::Warning);
        for line in [
            "-- pgls-ignore banDropColumn",
            "-- pgls-ignore lint/banDropColumn",
            "-- pgls-ignore safety",
            "-- pgls-ignore lint",
            "-- pgls-ignore typecheck",
        ] {
            assert!(
                Suppression::from_line(line, &TextSize::new(0)).is_ok(),
                "{line}"
            );
        }
    }

    #[test]
    fn safety_group_suppresses_only_its_rules() {
        let group = Suppression::from_line("-- pgls-ignore safety", &TextSize::new(0)).unwrap();
        let destructive = RuleSpecifier::try_from("lint/banDropColumn").unwrap();
        assert!(!group.matches(&destructive));
    }

    #[test]
    fn typecheck_specifier_matches_category_and_lint_group() {
        let category = RuleSpecifier::try_from("typecheck").unwrap();
        let explain_diagnostic = RuleSpecifier::Category("typecheck".into());
        let lint_diagnostic =
            RuleSpecifier::Rule("lint".into(), "typecheck".into(), "futureRule".into());
        let category_suppression =
            Suppression::from_line("-- pgls-ignore typecheck", &TextSize::new(0)).unwrap();
        assert!(category_suppression.matches(&explain_diagnostic));
        assert!(category_suppression.matches(&lint_diagnostic));
        assert_eq!(category, RuleSpecifier::Category("typecheck".into()));
    }

    #[test]
    fn test_rule_specifier_is_disabled() {
        use pgls_analyse::RuleFilter;

        // Group filter disables all rules in that group
        let spec = RuleSpecifier::Rule(
            "lint".to_string(),
            "safety".to_string(),
            "banDropColumn".to_string(),
        );
        let disabled = vec![RuleFilter::Group("safety")];
        assert!(spec.is_disabled(&disabled));

        let spec2 = RuleSpecifier::Rule(
            "lint".to_string(),
            "safety".to_string(),
            "banDropColumn".to_string(),
        );
        let disabled2 = vec![RuleFilter::Rule("safety", "banDropColumn")];
        assert!(spec2.is_disabled(&disabled2));

        let disabled3 = vec![RuleFilter::Rule("safety", "otherRule")];
        assert!(!spec2.is_disabled(&disabled3));

        let disabled4 = vec![RuleFilter::Group("perf")];
        assert!(!spec.is_disabled(&disabled4));

        // one match is enough
        let disabled5 = vec![
            RuleFilter::Group("perf"),
            RuleFilter::Rule("safety", "banDropColumn"),
        ];
        assert!(spec.is_disabled(&disabled5));
    }

    #[test]
    fn test_pgls_prefix_line_suppressions() {
        let line = "-- pgls-ignore banDropColumn: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::Line);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Rule(
                "lint".to_string(),
                "".to_string(),
                "banDropColumn".to_string()
            )
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_pgls_prefix_file_kind() {
        let line = "-- pgls-ignore-all safety: explanation";
        let offset = &TextSize::new(0);
        let suppression = Suppression::from_line(line, offset).unwrap();

        assert_eq!(suppression.kind, SuppressionKind::File);
        assert_eq!(
            suppression.rule_specifier,
            RuleSpecifier::Group("lint".to_string(), "safety".to_string())
        );
        assert_eq!(suppression.explanation.as_deref(), Some("explanation"));
    }

    #[test]
    fn test_pgls_prefix_start_and_end_kind() {
        let start_line = "-- pgls-ignore-start typecheck";
        let end_line = "-- pgls-ignore-end typecheck";
        let offset = &TextSize::new(0);

        let start_suppression = Suppression::from_line(start_line, offset).unwrap();
        assert_eq!(start_suppression.kind, SuppressionKind::Start);
        assert_eq!(
            start_suppression.rule_specifier,
            RuleSpecifier::Category("typecheck".to_string())
        );

        let end_suppression = Suppression::from_line(end_line, offset).unwrap();
        assert_eq!(end_suppression.kind, SuppressionKind::End);
        assert_eq!(
            end_suppression.rule_specifier,
            RuleSpecifier::Category("typecheck".to_string())
        );
    }
}
