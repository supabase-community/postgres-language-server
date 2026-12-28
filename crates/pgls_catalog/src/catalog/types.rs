//! The types the file changed, by name and by identity.

use std::ops::Deref;
use std::sync::Arc;

use crate::lookup::TypeInfo;
use crate::typing::TypeId;

use super::journal::{Journal, JournaledMap};
use super::{Entry, Key};

/// The types the file changed, with an index of the ones it defined by [`TypeId::File`]. Reads of
/// the types by name go through [`Deref`]; every write goes through a method that keeps the index.
///
/// The index is a map, not a vector: identities are never reused, so the catalogs that the editor
/// walk resumes from hold few of the ones allocated since the file was opened.
#[derive(Debug, Clone, Default)]
pub(super) struct FileTypes {
    types: JournaledMap<Key, Entry<TypeInfo>>,
    /// The key in `types` of each identity. Keys are shared between clones of the catalog, so
    /// that a clone copies pointers.
    keys: JournaledMap<u64, Arc<Key>>,
}

impl Deref for FileTypes {
    type Target = JournaledMap<Key, Entry<TypeInfo>>;

    fn deref(&self) -> &Self::Target {
        &self.types
    }
}

/// The identity of a type the file defined.
fn file_id(entry: &Entry<TypeInfo>) -> Option<u64> {
    match entry {
        Entry::Defined(info) => match info.id {
            Some(TypeId::File(id)) => Some(id),
            _ => None,
        },
        Entry::Dropped | Entry::Unknown => None,
    }
}

impl FileTypes {
    /// The type with the identity [`TypeId::File`]`(id)`. O(1).
    pub(super) fn by_id(&self, id: u64) -> Option<&Arc<TypeInfo>> {
        let entry = self.types.get(self.keys.get(&id)?.as_ref());
        debug_assert_eq!(entry.and_then(file_id), Some(id), "stale key of a type");
        match entry? {
            Entry::Defined(info) => Some(info),
            Entry::Dropped | Entry::Unknown => None,
        }
    }

    pub(super) fn insert(&mut self, key: Key, entry: Entry<TypeInfo>) {
        let id = file_id(&entry);
        let previous = self.types.get(&key).and_then(file_id);
        if previous != id {
            if let Some(previous) = previous {
                self.keys.remove(&previous);
            }
            if let Some(id) = id {
                self.keys.insert(id, Arc::new(key.clone()));
            }
        }
        self.types.insert(key, entry);
    }

    /// Sets the array type of the type `key`, if the file defined it.
    pub(super) fn set_array(&mut self, key: &Key, array: TypeId) {
        if let Some(entry) = self.types.get_mut(key) {
            entry.change(|info| info.array = Some(array));
        }
    }

    /// Forgets the types of a schema. O(types).
    pub(super) fn remove_schema(&mut self, name: &str) {
        let Self { types, keys } = self;
        types.retain(|(schema, _), entry| {
            let keep = schema != name;
            if !keep && let Some(id) = file_id(entry) {
                keys.remove(&id);
            }
            keep
        });
    }

    /// Moves the types of schema `from` to schema `to`, for a schema rename. O(types).
    pub(super) fn move_schema(&mut self, from: &str, to: &str) {
        let moved: Vec<Key> = self
            .types
            .keys()
            .filter(|(schema, _)| schema == from)
            .cloned()
            .collect();
        for key in moved {
            let Some(mut entry) = self.types.remove(&key) else {
                continue;
            };
            if let Some(id) = file_id(&entry) {
                self.keys.remove(&id);
            }
            entry.change(|info| to.clone_into(&mut info.schema));
            self.insert((to.to_owned(), key.1), entry);
        }
    }

    /// The undo logs of the types and of the index, which a rollback undoes together.
    pub(super) fn journals(&mut self) -> [&mut dyn Journal; 2] {
        [&mut self.types, &mut self.keys]
    }
}
