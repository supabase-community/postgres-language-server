use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use pgls_fs::PgLSPath;
use pgls_templating::Template;
use tracing::debug;

use crate::{
    WorkspaceError,
    settings::{PathSettings, Settings, WorkspaceSettings},
    workspace::{
        NestedSettingsError, ProjectKey, UpdateNestedSettingsParams, UpdateNestedSettingsResult,
        UpdateSettingsParams,
    },
};

use super::{
    document::{Document, DocumentSettings, Generations},
    document_cache::StaleEntries,
};

/// The documents and the settings of a workspace. Plain data, without locks, I/O or a clock: it
/// only changes through its `&mut self` methods, which [`super::WorkspaceServer`] calls under one
/// lock. A change reads the settings it applies under the same lock, so no document gets settings
/// older than ones it already has. A read takes a [`FileSnapshot`] under the lock and works on it
/// without the lock.
#[derive(Default)]
pub(super) struct WorkspaceState {
    /// The settings of the projects. A change copies them if a read still uses them.
    settings: Arc<WorkspaceSettings>,

    /// Incremented whenever the settings change, see [`super::CacheKey`].
    settings_version: u64,

    /// The open documents. A change copies a document if a read still uses it; the copy shares
    /// the document's cache.
    documents: HashMap<PgLSPath, Arc<Document>>,

    /// The generations of the open documents, see [`Document::generation`].
    generations: Generations,
}

/// What a read of a file works on: the settings and the open document at its path, both as they
/// were at the same point.
pub(super) struct FileSnapshot {
    settings: Arc<WorkspaceSettings>,
    document: Option<Arc<Document>>,
}

impl FileSnapshot {
    /// The settings of `project_key` that apply to the file at `path`.
    pub(super) fn settings_for(
        &self,
        project_key: ProjectKey,
        path: &Path,
    ) -> Option<PathSettings<'_>> {
        self.settings.get_settings_for_path(project_key, path)
    }

    /// The open document.
    pub(super) fn document(&self) -> Result<&Arc<Document>, WorkspaceError> {
        self.document.as_ref().ok_or_else(WorkspaceError::not_found)
    }
}

impl WorkspaceState {
    /// The settings as they are now. A read keeps them while later changes copy them.
    pub(super) fn settings(&self) -> Arc<WorkspaceSettings> {
        Arc::clone(&self.settings)
    }

    /// The open document at `path`.
    pub(super) fn document(&self, path: &PgLSPath) -> Option<Arc<Document>> {
        self.documents.get(path).cloned()
    }

    /// The settings and the open document at `path`, for a read of the file.
    pub(super) fn snapshot(&self, path: &PgLSPath) -> FileSnapshot {
        FileSnapshot {
            settings: self.settings(),
            document: self.document(path),
        }
    }

    /// Whether `doc` is still the content of the open document at `path`.
    pub(super) fn is_current(&self, path: &PgLSPath, doc: &Document) -> bool {
        self.documents
            .get(path)
            .is_some_and(|current| current.generation() == doc.generation())
    }

    /// The settings to change, after which the documents get them on their next change or read.
    fn settings_mut(&mut self) -> &mut WorkspaceSettings {
        self.settings_version += 1;
        Arc::make_mut(&mut self.settings)
    }

    /// Registers the project at `path`, unless it is registered already. Returns its key.
    pub(super) fn register_project(
        &mut self,
        path: PathBuf,
        real_path: Option<PathBuf>,
    ) -> ProjectKey {
        let settings = self.settings_mut();
        let existing = settings.get_project_key(&path);
        debug!("Register the project {:?}, known as {:?}", path, existing);

        let key = existing.unwrap_or_else(|| settings.insert_project(path));
        settings.set_real_path(key, real_path);
        key
    }

    /// Removes the project at `path` with its nested settings.
    pub(super) fn unregister_project(&mut self, path: &Path) {
        self.settings_mut().remove_project(path);
    }

    /// Applies the configuration of `params` to the root settings of its project.
    pub(super) fn update_settings(
        &mut self,
        params: UpdateSettingsParams,
    ) -> Result<(), WorkspaceError> {
        let settings = self
            .settings_mut()
            .get_settings_mut(params.project_key)
            .ok_or_else(WorkspaceError::no_project)?;

        if params.replace {
            // A configuration that can't be applied leaves the settings as they were.
            let mut replacement = Settings::default();
            replacement.merge_with_configuration(
                params.configuration,
                params.workspace_directory,
                params.vcs_base_path,
                params.gitignore_matches.as_slice(),
            )?;
            *settings = replacement;
        } else {
            settings.merge_with_configuration(
                params.configuration,
                params.workspace_directory,
                params.vcs_base_path,
                params.gitignore_matches.as_slice(),
            )?;
        }
        Ok(())
    }

    /// Replaces the settings of the configuration files below the root of the project of
    /// `params`.
    pub(super) fn update_nested_settings(
        &mut self,
        params: UpdateNestedSettingsParams,
    ) -> Result<UpdateNestedSettingsResult, WorkspaceError> {
        let mut entries = params.nested;
        // The settings above a folder decide whether it is ignored, so start with the shallowest.
        entries.sort_by(|a, b| {
            (a.directory.components().count(), &a.directory)
                .cmp(&(b.directory.components().count(), &b.directory))
        });

        let mut result = UpdateNestedSettingsResult::default();
        let mut nested: Vec<(PathBuf, Settings)> = Vec::new();
        let workspace = &self.settings;
        let project_path = workspace
            .get_project_path(params.project_key)
            .ok_or_else(WorkspaceError::no_project)?;
        let root = workspace
            .get_settings(params.project_key)
            .ok_or_else(WorkspaceError::no_project)?;

        for entry in entries {
            let directory = entry.directory;
            if directory == project_path.as_path()
                || !directory.starts_with(project_path.as_path())
                || nested.iter().any(|(applied, _)| applied == &directory)
            {
                continue;
            }
            let above = nested
                .iter()
                .rev()
                .find(|(applied, _)| directory.starts_with(applied))
                .map_or(root, |(_, settings)| settings);
            if above.files.is_ignored(&directory) {
                continue;
            }

            // A configuration that cannot be applied falls back to the defaults rather than to
            // the settings above it, which could point at another database.
            let mut settings = Settings::default();
            if let Err(error) = settings.merge_with_configuration(
                entry.configuration,
                Some(directory.clone()),
                entry.vcs_base_path,
                entry.gitignore_matches.as_slice(),
            ) {
                result.errors.push(NestedSettingsError {
                    directory: directory.clone(),
                    message: error.to_string(),
                });
                settings = Settings::default();
            }
            result.applied.push(directory.clone());
            nested.push((directory, settings));
        }

        self.settings_mut()
            .set_nested_settings(params.project_key, nested);
        Ok(result)
    }

    /// What the document at `path` takes from the current settings of `project_key`.
    fn document_settings(&self, project_key: ProjectKey, path: &Path) -> DocumentSettings {
        let path_settings = self.settings.get_settings_for_path(project_key, path);
        // The `include` and `ignore` globs match the path that the settings resolved.
        let template = path_settings.as_ref().map_or(Template::None, |settings| {
            settings.templating.template_of(settings.path())
        });
        let settings = path_settings.map(|settings| settings.settings());
        DocumentSettings {
            project_key,
            settings_version: self.settings_version,
            migration_tool: settings
                .and_then(|settings| settings.migrations.as_ref())
                .map(|migrations| migrations.tool)
                .unwrap_or_default(),
            template,
            max_size: settings.map_or(
                pgls_configuration::files::DEFAULT_FILE_SIZE_LIMIT,
                |settings| settings.files.max_size,
            ),
        }
    }

    /// Opens the document at `path` with `content`. A client that opens the file again without
    /// closing it sends its current text, which replaces the document and its caches like a close
    /// and an open. Returns the replaced document, for the caller to drop without the lock.
    pub(super) fn open(
        &mut self,
        project_key: ProjectKey,
        path: PgLSPath,
        content: String,
        version: i32,
    ) -> Option<Arc<Document>> {
        let settings = self.document_settings(project_key, &path);
        let document = Document::open(settings, content, version, &mut self.generations);
        self.documents.insert(path, Arc::new(document))
    }

    /// Closes the document at `path`. Returns it, for the caller to drop without the lock.
    pub(super) fn close(&mut self, path: &PgLSPath) -> Option<Arc<Document>> {
        self.documents.remove(path)
    }

    /// Replaces the content of the document at `path`, after giving it the current settings of
    /// `project_key` if it doesn't have them, or opens it. Returns what the changes invalidated in
    /// its cache, for the caller to drop without the lock.
    pub(super) fn change(
        &mut self,
        project_key: ProjectKey,
        path: &PgLSPath,
        content: String,
        version: i32,
    ) -> [Option<StaleEntries>; 2] {
        let stale_settings = self.refresh(project_key, path);
        let Some(doc) = self.documents.get_mut(path) else {
            self.open(project_key, path.clone(), content, version);
            return [stale_settings, None];
        };
        // A read that still works on the previous version keeps it. The copy shares the
        // document's cache.
        let stale = Arc::make_mut(doc).update_content(content, version, &mut self.generations);
        [stale_settings, Some(stale)]
    }

    /// Gives the open document at `path` the current settings of `project_key`, if the settings
    /// changed since it got them or the file belongs to another project now, e.g. after the
    /// workspace folders changed. Returns what that invalidated in its cache, for the caller to
    /// drop without the lock.
    ///
    /// Each read refreshes the document before it takes its [`FileSnapshot`], rather than every
    /// change of the settings going through the open documents. The new generation stops the
    /// reads that still run on the document with the previous settings.
    pub(super) fn refresh(
        &mut self,
        project_key: ProjectKey,
        path: &PgLSPath,
    ) -> Option<StaleEntries> {
        if self
            .documents
            .get(path)
            .is_none_or(|doc| doc.has_migration_tool_of(project_key, self.settings_version))
        {
            return None;
        }
        let settings = self.document_settings(project_key, path);
        let doc = self.documents.get_mut(path)?;
        // A read that still works with the previous settings keeps its copy, and stops since it
        // is outdated.
        Some(Arc::make_mut(doc).set_settings(settings, &mut self.generations))
    }
}

#[cfg(test)]
mod tests {
    use pgls_configuration::{PartialConfiguration, migrations::PartialMigrationsConfiguration};
    use pgls_migrations::MigrationTool;

    use super::*;

    /// The changes the tests apply to a state with one project and one file, in every order.
    #[derive(Debug, Clone, Copy)]
    enum Change {
        Open,
        Edit,
        Close,
        /// New root settings with this migration tool.
        Settings(MigrationTool),
        /// A read: refreshes the document and takes a snapshot.
        Read,
    }

    impl Change {
        const ALL: [Change; 6] = [
            Change::Open,
            Change::Edit,
            Change::Settings(MigrationTool::Dbmate),
            Change::Read,
            Change::Settings(MigrationTool::Plain),
            Change::Close,
        ];

        /// Calls `visit` with every order of [`Change::ALL`], by Heap's algorithm without
        /// recursion.
        fn every_order(mut visit: impl FnMut(&[Change])) {
            let mut changes = Self::ALL;
            let mut counters = [0; Self::ALL.len()];
            visit(&changes);
            let mut i = 0;
            while i < changes.len() {
                if counters[i] < i {
                    let swapped = if i % 2 == 0 { 0 } else { counters[i] };
                    changes.swap(swapped, i);
                    visit(&changes);
                    counters[i] += 1;
                    i = 0;
                } else {
                    counters[i] = 0;
                    i += 1;
                }
            }
        }

        /// Root settings of `project_key` with the migration tool `tool`.
        fn settings(project_key: ProjectKey, tool: MigrationTool) -> UpdateSettingsParams {
            UpdateSettingsParams {
                project_key,
                configuration: PartialConfiguration {
                    migrations: Some(PartialMigrationsConfiguration {
                        tool: Some(tool),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            }
        }
    }

    /// In every order of opens, edits, closes, settings changes and reads, a document never gets
    /// settings older than ones it got, every change and read leaves it with the current ones,
    /// and a read of a document that has them doesn't make the reads on it outdated. A snapshot
    /// keeps the settings and the document it took, consistent with each other, while later
    /// changes copy them.
    #[test]
    fn documents_only_get_newer_settings_and_reads_keep_their_snapshot() {
        let path = PgLSPath::new("20250301120000_migration.sql");
        let mut orders = 0;
        Change::every_order(|order| {
            orders += 1;
            let mut state = WorkspaceState::default();
            let project_key = state.register_project(PathBuf::new(), None);
            let mut snapshots: Vec<(FileSnapshot, u64, MigrationTool)> = Vec::new();
            let mut got: Option<u64> = None;
            for (version, change) in (1..).zip(order) {
                match *change {
                    Change::Open => {
                        drop(state.open(project_key, path.clone(), "select 1;".into(), version));
                    }
                    Change::Edit => {
                        let stale = state.change(project_key, &path, "select 2;".into(), version);
                        for stale in stale.into_iter().flatten() {
                            stale.drop_in_background();
                        }
                    }
                    Change::Close => {
                        drop(state.close(&path));
                        got = None;
                    }
                    Change::Settings(tool) => {
                        state
                            .update_settings(Change::settings(project_key, tool))
                            .expect("valid settings");
                    }
                    Change::Read => {
                        let before = state.document(&path);
                        if let Some(stale) = state.refresh(project_key, &path) {
                            stale.drop_in_background();
                        }
                        // A read of a document that already has the current settings keeps it
                        // current.
                        let snapshot = state.snapshot(&path);
                        if let (Some(before), Some(after)) = (&before, &snapshot.document) {
                            assert_eq!(
                                before.generation() == after.generation(),
                                before.has_migration_tool_of(project_key, state.settings_version),
                                "{order:?}"
                            );
                        }
                        let tool = snapshot
                            .settings_for(project_key, path.as_path())
                            .and_then(|settings| settings.migrations.as_ref().map(|m| m.tool))
                            .unwrap_or_default();
                        snapshots.push((snapshot, state.settings_version, tool));
                    }
                }

                if let Some(doc) = state.document(&path) {
                    let version = doc.settings_version();
                    assert!(got.is_none_or(|got| got <= version), "{order:?}");
                    got = Some(version);
                    if !matches!(change, Change::Settings(_)) {
                        assert!(
                            doc.has_migration_tool_of(project_key, state.settings_version),
                            "{order:?}"
                        );
                    }
                }
                for (snapshot, settings_version, tool) in &snapshots {
                    // The document of a snapshot has the settings of the snapshot.
                    if let Some(doc) = &snapshot.document {
                        assert_eq!(doc.settings_version(), *settings_version, "{order:?}");
                        assert_eq!(doc.migration_tool(), *tool, "{order:?}");
                    }
                    let current = snapshot
                        .settings_for(project_key, path.as_path())
                        .and_then(|settings| settings.migrations.as_ref().map(|m| m.tool))
                        .unwrap_or_default();
                    assert_eq!(current, *tool, "{order:?}");
                }
            }
        });
        assert_eq!(orders, 720);
    }
}
