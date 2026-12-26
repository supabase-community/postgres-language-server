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
    settings::{PathSettings, SchemaFiles, Settings, WorkspaceSettings},
    workspace::{
        NestedSettingsError, ProjectKey, SnapshotScope, UpdateNestedSettingsParams,
        UpdateNestedSettingsResult, UpdateSettingsParams,
    },
};

use super::catalogs::Catalogs;
#[cfg(feature = "db")]
use super::{
    backoff::BackoffDurations,
    catalogs::{CatalogChange, CatalogError, CatalogStatus, LoadId, LoadedCatalog},
    connection_key::ConnectionKey,
};
use super::{
    document::{Document, DocumentSettings, Generations, ReadDocument},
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
        result: Result<LoadedCatalog, CatalogError>,
    },
    /// A session wants to know whether the schema of the connection of `key` changed since its
    /// catalog was loaded.
    #[cfg(feature = "db")]
    CheckCatalog { key: ConnectionKey },
    /// The look of [`Effect::CheckCatalog`] at the catalog of `revision` returned after `took`.
    #[cfg(feature = "db")]
    CatalogChecked {
        key: ConnectionKey,
        revision: u64,
        took: Duration,
        change: CatalogChange,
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
    /// The client asked to load the catalogs of `scope` again.
    InvalidateCatalog { scope: SnapshotScope },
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
    /// Look whether the schema of the connection of `key` changed since its catalog
    /// ([`WorkspaceState::loaded_catalog`]) was loaded, load it again if so, and step
    /// [`Event::CatalogChecked`]. At most one of a connection is in flight. No request waits for
    /// it.
    #[cfg(feature = "db")]
    CheckCatalog { key: ConnectionKey },
    /// Close the pools of the connection of `key`: no settings use it, or it was idle.
    #[cfg(feature = "db")]
    DropConnection { key: ConnectionKey },
}

/// The documents, the settings and the catalogs of a workspace. Plain data, without locks, I/O
/// or a clock: it only changes through [`Self::step`] and its other `&mut self` methods, which
/// [`super::WorkspaceServer`] calls under one lock, and which take the time as `now`, the time
/// since the workspace started. A change reads the settings it applies under the same lock, so no
/// document gets settings older than ones it already has. A read takes a [`FileSnapshot`] under
/// the lock and works on it without the lock.
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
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
#[cfg_attr(test, derive(Clone))]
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
            Event::CheckCatalog { key } => self.catalogs.check(now, key, effects),
            #[cfg(feature = "db")]
            Event::CatalogChecked {
                key,
                revision,
                took,
                change,
            } => {
                self.catalogs
                    .checked(now, key, revision, took, change, effects);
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
            Event::SchemaMayHaveChanged { key } => self.catalogs.schema_may_have_changed(now, &key),
            Event::InvalidateCatalog { scope } => self.catalogs.invalidate(now, scope),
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

    /// The catalog of the connection of `key` for a request that doesn't wait for it, see
    /// [`Catalogs::status_without_waiting`].
    #[cfg(feature = "db")]
    pub(super) fn catalog_without_waiting(
        &self,
        key: &ConnectionKey,
        fingerprint: u64,
    ) -> CatalogStatus {
        self.catalogs.status_without_waiting(key, fingerprint)
    }

    /// The catalog of the connection of `key` from before a schema change, see
    /// [`Catalogs::outdated`].
    #[cfg(feature = "db")]
    pub(super) fn outdated_catalog(
        &self,
        key: &ConnectionKey,
    ) -> Option<super::catalogs::Outdated> {
        self.catalogs.outdated(key)
    }

    /// The loaded catalog of the connection of `key`.
    #[cfg(feature = "db")]
    pub(super) fn loaded_catalog(&self, key: &ConnectionKey) -> Option<&LoadedCatalog> {
        self.catalogs.loaded_catalog(key)
    }

    /// See [`Catalogs::check_retry_after`].
    #[cfg(feature = "db")]
    pub(super) fn check_retry_after(&self, now: Duration, key: &ConnectionKey) -> Option<Duration> {
        self.catalogs.check_retry_after(now, key)
    }

    /// When a request at `now` may use the connection of `key` again, if it is backed off.
    #[cfg(feature = "db")]
    pub(super) fn retry_at(&self, key: &ConnectionKey, now: Duration) -> Option<Duration> {
        self.catalogs.retry_at(key, now)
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

    /// The load of the catalog of `key` in flight.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn loading(&self, key: &ConnectionKey) -> Option<LoadId> {
        self.catalogs.loading(key)
    }

    /// The version of the current settings, see [`Document::has_migration_tool_of`].
    #[cfg(all(test, feature = "db"))]
    pub(super) fn settings_version(&self) -> u64 {
        self.settings_version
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

    /// Hashes what decides the next steps into `state`, for the explorer of the core: the
    /// settings version, the documents and the catalogs. A generation is hashed as its index in
    /// `generations` and a load as its index in `loads`, since the core only compares them for
    /// equality. Which settings and catalogs these are is left to the explorer, which applied
    /// them.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn fingerprint(
        &self,
        state: &mut impl std::hash::Hasher,
        generations: &[u64],
        loads: &[LoadId],
    ) {
        use std::hash::Hash;

        self.settings_version.hash(state);
        let mut documents: Vec<_> = self.documents.iter().collect();
        documents.sort_unstable_by_key(|(path, _)| *path);
        for (path, doc) in documents {
            let generation = generations.iter().position(|g| *g == doc.generation());
            (
                path,
                generation,
                doc.version(),
                doc.text(),
                doc.settings_version(),
            )
                .hash(state);
            std::mem::discriminant(&doc.migration_tool()).hash(state);
        }
        self.catalogs.fingerprint(state, loads);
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
            let used = self.used_connections();
            self.catalogs.retain(|key| used.contains(key), effects);
        }
        #[cfg(not(feature = "db"))]
        let _ = effects;
    }

    /// The connections that some settings use.
    #[cfg(feature = "db")]
    fn used_connections(&self) -> std::collections::HashSet<ConnectionKey> {
        self.settings
            .every_settings()
            .filter(|settings| settings.db.enable_connection)
            .map(|settings| ConnectionKey::from(&settings.db))
            .collect()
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

    /// Applies the configuration of `params` to the root settings of its project, with its schema
    /// file from `schema_files`, and drops the connections that no settings use any more.
    pub(super) fn update_settings(
        &mut self,
        params: UpdateSettingsParams,
        schema_files: &SchemaFiles,
        effects: &mut Vec<Effect>,
    ) -> Result<(), WorkspaceError> {
        let settings = self
            .settings_mut()
            .get_settings_mut(params.project_key)
            .ok_or_else(WorkspaceError::no_project)?;

        let schema_file =
            schema_files.get(&params.configuration, params.workspace_directory.as_deref())?;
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
        // Merging the `db` section of the configuration replaced the schema file.
        if schema_file.is_some() {
            settings.db.schema_file = schema_file;
        }
        self.drop_unused_connections(effects);
        Ok(())
    }

    /// Replaces the settings of the configuration files below the root of the project of
    /// `params`, with their schema files from `schema_files`, and drops the connections that no
    /// settings use any more.
    pub(super) fn update_nested_settings(
        &mut self,
        params: UpdateNestedSettingsParams,
        schema_files: &SchemaFiles,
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
            let applied = schema_files
                .get(&entry.configuration, Some(&directory))
                .and_then(|schema_file| {
                    settings.merge_with_configuration(
                        entry.configuration,
                        Some(directory.clone()),
                        entry.vcs_base_path,
                        entry.gitignore_matches.as_slice(),
                    )?;
                    settings.db.schema_file = schema_file;
                    Ok(())
                });
            if let Err(error) = applied {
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
    pub(super) fn document_settings(
        &self,
        project_key: ProjectKey,
        path: &Path,
    ) -> DocumentSettings {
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

    /// Opens the document at `path` like [`Self::open`], with a content that was read without the
    /// lock, see [`Document::read_content`]. If the settings changed since `document_settings`
    /// gave the ones it was read with, it is read again with the current ones, so that no
    /// document gets older settings than it had.
    pub(super) fn open_read(
        &mut self,
        project_key: ProjectKey,
        path: PgLSPath,
        document: ReadDocument,
    ) -> (u64, Option<Arc<Document>>) {
        let document = if document.settings_version() == self.settings_version {
            document
        } else {
            document.reread(self.document_settings(project_key, &path))
        };
        let document = document.open(&mut self.generations);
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

/// The invariants of the core that hold whatever the shell does, which the explorer of the core
/// (`explore.rs`) and the simulations of the language server check after their steps. What they
/// check beyond these depends on what they model of the shell.
#[cfg(all(any(test, feature = "testing"), feature = "db"))]
impl WorkspaceState {
    /// W1: no open document has older settings than it had. `had` is the newest settings
    /// version that each path had, which this updates.
    pub(super) fn check_settings_only_get_newer(&self, had: &mut HashMap<PgLSPath, u64>) {
        for (path, doc) in &self.documents {
            let version = doc.settings_version();
            let newest = had.entry(path.clone()).or_insert(version);
            assert!(
                *newest <= version,
                "W1: the document {} got older settings than it had",
                path.as_path().display()
            );
            *newest = version;
        }
    }

    /// W3: the catalog that the core keeps of a connection is one that `is_current` accepts: the
    /// load started after the last schema change or invalidation that the core learned of.
    pub(super) fn check_catalogs(
        &self,
        is_current: impl Fn(&ConnectionKey, &Arc<Snapshot>) -> bool,
    ) {
        for (key, catalog) in self.catalogs.connections() {
            if let Some(catalog) = catalog {
                assert!(
                    is_current(key, catalog),
                    "W3: the core keeps a catalog of {} loaded before a schema change",
                    key.database
                );
            }
        }
    }

    /// W5, once no request has anything left to do: no load is stuck in `Loading`, the core keeps
    /// no connection that no settings use, and the connections whose `pools` the shell holds are
    /// kept, with a deadline that drops them.
    pub(super) fn check_quiescent(&self, pools: &[ConnectionKey]) {
        let used = self.used_connections();
        for (key, _) in self.catalogs.connections() {
            assert_eq!(
                self.catalogs.loading(key),
                None,
                "W5: the load of the catalog of {} is stuck",
                key.database
            );
            assert!(
                used.contains(key),
                "W5: the core keeps the connection to {}, which no settings use",
                key.database
            );
        }
        for key in pools {
            assert!(
                self.catalogs.connections().any(|(kept, _)| kept == key),
                "W5: pools of the connection to {}, which the core doesn't keep",
                key.database
            );
        }
        assert!(
            pools.is_empty() || self.next_deadline().is_some(),
            "W5: pools without a deadline"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pgls_fs::PgLSPath;
    use pgls_migrations::MigrationTool;

    use super::WorkspaceState;
    use crate::{settings::MigrationSettings, workspace::server::document::Document};

    #[test]
    fn a_document_read_without_the_lock_is_opened_with_the_current_settings() {
        let mut state = WorkspaceState::default();
        let key = state.register_project(PathBuf::from("/project"), None);
        let path = PgLSPath::new("/project/0001_init.sql");
        let text = "-- migrate:up\ncreate table t (a int);\n-- migrate:down\ndrop table t;\n";

        // Read with the settings as they are when it opens.
        let read = Document::read_content(state.document_settings(key, &path), text.to_string(), 1);
        let (generation, replaced) = state.open_read(key, path.clone(), read);
        assert!(replaced.is_none());
        let doc = state.document(&path).unwrap();
        assert_eq!(doc.content_generation(), generation);
        assert!(doc.has_migration_tool_of(key, state.settings_version));
        assert!(doc.migration_sections().is_empty());

        // The settings change while the document is read: it is read again with the new ones.
        let read = Document::read_content(state.document_settings(key, &path), text.to_string(), 2);
        state
            .settings_mut()
            .get_settings_mut(key)
            .unwrap()
            .migrations = Some(MigrationSettings {
            tool: MigrationTool::Dbmate,
            ..Default::default()
        });
        let (generation, replaced) = state.open_read(key, path.clone(), read);
        assert!(replaced.is_some());
        let doc = state.document(&path).unwrap();
        assert!(generation > replaced.unwrap().content_generation());
        assert!(doc.has_migration_tool_of(key, state.settings_version));
        assert_eq!(doc.migration_sections().len(), 2);
    }
}
