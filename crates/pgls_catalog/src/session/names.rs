//! Sets of qualified names that the session looks up once per statement.
//!
//! A migration can create or alter tens of thousands of tables, and the safety rules look up
//! the tables of every statement, so the session keeps them in hash sets: a lookup is O(1)
//! instead of O(objects so far), and takes borrowed names, without allocating a key.
//!
//! The sets keep insertion order, which [`super::Session::access_exclusive_tables`] returns.
//! Their size is bounded by the statements of the file, which bound every collection of the
//! session.

use indexmap::{Equivalent, IndexSet};
use rustc_hash::FxBuildHasher;

/// Names (schema, name), in the order they were first inserted.
#[derive(Debug, Default, Clone)]
pub(super) struct QualifiedNames(IndexSet<(String, String), FxBuildHasher>);

/// A borrowed `(String, String)`. It hashes like the owned tuple: both hash their fields in
/// order, and `str` hashes like `String`.
#[derive(Hash)]
struct NameRef<'a>(&'a str, &'a str);

impl Equivalent<(String, String)> for NameRef<'_> {
    fn equivalent(&self, key: &(String, String)) -> bool {
        self.0 == key.0 && self.1 == key.1
    }
}

impl QualifiedNames {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn insert(&mut self, schema: String, name: String) {
        self.0.insert((schema, name));
    }

    pub(super) fn contains(&self, schema: &str, name: &str) -> bool {
        self.0.contains(&NameRef(schema, name))
    }

    /// Gives the name `from`, if the set has it, the name `to`. O(1), and changes the order.
    pub(super) fn rename(&mut self, from: &(String, String), to: (String, String)) {
        if self.0.swap_remove(from) {
            self.0.insert(to);
        }
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &str)> {
        self.0.iter().map(|(s, n)| (s.as_str(), n.as_str()))
    }
}

/// Constraints (schema, table, constraint name).
#[derive(Debug, Default, Clone)]
pub(super) struct ConstraintNames(IndexSet<(String, String, String), FxBuildHasher>);

/// A borrowed `(String, String, String)`, see [`NameRef`].
#[derive(Hash)]
struct ConstraintRef<'a>(&'a str, &'a str, &'a str);

impl Equivalent<(String, String, String)> for ConstraintRef<'_> {
    fn equivalent(&self, key: &(String, String, String)) -> bool {
        self.0 == key.0 && self.1 == key.1 && self.2 == key.2
    }
}

impl ConstraintNames {
    pub(super) fn insert(&mut self, schema: String, table: String, name: String) {
        self.0.insert((schema, table, name));
    }

    pub(super) fn contains(&self, schema: &str, table: &str, name: &str) -> bool {
        self.0.contains(&ConstraintRef(schema, table, name))
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_lookups_find_owned_names() {
        let mut names = QualifiedNames::default();
        names.insert("public".into(), "b".into());
        names.insert("app".into(), "a".into());
        names.insert("public".into(), "b".into());
        assert!(names.contains("public", "b"));
        assert!(names.contains("app", "a"));
        assert!(!names.contains("public", "a"));
        // The fields are compared separately, not concatenated.
        assert!(!names.contains("publi", "cb"));
        assert_eq!(
            names.iter().collect::<Vec<_>>(),
            [("public", "b"), ("app", "a")]
        );

        let mut constraints = ConstraintNames::default();
        constraints.insert("public".into(), "t".into(), "c".into());
        assert!(constraints.contains("public", "t", "c"));
        assert!(!constraints.contains("public", "t", "d"));
        assert!(!constraints.contains("public", "", "tc"));
    }
}
