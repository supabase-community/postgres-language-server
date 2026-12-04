use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use pgls_catalog::Snapshot;
use pgls_fs::PgLSPath;
use pgls_templating::Template;
use tracing::debug;

#[cfg(feature = "db")]
use crate::diagnostics::DatabaseConnectionError;
use crate::{
    WorkspaceError,
    settings::{PathSettings, Settings, WorkspaceSettings},
    workspace::{
        NestedSettingsError, ProjectKey, SchemaCacheScope, UpdateNestedSettingsParams,
        UpdateNestedSettingsResult, UpdateSettingsParams,
    },
};

use super::catalogs::Catalogs;
#[cfg(feature = "db")]
use super::{
    backoff::BackoffDurations,
    catalogs::{CatalogError, CatalogStatus, LoadId},
    connection_key::ConnectionKey,
    document_cache::DatabaseResults,
};
use super::{
    document::{Document, DocumentSettings, Generations},
    document_cache::StaleEntries,
};

/// What the shell learned, for [`WorkspaceState::step`].
pub(super) enum Event {
    /// A request uses the connection of `key` with the settings of `fingerprint` (see
    /// [`ConnectionKey::fingerprint`]), and its catalog if `catalog`.
    #[cfg(feature = "db")]
    Connect {
        key: ConnectionKey,
        fingerprint: u64,
        catalog: bool,
    },
    /// The catalog load `load` of [`Effect::LoadCatalog`] returned.
    #[cfg(feature = "db")]
    CatalogLoaded {
        key: ConnectionKey,
        load: LoadId,
        result: Result<Arc<Snapshot>, CatalogError>,
    },
    /// An operation on the connection of `key` with the settings of `fingerprint` returned.
    #[cfg(feature = "db")]
    ConnectionResult {
        key: ConnectionKey,
        fingerprint: u64,
        result: Result<(), DatabaseConnectionError>,
    },
    /// A statement executed on the connection of `key` may have changed its schema.
    #[cfg(feature = "db")]
    SchemaMayHaveChanged { key: ConnectionKey },
    /// A request asks to check the document at `path` of `generation` against the database.
    #[cfg(feature = "db")]
    Check { path: PgLSPath, generation: u64 },
    /// The checks of [`Effect::CheckDatabase`] of the document at `path` of `generation` found
    /// `results`. They're dropped if the document changed since.
    #[cfg(feature = "db")]
    DatabaseChecked {
        path: PgLSPath,
        generation: u64,
        results: DatabaseResults,
    },
    /// The client asked to load the catalogs of `scope` again.
    InvalidateCatalog { scope: SchemaCacheScope },
    /// The catalog from JSON was set or cleared.
    SchemaJson(Option<Arc<Snapshot>>),
    /// A deadline of [`WorkspaceState::next_deadline`] passed.
    #[cfg(feature = "db")]
    Timer,
}

/// What the shell does for [`WorkspaceState::step`], turning the results into events.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// Load the catalog of the connection of `key` and step [`Event::CatalogLoaded`]. At most
    /// one load of a connection is in flight: the requests that need it meanwhile wait for it.
    #[cfg(feature = "db")]
    LoadCatalog { key: ConnectionKey, load: LoadId },
    /// Close the pools of the connection of `key`: no settings use it, or it was idle.
    #[cfg(feature = "db")]
    DropConnection { key: ConnectionKey },
    /// Check the document at `path` of `generation` against the database (typecheck and
    /// plpgsql_check), and step [`Event::DatabaseChecked`]. The checks stop starting statements
    /// once the document changed.
    #[cfg(feature = "db")]
    CheckDatabase { path: PgLSPath, generation: u64 },
}

/// The documents, the settings and the catalogs of a workspace. Plain data, without locks, I/O
/// or a clock: it only changes through [`Self::step`] and its other `&mut self` methods, which
/// [`super::WorkspaceServer`] calls under one lock, and which take the time as `now`, the time
/// since the workspace started. A change reads the settings it applies under the same lock, so no
/// document gets settings older than ones it already has. A read takes a [`FileSnapshot`] under
/// the lock and works on it without the lock.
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

    /// The catalogs of the database connections, and their health.
    catalogs: Catalogs,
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

    /// The open document, if it has the content of `generation` (see
    /// [`Document::content_generation`]) when the request names one. A request that names a
    /// generation works on exactly that content, so its offsets are of the text its client wrote.
    /// O(1).
    pub(super) fn document(
        &self,
        generation: Option<u64>,
    ) -> Result<&Arc<Document>, WorkspaceError> {
        let Some(expected) = generation else {
            return self.document.as_ref().ok_or_else(WorkspaceError::not_found);
        };
        self.document
            .as_ref()
            .filter(|document| document.content_generation() == expected)
            .ok_or_else(WorkspaceError::document_changed)
    }
}

impl WorkspaceState {
    /// A state whose connections and catalogs that failed aren't tried again for `backoff`.
    #[cfg(feature = "db")]
    pub(super) fn with_backoff(backoff: BackoffDurations) -> Self {
        Self {
            catalogs: Catalogs::new(backoff),
            ..Self::default()
        }
    }

    /// Applies `event` at `now`, and adds what the shell has to do to `effects`.
    pub(super) fn step(&mut self, now: Duration, event: Event, effects: &mut Vec<Effect>) {
        // Without a database nothing depends on the time or has effects.
        #[cfg(not(feature = "db"))]
        let _ = (now, effects);
        match event {
            #[cfg(feature = "db")]
            Event::Connect {
                key,
                fingerprint,
                catalog,
            } => self
                .catalogs
                .connect(now, key, fingerprint, catalog, effects),
            #[cfg(feature = "db")]
            Event::CatalogLoaded { key, load, result } => {
                self.catalogs.loaded(now, &key, load, result);
                self.drop_unused_connections(effects);
            }
            #[cfg(feature = "db")]
            Event::ConnectionResult {
                key,
                fingerprint,
                result,
            } => {
                self.catalogs
                    .connection_result(now, key, fingerprint, result, effects);
                self.drop_unused_connections(effects);
            }
            #[cfg(feature = "db")]
            Event::SchemaMayHaveChanged { key } => self.catalogs.schema_may_have_changed(&key),
            #[cfg(feature = "db")]
            Event::Check { path, generation } => {
                if self.has_generation(&path, generation) {
                    effects.push(Effect::CheckDatabase { path, generation });
                }
            }
            #[cfg(feature = "db")]
            Event::DatabaseChecked {
                path,
                generation,
                results,
            } => {
                // Results of a previous content would be reused for the statements of this one.
                if let Some(doc) = self.documents.get_mut(&path)
                    && doc.generation() == generation
                {
                    Arc::make_mut(doc).set_database_results(results);
                }
            }
            Event::InvalidateCatalog { scope } => self.catalogs.invalidate(scope),
            Event::SchemaJson(json) => self.catalogs.set_json(json),
            #[cfg(feature = "db")]
            Event::Timer => self.catalogs.expire(now, effects),
        }
    }

    /// When the next [`Event::Timer`] is due: the earliest time at which an idle connection's
    /// pools or an idle catalog are dropped.
    #[cfg(feature = "db")]
    pub(super) fn next_deadline(&self) -> Option<Duration> {
        self.catalogs.next_deadline()
    }

    /// The catalog of the connection of `key` for a request at `now`, after it stepped
    /// [`Event::Connect`].
    #[cfg(feature = "db")]
    pub(super) fn catalog(&self, key: &ConnectionKey, now: Duration) -> CatalogStatus {
        self.catalogs.status(key, now)
    }

    /// The catalog set from JSON.
    pub(super) fn schema_json(&self) -> Option<Arc<Snapshot>> {
        self.catalogs.json()
    }

    /// The number of connections whose health, pools or catalog are kept.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn connection_count(&self) -> usize {
        self.catalogs.connection_count()
    }

    /// Registers a project whose settings use the database of `db`: the core only keeps the
    /// connections that some settings use.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn use_database(&mut self, db: &crate::settings::DatabaseSettings) -> ProjectKey {
        let project_key = self.register_project(PathBuf::from(&db.database), None);
        if let Some(settings) = self.settings_mut().get_settings_mut(project_key) {
            settings.db = db.clone();
        }
        project_key
    }

    /// Drops the connections that no settings of any project use any more, after a
    /// configuration changed or a project was removed. Otherwise every database a configuration
    /// ever pointed at would stay in memory until the server stops. Also after a load or an
    /// operation returned: a request that took its settings before the change connects again.
    ///
    /// Cost: O(settings + connections), a handful, per database operation.
    fn drop_unused_connections(&mut self, effects: &mut Vec<Effect>) {
        #[cfg(feature = "db")]
        {
            let used: std::collections::HashSet<ConnectionKey> = self
                .settings
                .every_settings()
                .filter(|settings| settings.db.enable_connection)
                .map(|settings| ConnectionKey::from(&settings.db))
                .collect();
            self.catalogs.retain(|key| used.contains(key), effects);
        }
        #[cfg(not(feature = "db"))]
        let _ = effects;
    }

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
        self.has_generation(path, doc.generation())
    }

    /// Whether the open document at `path` is of `generation`.
    fn has_generation(&self, path: &PgLSPath, generation: u64) -> bool {
        self.documents
            .get(path)
            .is_some_and(|current| current.generation() == generation)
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

    /// Removes the project at `path` with its nested settings, and the connections only it used.
    pub(super) fn unregister_project(&mut self, path: &Path, effects: &mut Vec<Effect>) {
        self.settings_mut().remove_project(path);
        self.drop_unused_connections(effects);
    }

    /// Applies the configuration of `params` to the root settings of its project, and drops the
    /// connections that no settings use any more.
    pub(super) fn update_settings(
        &mut self,
        params: UpdateSettingsParams,
        effects: &mut Vec<Effect>,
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
        self.drop_unused_connections(effects);
        Ok(())
    }

    /// Replaces the settings of the configuration files below the root of the project of
    /// `params`, and drops the connections that no settings use any more.
    pub(super) fn update_nested_settings(
        &mut self,
        params: UpdateNestedSettingsParams,
        effects: &mut Vec<Effect>,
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
        self.drop_unused_connections(effects);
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
    /// and an open. Returns the generation of the content, see [`Document::content_generation`],
    /// and the replaced document, for the caller to drop without the lock.
    pub(super) fn open(
        &mut self,
        project_key: ProjectKey,
        path: PgLSPath,
        content: String,
        version: i32,
    ) -> (u64, Option<Arc<Document>>) {
        let settings = self.document_settings(project_key, &path);
        let document = Document::open(settings, content, version, &mut self.generations);
        let generation = document.content_generation();
        (generation, self.documents.insert(path, Arc::new(document)))
    }

    /// Closes the document at `path`. Returns it, for the caller to drop without the lock.
    pub(super) fn close(&mut self, path: &PgLSPath) -> Option<Arc<Document>> {
        self.documents.remove(path)
    }

    /// Replaces the content of the document at `path`, after giving it the current settings of
    /// `project_key` if it doesn't have them, or opens it. Returns the generation of the content,
    /// see [`Document::content_generation`], and what the changes invalidated in its cache, for
    /// the caller to drop without the lock.
    pub(super) fn change(
        &mut self,
        project_key: ProjectKey,
        path: &PgLSPath,
        content: String,
        version: i32,
    ) -> (u64, [Option<StaleEntries>; 2]) {
        let stale_settings = self.refresh(project_key, path);
        let Some(doc) = self.documents.get_mut(path) else {
            let (generation, _) = self.open(project_key, path.clone(), content, version);
            return (generation, [stale_settings, None]);
        };
        // A read that still works on the previous version keeps it. The copy shares the
        // document's cache.
        let doc = Arc::make_mut(doc);
        let stale = doc.update_content(content, version, &mut self.generations);
        (doc.content_generation(), [stale_settings, Some(stale)])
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
    /// changes copy them. A read pinned to the content of the last open or edit works on that
    /// content across settings changes, and one pinned to any other content fails.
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
            // The content generations that opens and edits returned, the last one current.
            let mut written: Vec<u64> = Vec::new();
            for (version, change) in (1..).zip(order) {
                match *change {
                    Change::Open => {
                        let (generation, replaced) =
                            state.open(project_key, path.clone(), "select 1;".into(), version);
                        drop(replaced);
                        written.push(generation);
                    }
                    Change::Edit => {
                        let (generation, stale) =
                            state.change(project_key, &path, "select 2;".into(), version);
                        for stale in stale.into_iter().flatten() {
                            stale.drop_in_background();
                        }
                        written.push(generation);
                    }
                    Change::Close => {
                        drop(state.close(&path));
                        got = None;
                    }
                    Change::Settings(tool) => {
                        state
                            .update_settings(Change::settings(project_key, tool), &mut Vec::new())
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
                        // A read pinned to the content of the last open or edit works on it,
                        // whatever settings changed since, and one pinned to an older content
                        // or to a closed document doesn't.
                        for (index, &generation) in written.iter().enumerate() {
                            let current = index + 1 == written.len() && snapshot.document.is_some();
                            assert_eq!(
                                snapshot.document(Some(generation)).is_ok(),
                                current,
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

    /// The results of the database checks are only kept for the content they checked: a check of
    /// content that changed doesn't start, and results that arrive after a change are dropped.
    /// Results of the current content are kept and reused for the statements that later edits
    /// leave unchanged, while a read that took the document before keeps what it had.
    #[cfg(feature = "db")]
    #[test]
    fn database_results_are_only_kept_for_the_checked_content() {
        use pgls_text_size::TextRange;

        use super::super::{StatementId, document_cache::StatementDatabaseResult};

        let path = PgLSPath::new("file.sql");
        let mut state = WorkspaceState::default();
        let project_key = state.register_project(PathBuf::new(), None);
        drop(
            state
                .open(project_key, path.clone(), "select a;".into(), 1)
                .1,
        );

        let generation = |state: &WorkspaceState| state.document(&path).unwrap().generation();
        let check = |state: &mut WorkspaceState, generation: u64| {
            let mut effects = Vec::new();
            let check = Event::Check {
                path: path.clone(),
                generation,
            };
            state.step(Duration::ZERO, check, &mut effects);
            effects
        };
        let checked = |state: &mut WorkspaceState, generation: u64| {
            // plpgsql_check checked `select a;`.
            let results = DatabaseResults::new([(
                StatementId::new("select a;"),
                TextRange::new(0.into(), 9.into()),
                StatementDatabaseResult {
                    diagnostics: Vec::new(),
                    plpgsql_checked: true,
                },
            )]);
            let checked = Event::DatabaseChecked {
                path: path.clone(),
                generation,
                results,
            };
            state.step(Duration::ZERO, checked, &mut Vec::new());
        };
        let reused = |doc: &Document| {
            doc.database_results()
                .reuse(doc.top_level_statements())
                .plpgsql_checked
        };
        let edit = |state: &mut WorkspaceState, content: &str, version: i32| {
            for stale in state
                .change(project_key, &path, content.into(), version)
                .1
                .into_iter()
                .flatten()
            {
                stale.drop_in_background();
            }
        };

        // An edit between the check and its results drops them.
        let first = generation(&state);
        assert_eq!(
            check(&mut state, first),
            [Effect::CheckDatabase {
                path: path.clone(),
                generation: first,
            }]
        );
        edit(&mut state, "select a;\n", 2);
        checked(&mut state, first);
        assert!(reused(&state.document(&path).unwrap()).is_empty());
        // A check of content that changed doesn't start.
        assert!(check(&mut state, first).is_empty());

        let current = generation(&state);
        assert_eq!(check(&mut state, current).len(), 1);
        let read = state.document(&path).unwrap();
        checked(&mut state, current);
        assert_eq!(
            reused(&state.document(&path).unwrap()),
            [TextRange::new(0.into(), 9.into())]
        );
        assert!(reused(&read).is_empty());
        assert_eq!(generation(&state), current);

        // An edit of another statement keeps them, at the statement's new place.
        edit(&mut state, "select 1;\nselect a;\n", 3);
        assert_eq!(
            reused(&state.document(&path).unwrap()),
            [TextRange::new(10.into(), 19.into())]
        );
    }
}
