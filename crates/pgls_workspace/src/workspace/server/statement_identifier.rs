use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        content: Arc<str>,
    },
    Child {
        content: Arc<str>,        // child's actual content
        parent_content: Arc<str>, // parent's content for lookups
    },
}

/// Hashes the content of the statement, and of a child only the length of its parent.
///
/// The caches key every statement of a function body by its id, so hashing the parent's
/// content would hash the whole function once per statement in its body: a body of n
/// statements cost O(n × body) per lookup pass. Equality still compares the parent, so ids
/// of the same child in different parents stay apart; they only share a hash when the
/// parents have the same length.
impl std::hash::Hash for StatementId {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            StatementId::Root { content } => {
                0u8.hash(state);
                content.hash(state);
            }
            StatementId::Child {
                content,
                parent_content,
            } => {
                1u8.hash(state);
                content.hash(state);
                parent_content.len().hash(state);
            }
        }
    }
}

// this is only here for strum to work on the code actions enum
impl Default for StatementId {
    fn default() -> Self {
        StatementId::Root { content: "".into() }
    }
}

impl StatementId {
    pub fn new(statement: &str) -> Self {
        StatementId::Root {
            content: statement.into(),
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
            StatementId::Root { content } => content,
            StatementId::Child { content, .. } => content,
        }
    }

    /// Returns the parent content if this is a child statement
    pub fn parent_content(&self) -> Option<&str> {
        match self {
            StatementId::Root { .. } => None,
            StatementId::Child { parent_content, .. } => Some(parent_content),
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

    use rustc_hash::{FxBuildHasher, FxHashMap};

    use super::StatementId;

    #[test]
    fn children_of_different_parents_are_different_keys() {
        // Same child, parents of the same length: the hashes collide, equality tells them apart.
        let a = StatementId::new("create function a() as $$ select 1 $$");
        let b = StatementId::new("create function b() as $$ select 1 $$");
        let child_a = a.create_child("select 1");
        let child_b = b.create_child("select 1");
        assert_eq!(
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
}
