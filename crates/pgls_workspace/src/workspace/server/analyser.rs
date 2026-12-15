use std::{path::Path, sync::Arc};

use parking_lot::Mutex;
use pgls_analyse::{GroupCategory, RegistryVisitor, RuleCategory, RuleFilter, RuleGroup, RuleMeta};
use pgls_analyser::LinterOptions;
use pgls_configuration::RuleSelector;
use rustc_hash::FxHashSet;

use crate::{configuration::to_analyser_rules, settings::Settings};

/// The rules of splinter and pglinter that a request selects. The lint and typecheck rules are
/// in a [`LinterRuleSet`].
#[cfg(feature = "db")]
pub(crate) struct AnalyserVisitorBuilder<'a> {
    splinter: Option<RuleSelection<'a>>,
    pglinter: Option<RuleSelection<'a>>,
    settings: &'a Settings,
}

#[cfg(feature = "db")]
impl<'a> AnalyserVisitorBuilder<'a> {
    pub(crate) fn new(settings: &'a Settings) -> Self {
        Self {
            settings,
            splinter: None,
            pglinter: None,
        }
    }

    #[must_use]
    pub(crate) fn with_splinter_rules(
        mut self,
        only: &'a [RuleSelector],
        skip: &'a [RuleSelector],
    ) -> Self {
        self.splinter = Some(RuleSelection::new(only, skip));
        self
    }

    #[must_use]
    pub(crate) fn with_pglinter_rules(
        mut self,
        only: &'a [RuleSelector],
        skip: &'a [RuleSelector],
    ) -> Self {
        self.pglinter = Some(RuleSelection::new(only, skip));
        self
    }

    #[must_use]
    pub(crate) fn finish(self) -> (Vec<RuleFilter<'static>>, Vec<RuleFilter<'static>>) {
        let mut disabled_rules = vec![];
        let mut enabled_rules = vec![];
        if let Some(mut splinter) = self.splinter {
            pgls_splinter::registry::visit_registry(&mut splinter);
            let (splinter_enabled_rules, splinter_disabled_rules) = splinter.finish(
                self.settings
                    .as_splinter_rules()
                    .map(|rules| (rules.as_enabled_rules(), rules.as_disabled_rules())),
            );
            enabled_rules.extend(splinter_enabled_rules);
            disabled_rules.extend(splinter_disabled_rules);
        }
        if let Some(mut pglinter) = self.pglinter {
            pgls_pglinter::registry::visit_registry(&mut pglinter);
            let (pglinter_enabled_rules, pglinter_disabled_rules) = pglinter.finish(
                self.settings
                    .as_pglinter_rules()
                    .map(|rules| (rules.as_enabled_rules(), rules.as_disabled_rules())),
            );
            enabled_rules.extend(pglinter_enabled_rules);
            disabled_rules.extend(pglinter_disabled_rules);
        }

        (enabled_rules, disabled_rules)
    }
}

/// The lint and typecheck rules that `only` and `skip` select with the configuration of a
/// [`Settings`], and their options: what the analysis of every file with these settings starts
/// from. Built once per settings and selection, see [`Settings::linter_rule_set`], because
/// visiting the registry and collecting the configured rules took about 15% of `check` on 20,000
/// files, and a third on small ones.
#[derive(Debug)]
pub(crate) struct LinterRuleSet {
    /// Before the switches of the file, see [`Self::enabled_rules`].
    enabled_rules: Vec<RuleFilter<'static>>,
    pub(crate) disabled_rules: Vec<RuleFilter<'static>>,
    pub(crate) options: LinterOptions,
}

impl LinterRuleSet {
    pub(crate) fn new(settings: &Settings, only: &[RuleSelector], skip: &[RuleSelector]) -> Self {
        let (enabled_rules, disabled_rules) = select_linter_rules(settings, only, skip);
        Self {
            enabled_rules,
            disabled_rules,
            options: LinterOptions {
                rules: to_analyser_rules(settings),
            },
        }
    }

    /// The enabled rules for the file at `path`, which `linter.enabled`, `linter.include`,
    /// `linter.ignore` and `typecheck.enabled` switch.
    pub(crate) fn enabled_rules(
        &self,
        settings: &Settings,
        path: &Path,
    ) -> Vec<RuleFilter<'static>> {
        let mut enabled_rules = self.enabled_rules.clone();
        retain_switched_on(
            settings,
            settings.linter.is_linted(path),
            &mut enabled_rules,
        );
        enabled_rules
    }
}

/// The number of selections whose [`LinterRuleSet`] a [`Settings`] keeps. A run of `check` uses
/// one, and the language server one per rule that a code action runs alone, so this keeps them
/// all; more are dropped and rebuilt, which only costs time.
const LINTER_RULE_SETS_MAX: usize = 64;

/// The [`LinterRuleSet`] of each selection of a [`Settings`], see [`Settings::linter_rule_set`].
/// A copy of the settings starts empty, and [`Self::clear`] empties it when they change.
#[derive(Default)]
pub(crate) struct LinterRuleSets(Mutex<Vec<LinterRuleSetEntry>>);

struct LinterRuleSetEntry {
    only: Box<[RuleSelector]>,
    skip: Box<[RuleSelector]>,
    rule_set: Arc<LinterRuleSet>,
}

impl LinterRuleSets {
    /// The rule set that `only` and `skip` select with `settings`, the settings this is in.
    pub(crate) fn get(
        &self,
        settings: &Settings,
        only: &[RuleSelector],
        skip: &[RuleSelector],
    ) -> Arc<LinterRuleSet> {
        let find = |entries: &[LinterRuleSetEntry]| {
            entries
                .iter()
                .find(|entry| *entry.only == *only && *entry.skip == *skip)
                .map(|entry| Arc::clone(&entry.rule_set))
        };
        if let Some(rule_set) = find(&self.0.lock()) {
            return rule_set;
        }
        // Built without the lock, so that the threads of `check` don't wait for each other. Two
        // that miss at once both build it and keep the first.
        let rule_set = Arc::new(LinterRuleSet::new(settings, only, skip));
        let mut entries = self.0.lock();
        if let Some(rule_set) = find(&entries) {
            return rule_set;
        }
        if entries.len() >= LINTER_RULE_SETS_MAX {
            tracing::debug!(
                "Dropping the {LINTER_RULE_SETS_MAX} cached linter rule sets of the settings"
            );
            entries.clear();
        }
        entries.push(LinterRuleSetEntry {
            only: only.into(),
            skip: skip.into(),
            rule_set: Arc::clone(&rule_set),
        });
        rule_set
    }

    /// Drops the rule sets, for when the settings change.
    pub(crate) fn clear(&mut self) {
        self.0.get_mut().clear();
    }
}

impl Clone for LinterRuleSets {
    /// A copy of the settings may be changed, so it builds its own rule sets.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for LinterRuleSets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LinterRuleSets")
            .field(&self.0.lock().len())
            .finish()
    }
}

/// The lint and typecheck rules that `only` and `skip` select with the configuration of `settings`.
fn select_linter_rules(
    settings: &Settings,
    only: &[RuleSelector],
    skip: &[RuleSelector],
) -> (Vec<RuleFilter<'static>>, Vec<RuleFilter<'static>>) {
    let mut lint = RuleSelection::new(only, skip);
    pgls_analyser::visit_registry(&mut lint);
    let (enabled_rules, disabled_rules) = lint.finish(
        settings
            .as_linter_rules()
            .map(|rules| (rules.as_enabled_rules(), rules.as_disabled_rules())),
    );
    (
        enabled_rules.into_iter().collect(),
        disabled_rules.into_iter().collect(),
    )
}

/// Keeps the rules that are switched on: `linted`, whether the lint rules run on the file, switches
/// the lint rules, and `typecheck.enabled` the typecheck rules.
fn retain_switched_on(
    settings: &Settings,
    linted: bool,
    enabled_rules: &mut Vec<RuleFilter<'static>>,
) {
    let typecheck_enabled = settings.typecheck.enabled;
    enabled_rules.retain(|filter| {
        let group = match filter {
            RuleFilter::Group(group) | RuleFilter::Rule(group, _) => *group,
        };
        if group == pgls_analyser::TYPECHECK_GROUP {
            typecheck_enabled
        } else {
            linted
        }
    });
}

/// The rules of a registry that `only` and `skip` select, visiting the registry of the linter,
/// of splinter or of pglinter.
#[derive(Debug)]
struct RuleSelection<'a> {
    enabled_rules: FxHashSet<RuleFilter<'static>>,
    disabled_rules: FxHashSet<RuleFilter<'static>>,
    only: &'a [RuleSelector],
    skip: &'a [RuleSelector],
}

impl<'a> RuleSelection<'a> {
    fn new(only: &'a [RuleSelector], skip: &'a [RuleSelector]) -> Self {
        Self {
            enabled_rules: Default::default(),
            disabled_rules: Default::default(),
            only,
            skip,
        }
    }

    /// The enabled and the disabled rules. Without `only`, they include the rules that the
    /// configuration enables and disables, `configured`.
    fn finish(
        mut self,
        configured: Option<(
            FxHashSet<RuleFilter<'static>>,
            FxHashSet<RuleFilter<'static>>,
        )>,
    ) -> (
        FxHashSet<RuleFilter<'static>>,
        FxHashSet<RuleFilter<'static>>,
    ) {
        if self.only.is_empty() {
            let (enabled_rules, disabled_rules) = configured.unwrap_or_default();
            self.enabled_rules.extend(enabled_rules);
            self.disabled_rules.extend(disabled_rules);
        }

        (self.enabled_rules, self.disabled_rules)
    }
}

impl RegistryVisitor for RuleSelection<'_> {
    fn record_category<C: GroupCategory>(&mut self) {
        // The splinter and pglinter rules are of the lint kind too.
        if C::CATEGORY == RuleCategory::Lint {
            C::record_groups(self)
        }
    }

    fn record_group<G: RuleGroup>(&mut self) {
        if self
            .only
            .iter()
            .flat_map(|selector| selector.filters())
            .any(|filter| filter.match_group::<G>())
        {
            G::record_rules(self)
        }

        if self
            .skip
            .iter()
            .flat_map(|selector| selector.filters())
            .any(|filter| filter.match_group::<G>())
        {
            G::record_rules(self)
        }
    }

    fn record_rule<R>(&mut self)
    where
        R: RuleMeta + 'static,
    {
        // Do not report unused suppression comment diagnostics if a single rule is run.
        for filter in self.only.iter().flat_map(|selector| selector.filters()) {
            if filter.match_rule::<R>() {
                self.enabled_rules.insert(filter);
            }
        }
        for filter in self.skip.iter().flat_map(|selector| selector.filters()) {
            if filter.match_rule::<R>() {
                self.disabled_rules.insert(filter);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pgls_analyse::RuleFilter;
    use pgls_configuration::{RuleConfiguration, Rules};

    use crate::settings::{LinterSettings, Settings};

    use super::LinterRuleSet;

    #[test]
    fn recognizes_disabled_linter_rules() {
        let settings = Settings {
            linter: LinterSettings {
                rules: Some(Rules {
                    ban_drop_column: Some(RuleConfiguration::Plain(
                        pgls_configuration::RulePlainConfiguration::Off,
                    )),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        let rule_set = LinterRuleSet::new(&settings, &[], &[]);

        assert_eq!(
            rule_set.disabled_rules,
            vec![RuleFilter::Rule("destructive", "banDropColumn")]
        )
    }

    #[test]
    fn rule_sets_are_dropped_when_the_settings_change() {
        use std::sync::Arc;

        use crate::settings::WorkspaceSettings;

        let mut workspace = WorkspaceSettings::default();
        let key = workspace.insert_project("/project");
        let settings = workspace
            .get_settings(key)
            .expect("the project was inserted");
        let first = settings.linter_rule_set(&[], &[]);
        assert!(Arc::ptr_eq(&first, &settings.linter_rule_set(&[], &[])));
        assert!(
            !first
                .disabled_rules
                .contains(&RuleFilter::Rule("destructive", "banDropColumn"))
        );
        // A copy may be changed, so it doesn't share them.
        assert!(!Arc::ptr_eq(
            &first,
            &settings.clone().linter_rule_set(&[], &[])
        ));

        workspace
            .get_settings_mut(key)
            .expect("the project was inserted")
            .linter
            .rules = Some(Rules {
            ban_drop_column: Some(RuleConfiguration::Plain(
                pgls_configuration::RulePlainConfiguration::Off,
            )),
            ..Default::default()
        });
        let settings = workspace
            .get_settings(key)
            .expect("the project was inserted");
        assert_eq!(
            settings.linter_rule_set(&[], &[]).disabled_rules,
            vec![RuleFilter::Rule("destructive", "banDropColumn")]
        );
    }

    #[test]
    fn switches_lint_and_typecheck_rules_per_file() {
        let path = std::path::Path::new("test.sql");
        let typecheck = |filter: &RuleFilter<'_>| matches!(filter, RuleFilter::Group(group) | RuleFilter::Rule(group, _) if *group == pgls_analyser::TYPECHECK_GROUP);

        let settings = Settings::default();
        let enabled_rules = LinterRuleSet::new(&settings, &[], &[]).enabled_rules(&settings, path);
        assert!(enabled_rules.iter().any(typecheck));
        assert!(enabled_rules.iter().any(|filter| !typecheck(filter)));

        let mut settings = Settings::default();
        settings.linter.enabled = false;
        let enabled_rules = LinterRuleSet::new(&settings, &[], &[]).enabled_rules(&settings, path);
        assert!(!enabled_rules.is_empty());
        assert!(enabled_rules.iter().all(typecheck));

        let mut settings = Settings::default();
        settings.typecheck.enabled = false;
        let enabled_rules = LinterRuleSet::new(&settings, &[], &[]).enabled_rules(&settings, path);
        assert!(!enabled_rules.is_empty());
        assert!(!enabled_rules.iter().any(typecheck));
    }

    #[cfg(feature = "db")]
    #[test]
    fn recognizes_disabled_splinter_rules() {
        use pgls_configuration::splinter::{Performance, Rules as SplinterRules};

        use crate::settings::SplinterSettings;

        let settings = Settings {
            splinter: SplinterSettings {
                enabled: true,
                ignore: Default::default(),
                rules: Some(SplinterRules {
                    performance: Some(Performance {
                        auth_rls_initplan: Some(RuleConfiguration::Plain(
                            pgls_configuration::RulePlainConfiguration::Off,
                        )),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            },
            ..Default::default()
        };

        let (_, disabled_rules) = super::AnalyserVisitorBuilder::new(&settings)
            .with_splinter_rules(&[], &[])
            .finish();

        assert_eq!(
            disabled_rules,
            vec![RuleFilter::Rule("performance", "authRlsInitplan")]
        )
    }
}
