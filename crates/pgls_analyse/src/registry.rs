use std::{borrow, collections::BTreeSet};

use crate::{
    filter::RuleKey,
    metadata::{GroupCategory, RuleGroup, RuleMeta},
    plpgsql_check::PlpgsqlCheckSwitch,
};

pub trait RegistryVisitor {
    /// Record the category `C` to this visitor
    fn record_category<C: GroupCategory>(&mut self) {
        C::record_groups(self);
    }

    /// Record the group `G` to this visitor
    fn record_group<G: RuleGroup>(&mut self) {
        G::record_rules(self);
    }

    /// Record the rule `R` to this visitor
    fn record_rule<R>(&mut self)
    where
        R: RuleMeta + 'static;
}

/// Key struct for a rule in the metadata map, sorted alphabetically
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MetadataKey {
    inner: (&'static str, &'static str),
}

impl MetadataKey {
    fn into_rule_key(self) -> RuleKey {
        let (group, rule) = self.inner;
        RuleKey::new(group, rule)
    }
}

impl<'a> borrow::Borrow<(&'a str, &'a str)> for MetadataKey {
    fn borrow(&self) -> &(&'a str, &'a str) {
        &self.inner
    }
}

/// Stores metadata information for all the rules in the registry, sorted
/// alphabetically
#[derive(Debug, Default)]
pub struct MetadataRegistry {
    inner: BTreeSet<MetadataKey>,
    /// The rules that port a warning of plpgsql_check, with its class, see
    /// [`RuleSource::plpgsql_check_switch`](crate::RuleSource::plpgsql_check_switch).
    plpgsql_check: Vec<(&'static str, PlpgsqlCheckSwitch)>,
}

impl MetadataRegistry {
    /// Return a unique identifier for a rule if it's known by this registry
    pub fn find_rule(&self, group: &str, rule: &str) -> Option<RuleKey> {
        let key = self.inner.get(&(group, rule))?;
        Some(key.into_rule_key())
    }

    /// Return the group containing a flat rule name.
    pub fn group_of(&self, rule: &str) -> Option<&'static str> {
        self.inner
            .iter()
            .find(|key| key.inner.1 == rule)
            .map(|key| key.inner.0)
    }

    /// Return all registered rule groups.
    pub fn groups(&self) -> Vec<&'static str> {
        self.inner
            .iter()
            .map(|key| key.inner.0)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The class of warnings of plpgsql_check that the rule `rule` ports a check of, see
    /// [`RuleSource::plpgsql_check_switch`](crate::RuleSource::plpgsql_check_switch).
    pub fn plpgsql_check_switch(&self, rule: &str) -> Option<PlpgsqlCheckSwitch> {
        self.plpgsql_check
            .iter()
            .find(|(name, _)| *name == rule)
            .map(|(_, switch)| *switch)
    }

    pub(crate) fn insert_rule(&mut self, group: &'static str, rule: &'static str) {
        self.inner.insert(MetadataKey {
            inner: (group, rule),
        });
    }
}

impl RegistryVisitor for MetadataRegistry {
    fn record_rule<R>(&mut self)
    where
        R: RuleMeta + 'static,
    {
        self.insert_rule(<R::Group as RuleGroup>::NAME, R::METADATA.name);
        if let Some(switch) = R::METADATA
            .sources
            .iter()
            .find_map(|source| source.plpgsql_check_switch())
        {
            self.plpgsql_check.push((R::METADATA.name, switch));
        }
    }
}
