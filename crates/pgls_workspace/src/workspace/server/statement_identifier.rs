use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::Arc;

use rustc_hash::FxBuildHasher;
use serde::{Deserialize, Serialize};

/// The text of a top-level statement with its hash, which is computed once and shared by the
/// ids of the statements embedded in it. Serializes as the text.
///
/// The caches key every statement of a function body by its id. Hashing the parent's text for
/// each would cost O(n × body) per lookup pass over a body of n statements, and leaving the
/// parent out of the hash would make the same statement in n functions collide.
///
/// The derived equality compares the hashes first, so that different texts of the same length
/// are told apart without reading them. Equal hashes still compare the text, by pointer and then
/// by content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Arc<str>", into = "Arc<str>")]
pub struct HashedText {
    // Compared first: keep it above `text`.
    hash: u64,
    text: Arc<str>,
}

impl From<Arc<str>> for HashedText {
    fn from(text: Arc<str>) -> Self {
        Self {
            hash: FxBuildHasher.hash_one(&text),
            text,
        }
    }
}

impl From<HashedText> for Arc<str> {
    fn from(hashed: HashedText) -> Self {
        hashed.text
    }
}

impl Hash for HashedText {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
/// `StatementId` can represent IDs for nested statements.
///
/// For example, an SQL function really consist of two statements; the function creation
/// and the body:
///
/// ```sql
/// create or replace function get_product_name(product_id INT) -- the root statement
/// returns varchar as $$
///   select * from … -- the child statement
/// $$ LANGUAGE plpgsql;
/// ```
///
/// For now, we only support SQL functions – no complex, nested statements.
pub enum StatementId {
    Root {
        #[cfg_attr(feature = "schema", schemars(with = "Arc<str>"))]
        content: HashedText,
    },
    Child {
        content: Arc<str>, // child's actual content
        #[cfg_attr(feature = "schema", schemars(with = "Arc<str>"))]
        parent_content: HashedText, // parent's content for lookups
    },
}

// this is only here for strum to work on the code actions enum
impl Default for StatementId {
    fn default() -> Self {
        StatementId::new("")
    }
}

impl StatementId {
    pub fn new(statement: &str) -> Self {
        StatementId::Root {
            content: Arc::<str>::from(statement).into(),
        }
    }

    /// Use this if you need to create a matching `StatementId::Child` for `Root`.
    /// You cannot create a `Child` of a `Child`.
    /// Note: This method requires the child content to be provided.
    pub fn create_child(&self, child_content: &str) -> StatementId {
        match self {
            StatementId::Root { content } => StatementId::Child {
                content: child_content.into(),
                parent_content: content.clone(),
            },
            StatementId::Child { .. } => panic!("Cannot create child from a child statement id"),
        }
    }

    pub fn content(&self) -> &str {
        match self {
            StatementId::Root { content } => &content.text,
            StatementId::Child { content, .. } => content,
        }
    }

    /// Returns the parent content if this is a child statement
    pub fn parent_content(&self) -> Option<&str> {
        match self {
            StatementId::Root { .. } => None,
            StatementId::Child { parent_content, .. } => Some(&parent_content.text),
        }
    }

    pub fn is_root(&self) -> bool {
        matches!(self, StatementId::Root { .. })
    }

    pub fn is_child(&self) -> bool {
        matches!(self, StatementId::Child { .. })
    }

    pub fn is_child_of(&self, maybe_parent: &StatementId) -> bool {
        match self {
            StatementId::Root { .. } => false,
            StatementId::Child { parent_content, .. } => match maybe_parent {
                StatementId::Root { content } => parent_content == content,
                StatementId::Child { .. } => false,
            },
        }
    }

    pub fn parent(&self) -> Option<StatementId> {
        match self {
            StatementId::Root { .. } => None,
            StatementId::Child { parent_content, .. } => Some(StatementId::Root {
                content: parent_content.clone(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::hash::BuildHasher;

    use pgls_test_utils::scaling::{CpuTime, LinearTime};
    use rustc_hash::{FxBuildHasher, FxHashMap};

    use super::{HashedText, StatementId};

    #[test]
    fn children_of_different_parents_are_different_keys() {
        // Same child, parents of the same length.
        let a = StatementId::new("create function a() as $$ select 1 $$");
        let b = StatementId::new("create function b() as $$ select 1 $$");
        let child_a = a.create_child("select 1");
        let child_b = b.create_child("select 1");
        assert_ne!(
            FxBuildHasher.hash_one(&child_a),
            FxBuildHasher.hash_one(&child_b)
        );
        assert_ne!(child_a, child_b);

        let mut map = FxHashMap::default();
        map.insert(child_a.clone(), 1);
        map.insert(child_b.clone(), 2);
        map.insert(a.clone(), 3);
        assert_eq!(map.len(), 3);
        assert_eq!(map.get(&child_a), Some(&1));
        assert_eq!(map.get(&child_b), Some(&2));
        assert_eq!(map.get(&a.create_child("select 1")), Some(&1));
        assert_eq!(map.get(&StatementId::new("select 1")), None);
    }

    #[test]
    fn equal_hashes_of_different_parents_are_different_keys() {
        let text = |text: &str| HashedText {
            hash: 1,
            text: text.into(),
        };
        let child = |parent: &str| StatementId::Child {
            content: "select 1".into(),
            parent_content: text(parent),
        };
        assert_ne!(child("a"), child("b"));
        assert_eq!(child("a"), child("a"));
        assert!(!child("a").is_child_of(&StatementId::Root { content: text("b") }));
    }

    #[test]
    fn ids_serialize_as_their_texts() {
        let root = StatementId::new("create function a() as $$ select 1 $$");
        let child = root.create_child("select 1");
        let json = serde_json::json!({ "Child": {
            "content": "select 1",
            "parent_content": "create function a() as $$ select 1 $$",
        }});
        assert_eq!(serde_json::to_value(&child).unwrap(), json);
        let read: StatementId = serde_json::from_value(json).unwrap();
        assert_eq!(read, child);
        assert_eq!(
            FxBuildHasher.hash_one(&read),
            FxBuildHasher.hash_one(&child)
        );
        assert_eq!(read.parent(), Some(root));
    }

    #[test]
    fn the_same_statement_in_many_functions_takes_linear_time() {
        LinearTime::new(
            "caching a statement that functions of the same length share",
            |functions| -> Vec<StatementId> {
                (0..functions)
                    .map(|i| {
                        StatementId::new(&format!(
                            "create function f{i:09}() returns trigger as $$ begin return new; end $$"
                        ))
                        .create_child("select new")
                    })
                    .collect()
            },
            |ids| {
                let start = CpuTime::now();
                let cache: FxHashMap<&StatementId, ()> = ids.iter().map(|id| (id, ())).collect();
                assert!(ids.iter().all(|id| cache.contains_key(id)));
                let elapsed = start.elapsed();
                assert_eq!(cache.len(), ids.len());
                elapsed
            },
        )
        .assert();
    }
}
