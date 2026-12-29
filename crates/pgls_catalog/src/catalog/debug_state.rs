//! What two catalogs have to have in common to see the same objects, as text, for the self-checks
//! of builds with debug assertions: a catalog that a checkpoint kept against one computed from
//! scratch.

use std::fmt::{Debug, Write};
use std::sync::Arc;

use super::Catalog;

const FILE_TYPE_ID: &str = "File(";

/// `text`, the `Debug` output of something with [`TypeId`](crate::typing::TypeId)s, with the types
/// of the file numbered in the order in which they are first named. A catalog hands out their
/// numbers from a counter that its clones share, so two walks over the same file number them
/// differently.
pub fn renumber_file_types(text: &str) -> String {
    let mut seen: Vec<&str> = Vec::new();
    let mut parts = text.split(FILE_TYPE_ID);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push_str(FILE_TYPE_ID);
        let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (id, rest) = part.split_at(digits);
        if !id.is_empty() {
            let number = seen.iter().position(|other| *other == id);
            let number = number.unwrap_or_else(|| {
                seen.push(id);
                seen.len() - 1
            });
            let _ = write!(out, "#{number}");
        }
        out.push_str(rest);
    }
    out
}

impl Catalog {
    /// Everything that lookups in the catalog and later statements depend on: the same text for
    /// two catalogs that see the same objects of the same database.
    ///
    /// Cost: formats every object that the file changed, and the undo log of its transaction.
    pub fn debug_state(&self) -> String {
        /// The entries in the order of their keys.
        fn map<K: Debug + Ord, V: Debug>(
            out: &mut String,
            name: &str,
            entries: impl IntoIterator<Item = (K, V)>,
        ) {
            let mut entries: Vec<(K, V)> = entries.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            for (key, value) in entries {
                let _ = writeln!(out, "{name} {key:?}: {value:?}");
            }
        }
        /// A write that visits several entries logs them in the order of a hash map.
        fn undo(out: &mut String, name: &str, log: Vec<String>) {
            let mut log: Vec<String> = log.iter().map(|write| renumber_file_types(write)).collect();
            log.sort_unstable();
            for write in log {
                let _ = writeln!(out, "undo {name} {write}");
            }
        }
        // No rest pattern, so that a new field has to be added here or left out on purpose.
        let Self {
            base,
            schemas,
            dropped_schemas,
            renamed_schemas,
            relations,
            types,
            dropped_types,
            functions,
            operators,
            children,
            children_with_own_columns,
            dependents,
            indexes,
            indexes_incomplete,
            database_columns_changed,
            database_children_dropped,
            database_views_dropped,
            tainted,
            skipped_existing,
            best_effort,
            casts_incomplete,
            operators_incomplete,
            savepoints,
            // Only gives types their number.
            next_file_type_id: _,
        } = self;
        let mut out = format!(
            "base {:?}\nflags {:?}\nsavepoints {savepoints:?}\n",
            base.as_ref().map(Arc::as_ptr),
            [
                indexes_incomplete,
                database_columns_changed,
                database_children_dropped,
                database_views_dropped,
                tainted,
                skipped_existing,
                best_effort,
                casts_incomplete,
                operators_incomplete,
            ],
        );
        map(&mut out, "schema", schemas);
        map(
            &mut out,
            "dropped",
            dropped_schemas.into_iter().map(|key| (key, ())),
        );
        map(&mut out, "renamed", renamed_schemas);
        map(&mut out, "relation", relations);
        map(&mut out, "type", types.iter());
        map(
            &mut out,
            "dropped type",
            dropped_types.into_iter().map(|key| (key, ())),
        );
        map(&mut out, "function", functions);
        map(&mut out, "operator", operators);
        map(&mut out, "children", children.iter());
        map(
            &mut out,
            "own columns",
            children_with_own_columns.into_iter().map(|key| (key, ())),
        );
        map(&mut out, "dependents", dependents.iter());
        map(&mut out, "index", indexes);
        undo(&mut out, "schema", schemas.undo_log());
        undo(&mut out, "dropped", dropped_schemas.undo_log());
        undo(&mut out, "renamed", renamed_schemas.undo_log());
        undo(&mut out, "relation", relations.undo_log());
        undo(&mut out, "type", types.undo_log());
        undo(&mut out, "dropped type", dropped_types.undo_log());
        undo(&mut out, "function", functions.undo_log());
        undo(&mut out, "operator", operators.undo_log());
        undo(&mut out, "children", children.undo_log());
        undo(
            &mut out,
            "own columns",
            children_with_own_columns.undo_log(),
        );
        undo(&mut out, "dependents", dependents.undo_log());
        undo(&mut out, "index", indexes.undo_log());
        renumber_file_types(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::renumber_file_types;

    #[test]
    fn numbers_file_types_by_first_use() {
        assert_eq!(
            renumber_file_types("a File(7), Snapshot(7), b File(3), c File(7)"),
            "a File(#0), Snapshot(7), b File(#1), c File(#0)"
        );
    }
}
