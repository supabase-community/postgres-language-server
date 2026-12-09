//! Which rules of Postgres' grammar the derivations of a set of texts use, and which pairs of a
//! rule and a rule of a nonterminal on its right side, like `any_name: ColId attrs` as the table
//! of `COMMENT ON CONSTRAINT a ON any_name`. A corpus that never uses a rule or a pair can't find
//! a bug of the printer or the splitter in it; [`LrParser::rule_sentences`] and
//! [`LrParser::rule_pair_sentences`] fill the gaps.

use std::collections::{BTreeMap, HashSet};

use super::LrParser;
use super::sentences::Derivations;

/// The rules and the pairs of rules the texts given to [`RuleCoverage::add`] use, out of those
/// that derive a text.
pub struct RuleCoverage {
    derivations: Derivations,
    /// Whether a text used each rule, by Bison's rule number.
    rules: Vec<bool>,
    /// The pairs the texts used: a rule, the position of a nonterminal on its right side, and the
    /// rule that derived that nonterminal.
    pairs: HashSet<(usize, usize, usize)>,
}

impl Default for RuleCoverage {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleCoverage {
    pub fn new() -> Self {
        let derivations = Derivations::new();
        let rules = vec![false; derivations.rules.lhs.len()];
        Self {
            derivations,
            rules,
            pairs: HashSet::new(),
        }
    }

    /// Adds the rules and pairs of the derivation of `sql`, if the grammar reads all of it as
    /// statements, and returns whether it does. Cost: O(tokens) after the reductions of
    /// [`LrParser`].
    pub fn add(&mut self, sql: &str) -> bool {
        let Some(tokens) = LrParser::tokens(sql) else {
            return false;
        };
        // The rules reduced, in order, with `None` for a shift.
        let mut steps: Vec<Option<usize>> = Vec::with_capacity(2 * tokens.len());
        let mut parser = LrParser::new();
        for (token, _) in tokens {
            if !parser.push_reducing(token, |rule| steps.push(Some(rule))) {
                return false;
            }
            steps.push(None);
        }
        if !parser.can_end_reducing(|rule| steps.push(Some(rule))) {
            return false;
        }
        // The symbols on the parser's stack, with the rule that derived each nonterminal. It is
        // as deep as the parser's, which `LrParser` bounds.
        let mut symbols: Vec<Option<usize>> = Vec::new();
        for step in steps {
            let Some(rule) = step else {
                symbols.push(None);
                continue;
            };
            let len = self.derivations.rules.rhs.get(rule).map_or(0, Vec::len);
            let children = symbols.split_off(symbols.len().saturating_sub(len));
            for (at, child) in children.into_iter().enumerate() {
                if let Some(child) = child {
                    self.pairs.insert((rule, at, child));
                }
            }
            if let Some(used) = self.rules.get_mut(rule) {
                *used = true;
            }
            symbols.push(Some(rule));
        }
        true
    }

    /// How many of the rules that derive a text the texts used, and how many there are.
    pub fn rules(&self) -> (usize, usize) {
        let rules = self.derivable_rules();
        let used = rules
            .iter()
            .filter(|&&rule| self.rules.get(rule).copied().unwrap_or_default())
            .count();
        (used, rules.len())
    }

    /// How many of the pairs of [`LrParser::rule_pair_sentences`] the texts used, and how many
    /// there are.
    pub fn pairs(&self) -> (usize, usize) {
        let pairs = self.derivable_pairs();
        let used = pairs
            .iter()
            .filter(|pair| self.pairs.contains(pair))
            .count();
        (used, pairs.len())
    }

    /// The rules that derive a text and that no text used, by their left side, like `any_name`
    /// with `ColId attrs`.
    pub fn unused_rules(&self) -> BTreeMap<&'static str, Vec<String>> {
        let mut unused: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        for rule in self.derivable_rules() {
            if self.rules.get(rule).copied().unwrap_or_default() {
                continue;
            }
            let (lhs, rhs) = self.derivations.rules.sides(rule);
            unused.entry(lhs).or_default().push(rhs);
        }
        unused
    }

    /// The pairs that derive a text and that no text used, see [`RuleCoverage::unused_rules`].
    pub fn unused_pairs(&self) -> Vec<String> {
        self.derivable_pairs()
            .into_iter()
            .filter(|pair| !self.pairs.contains(pair))
            .map(|(rule, at, inner)| self.derivations.describe_pair(rule, at, inner))
            .collect()
    }

    /// The rules that derive a text, those of [`LrParser::rule_sentences`].
    fn derivable_rules(&self) -> Vec<usize> {
        (2..self.derivations.rules.lhs.len())
            .filter(|&rule| self.derivations.sentence(rule, None, &[], None).is_some())
            .collect()
    }

    /// The pairs that derive a text, those of [`LrParser::rule_pair_sentences`].
    fn derivable_pairs(&self) -> Vec<(usize, usize, usize)> {
        self.derivations
            .pairs()
            .filter(|&(rule, at, inner)| {
                self.derivations
                    .sentence(rule, Some((at, inner)), &[], None)
                    .is_some()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table with a schema uses `any_name: ColId attrs` in `COMMENT ON CONSTRAINT`, a pair the
    /// regression statements never used (#1582).
    #[test]
    fn a_qualified_name_is_another_pair() {
        let pair = "any_name: ColId attrs at 5 of CommentStmt: COMMENT ON CONSTRAINT name ON \
                    any_name IS comment_text";
        let mut coverage = RuleCoverage::new();
        assert!(coverage.add("comment on constraint c on t is 'x'"));
        assert!(coverage.unused_pairs().iter().any(|unused| unused == pair));
        let (rules, _) = coverage.rules();
        assert!(coverage.add("comment on constraint c on s.t is 'x'"));
        assert!(!coverage.unused_pairs().iter().any(|unused| unused == pair));
        assert!(coverage.rules().0 > rules);
        assert!(!coverage.add("comment on constraint c"));
        assert!(
            LrParser::rule_pair_sentences()
                .iter()
                .any(|sentence| sentence.rule == pair)
        );
    }
}
