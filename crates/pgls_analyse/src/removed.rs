//! The rule IDs that 1.0 removed.

/// Released rules that were merged into another rule, with the rule that replaces them. 1.0
/// removed their names, see [`replacement_of_removed_id`].
pub const REMOVED_RULES: &[(&str, &str)] = &[
    ("preferBigintOverInt", "preferBigInt"),
    ("preferBigintOverSmallint", "preferBigInt"),
    (
        "concurrentRefreshMatviewLock",
        "requireConcurrentRefreshMatview",
    ),
];

/// The ID to write instead of `id`, if `id` names linter rules in a form that 1.0 removed:
/// - `lint/<group>/<rule>` and `<group>/<rule>`, from before rule IDs were flat: `<rule>`;
/// - `lint/<group>`: `<group>`;
/// - `lint/safety`, which stood for every rule since all rules used to be in `safety`: `lint`;
/// - the name of a rule of [`REMOVED_RULES`], with or without `lint/`: the rule that replaces it.
///
/// Suppression comments and rule selectors that use one are errors that name the replacement,
/// so that they don't silently select other rules than they used to.
///
/// `groups` are the groups of the linter rules, and `is_rule` tells whether one has a name.
pub fn replacement_of_removed_id(
    id: &str,
    groups: &[&str],
    is_rule: impl Fn(&str) -> bool,
) -> Option<String> {
    let merged = |name: &str| {
        REMOVED_RULES
            .iter()
            .find(|(removed, _)| *removed == name)
            .map(|(_, replacement)| *replacement)
    };
    let is_group = |name: &str| name == "nursery" || groups.contains(&name);
    match id.split('/').collect::<Vec<_>>().as_slice() {
        ["lint", "safety"] => Some("lint".into()),
        ["lint", name] if is_group(name) => Some((*name).into()),
        ["lint", name] | [name] => merged(name).map(Into::into),
        ["lint", _group, name] | [_group, name] => merged(name)
            .or_else(|| is_rule(name).then_some(*name))
            .map(Into::into),
        _ => None,
    }
}
