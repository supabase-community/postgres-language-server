//! Finds the configuration files that changed, for clients that can't watch files, e.g. Neovim on
//! Linux: compares their modification time and size with those of the last check.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustc_hash::{FxHashMap, FxHashSet};
use tracing::warn;

/// The most files that a check looks at, and that are remembered. A project has a handful: its
/// configuration files, what they extend and its schema file, and two names in each folder above
/// a document. A check takes one `stat` per file, about 2 µs each on a local disk.
pub(crate) const FILES_MAX: usize = 256;

/// The modification time, where the file system has one, and the size of a file.
type Stamp = (Option<SystemTime>, u64);

/// The files that existed when they were looked at last. A file that isn't in it didn't.
#[derive(Default)]
pub(crate) struct FileStamps {
    stamps: FxHashMap<PathBuf, Stamp>,
}

impl FileStamps {
    /// Remembers the files of `paths` that aren't yet, after the configuration was loaded from
    /// them. One that is keeps the stamp of the last check: if the file changed since, the load
    /// may have read it before that.
    pub(crate) fn remember(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            if self.stamps.len() >= FILES_MAX {
                warn!(
                    "Not checking {} and others for changes: more than {FILES_MAX} configuration files",
                    path.display()
                );
                return;
            }
            if !self.stamps.contains_key(&path)
                && let Some(stamp) = stamp(&path)
            {
                self.stamps.insert(path, stamp);
            }
        }
    }

    /// The files that were changed, created or deleted since they were looked at last, among
    /// those remembered and `candidates`.
    pub(crate) fn changed(
        &mut self,
        candidates: impl IntoIterator<Item = PathBuf>,
    ) -> Vec<PathBuf> {
        let mut seen = FxHashSet::default();
        let mut changed = Vec::new();
        let remembered: Vec<_> = self.stamps.keys().cloned().collect();
        for path in remembered.into_iter().chain(candidates) {
            if seen.contains(&path) {
                continue;
            }
            if seen.len() >= FILES_MAX {
                warn!(
                    "Not checking {} and others for changes: more than {FILES_MAX} configuration files",
                    path.display()
                );
                break;
            }
            seen.insert(path.clone());
            let now = stamp(&path);
            if now.as_ref() == self.stamps.get(&path) {
                continue;
            }
            match now {
                Some(stamp) => self.stamps.insert(path.clone(), stamp),
                None => self.stamps.remove(&path),
            };
            changed.push(path);
        }
        changed
    }
}

/// `None` if there is no file at `path`, or it can't be looked at.
fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    metadata
        .is_file()
        .then(|| (metadata.modified().ok(), metadata.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_changed_created_and_deleted_files_once() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let (kept, edited, created) = (path("kept"), path("edited"), path("created"));
        std::fs::write(&kept, "{}").unwrap();
        std::fs::write(&edited, "{}").unwrap();
        let mut stamps = FileStamps::default();
        stamps.remember([kept.clone(), edited.clone(), created.clone()]);
        let mut changed = || stamps.changed([created.clone(), kept.clone()]);
        assert!(changed().is_empty());

        std::fs::write(&edited, "{ }").unwrap();
        assert_eq!(changed(), std::slice::from_ref(&edited));
        assert!(changed().is_empty());

        std::fs::write(&created, "{}").unwrap();
        assert_eq!(changed(), std::slice::from_ref(&created));
        assert!(changed().is_empty());

        std::fs::remove_file(&edited).unwrap();
        assert_eq!(changed(), std::slice::from_ref(&edited));
        assert!(changed().is_empty());
    }

    /// An edit that keeps the size changes the modification time, and a load after it doesn't
    /// hide it from the next check.
    #[test]
    fn a_load_does_not_hide_a_change() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config");
        std::fs::write(&path, "1").unwrap();
        let mut stamps = FileStamps::default();
        stamps.remember([path.clone()]);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        stamps.remember([path.clone()]);
        assert_eq!(stamps.changed([]), [path]);
    }

    #[test]
    fn looks_at_a_limited_number_of_files() {
        let folder = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..FILES_MAX + 10)
            .map(|index| folder.path().join(index.to_string()))
            .collect();
        for path in &paths {
            std::fs::write(path, "").unwrap();
        }
        let mut stamps = FileStamps::default();
        assert_eq!(stamps.changed(paths.clone()).len(), FILES_MAX);
        stamps.remember(paths);
        assert_eq!(stamps.stamps.len(), FILES_MAX);
    }
}
