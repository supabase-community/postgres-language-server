use pgls_analyse::{LinterRules, RuleKey};

use crate::linter_rule::LinterRule;

/// A set of information useful to the linter infrastructure
#[derive(Debug, Default)]
pub struct LinterOptions {
    /// A data structured derived from the [`postgres-language-server.jsonc`] file
    pub rules: LinterRules,
}

impl LinterOptions {
    pub fn rule_options<R>(&self) -> Option<R::Options>
    where
        R: LinterRule<Options: Clone> + 'static,
    {
        self.rules
            .get_rule_options::<R::Options>(&RuleKey::rule::<R>())
            .cloned()
    }
}
