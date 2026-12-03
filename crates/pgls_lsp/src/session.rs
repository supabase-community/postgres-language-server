use crate::activity::{Activity, AwaitPoint};
use crate::adapters::negotiated_encoding;
use crate::diagnostics::LspError;
use crate::documents::Document;
use crate::utils;
use anyhow::Result;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use parking_lot::{Mutex, RwLock};
use pgls_analyse::RuleCategoriesBuilder;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::{ConfigurationPathHint, PartialConfiguration};
use pgls_diagnostics::{DiagnosticExt, Error};
use pgls_fs::{ConfigName, FileSystem, PgLSPath};
use pgls_line_index::{PositionEncoding, WideEncoding};
use pgls_workspace::Workspace;
use pgls_workspace::configuration::{
    ConfigurationLayers, ConfigurationNotice, ConfigureProjectParams, ConfiguredProject,
    NestedConfiguration, NestedConfigurationSearch, VcsIntegration, apply_nested_configurations,
    configure_project, is_searched_for_configuration,
};
use pgls_workspace::features;
use pgls_workspace::features::diagnostics::DatabaseChecks;
use pgls_workspace::settings::FilesSettings;
use pgls_workspace::workspace::{
    FindProjectParams, ProjectKey, RegisterProjectFolderParams, UnregisterProjectFolderParams,
};
use pgls_workspace::{DynRef, WorkspaceError};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::OnceCell;
use tokio::task::{AbortHandle, JoinHandle};
use tower_lsp_server::ls_types::Uri;
use tower_lsp_server::ls_types::{self, ClientCapabilities};
use tower_lsp_server::ls_types::{
    DidChangeWatchedFilesRegistrationOptions, FileSystemWatcher, GlobPattern, OneOf,
    RelativePattern, WatchKind,
};
use tower_lsp_server::ls_types::{MessageType, Registration};
use tower_lsp_server::ls_types::{Unregistration, WorkspaceFolder};
use tracing::{debug, error, info, warn};

/// How long the server waits before it reacts to a burst of events. The defaults suit editors;
/// tests set them short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebounceDurations {
    /// Debounce delay for `textDocument/didChange` diagnostics.
    ///
    /// After each keystroke the server waits this long before running analysis.
    /// If another change arrives within the window the previous task is cancelled
    /// and the timer resets, so only one analysis run fires per burst.
    pub diagnostics: Duration,
    /// Debounce delay for the checks against the database after `textDocument/didSave`, so that
    /// a burst of saves, e.g. by an editor that saves automatically, runs them once.
    pub database_checks: Duration,
    /// How long the server waits after a configuration file changed before it reloads the
    /// configuration, so that a burst of changes causes one reload.
    pub configuration_reload: Duration,
}

impl Default for DebounceDurations {
    fn default() -> Self {
        Self {
            diagnostics: Duration::from_millis(300),
            database_checks: Duration::from_millis(500),
            configuration_reload: Duration::from_millis(200),
        }
    }
}

/// Key, uniquely identifying a LSP session.
#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
pub(crate) struct SessionKey(pub u64);

/// Represents the state of an LSP server session.
pub(crate) struct Session {
    /// The unique key identifying this session.
    pub(crate) key: SessionKey,

    /// The LSP client for this session.
    pub(crate) client: tower_lsp_server::Client,

    /// The parameters provided by the client in the "initialize" request
    initialize_params: OnceCell<InitializeParams>,

    pub(crate) workspace: Arc<dyn Workspace>,

    configuration_status: AtomicU8,

    /// A flag to notify a message to the user when the configuration is broken, and the LSP attempts
    /// to update the diagnostics
    notified_broken_configuration: AtomicBool,

    /// A flag to notify a message to the user when they are using the deprecated config filename
    notified_deprecated_config: AtomicBool,

    /// Whether the user was told about deprecated settings in the configuration.
    notified_deprecated_settings: AtomicBool,

    /// File system to read files inside the workspace
    pub(crate) fs: DynRef<'static, dyn FileSystem>,

    documents: RwLock<FxHashMap<ls_types::Uri, Arc<Document>>>,

    /// Held to write while a didOpen, didChange or didClose changes a document in the workspace
    /// and in `documents`, and to read while a request takes its document or checks that it is
    /// still current, see [`Session::document_snapshot`]. A request doesn't hold it while it reads
    /// the workspace, so it never holds up an edit.
    document_writes: tokio::sync::RwLock<()>,

    /// The document that the newest close of each URL removed, while that close waits to clear
    /// its diagnostics, see [`Session::close_document`].
    closing: Mutex<FxHashMap<ls_types::Uri, Arc<Document>>>,

    pub(crate) cancellation: Arc<Notify>,

    pub(crate) config_path: Option<PathBuf>,

    /// The database settings of the environment variables, applied on every config load.
    environment: Option<PartialDatabaseConfiguration>,

    /// Layer set through workspace/didChangeConfiguration and the custom override request.
    client_overrides: RwLock<Option<PartialConfiguration>>,

    /// The workspace folders, which the client can change after the initialization. `None` if the
    /// client has none and uses the root URI.
    workspace_folders: RwLock<Option<Vec<PathBuf>>>,

    /// The projects of the workspace by their folder, deepest first: one per workspace folder, or
    /// one for the root. The workspace finds the project of a document; these are the folders to
    /// unregister when they are removed.
    projects: RwLock<Vec<(PathBuf, ProjectKey)>>,

    /// The project of the files outside every workspace folder, once one was opened.
    folderless_project: OnceLock<ProjectKey>,

    /// The files settings of the root configuration of each project, by its folder. They decide
    /// which folders are searched for nested configuration files.
    root_files: parking_lot::RwLock<FxHashMap<PathBuf, Arc<FilesSettings>>>,

    /// The files the configuration was loaded from besides the nested configuration files: the
    /// root configuration files, which can be above a workspace folder or the user
    /// configuration, and the files they and the nested ones extend. Changing one of them
    /// reloads the configuration.
    configuration_files: parking_lot::RwLock<FxHashSet<PathBuf>>,

    /// Whether a reload for changed configuration files is scheduled and hasn't started yet.
    reload_scheduled: AtomicBool,

    /// Serialises a whole configuration transition: storing the layer, reloading the settings and
    /// refreshing the diagnostics of all open documents.
    ///
    /// Two transitions really can run at the same time — the server runs on a multi-threaded
    /// runtime and tower-lsp handles several messages concurrently — and a burst of client
    /// requests would otherwise run one full reload and one type check pass per message. That an
    /// older transition's diagnostics never replace a newer one's holds either way, see
    /// [`Document::publishes_run`].
    ///
    /// What it is *not* needed for is the applied layer itself: that is read immediately before the
    /// synchronous `update_settings` call, so the transition that writes last always writes the
    /// layer that was current at that moment.
    configuration_transition: tokio::sync::Mutex<()>,

    /// Configuration transitions currently running, and the highest count observed. The lock above
    /// keeps both at one; [`Session::max_concurrent_transitions`] lets the tests assert that.
    #[cfg(test)]
    running_transitions: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    max_running_transitions: std::sync::atomic::AtomicUsize,

    /// Per-URL pending debounced diagnostic tasks.
    ///
    /// When `did_change` or `did_save` fires, any pending task for the URL is aborted
    /// before a new task is spawned. This ensures that only one analysis run
    /// fires at the end of a rapid-fire burst rather than one per keystroke.
    diagnostic_debounce: Arc<Mutex<FxHashMap<ls_types::Uri, PendingDiagnostics>>>,

    /// Set when diagnostics, inlay hints or semantic tokens were computed while the database was
    /// unreachable, so without it. The next diagnostics run that finds it reachable checks every
    /// document again and asks the client to request inlay hints and semantic tokens again.
    checked_without_database: AtomicBool,

    /// How long the debounces wait.
    debounce: DebounceDurations,

    /// Held while diagnostics are checked to be current and then published, and while the
    /// diagnostics of a closed document are cleared. Without it, a run that found its document
    /// current could publish after a newer run or after the close.
    pub(crate) publishing: tokio::sync::Mutex<()>,

    /// The number of the last diagnostics run that started, see [`Document::publishes_run`].
    diagnostics_runs: AtomicU64,

    /// The work in flight, which tests wait for.
    pub(crate) activity: Activity,
}

/// A debounced diagnostic task that hasn't started yet.
struct PendingDiagnostics {
    handle: AbortHandle,
    /// Whether it checks against the database. A change that replaces the task keeps a pending
    /// check, see [`Session::schedule_diagnostics`].
    database_checks: DatabaseChecks,
}

/// The parameters provided by the client in the "initialize" request
struct InitializeParams {
    /// The capabilities provided by the client as part of [`ls_types::InitializeParams`]
    client_capabilities: ls_types::ClientCapabilities,
    root_uri: Option<Uri>,
}

#[repr(u8)]
pub(crate) enum ConfigurationStatus {
    /// The configuration file was properly loaded
    Loaded = 0,
    /// The configuration file does not exist
    Missing = 1,
    /// The configuration file exists but could not be loaded
    Error = 2,
    /// Currently loading the configuration
    Loading = 3,
}

impl ConfigurationStatus {
    pub(crate) const fn is_error(&self) -> bool {
        matches!(self, ConfigurationStatus::Error)
    }
}

impl TryFrom<u8> for ConfigurationStatus {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, ()> {
        match value {
            0 => Ok(Self::Loaded),
            1 => Ok(Self::Missing),
            2 => Ok(Self::Error),
            3 => Ok(Self::Loading),
            _ => Err(()),
        }
    }
}

pub(crate) type SessionHandle = Arc<Session>;

/// Holds the set of capabilities supported by the Language Server
/// instance and whether they are enabled or not
#[derive(Default)]
pub(crate) struct CapabilitySet {
    registry: FxHashMap<&'static str, (&'static str, CapabilityStatus)>,
}

/// Represents whether a capability is enabled or not, optionally holding the
/// configuration associated with the capability
pub(crate) enum CapabilityStatus {
    Enable(Option<Value>),
    Disable,
}

impl CapabilitySet {
    /// Insert a capability in the set
    pub(crate) fn add_capability(
        &mut self,
        id: &'static str,
        method: &'static str,
        status: CapabilityStatus,
    ) {
        self.registry.insert(id, (method, status));
    }
}

impl Session {
    pub(crate) fn new(
        key: SessionKey,
        client: tower_lsp_server::Client,
        workspace: Arc<dyn Workspace>,
        cancellation: Arc<Notify>,
        fs: DynRef<'static, dyn FileSystem>,
        environment: Option<PartialDatabaseConfiguration>,
        debounce: DebounceDurations,
    ) -> Self {
        let documents = Default::default();
        Self {
            key,
            client,
            initialize_params: OnceCell::default(),
            workspace,
            configuration_status: AtomicU8::new(ConfigurationStatus::Missing as u8),
            documents,
            closing: Mutex::default(),
            fs,
            cancellation,
            config_path: None,
            notified_broken_configuration: AtomicBool::new(false),
            notified_deprecated_config: AtomicBool::new(false),
            notified_deprecated_settings: AtomicBool::new(false),
            environment,
            client_overrides: RwLock::default(),
            workspace_folders: RwLock::default(),
            projects: RwLock::default(),
            folderless_project: OnceLock::new(),
            root_files: parking_lot::RwLock::default(),
            configuration_files: parking_lot::RwLock::default(),
            reload_scheduled: AtomicBool::new(false),
            configuration_transition: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            running_transitions: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            max_running_transitions: std::sync::atomic::AtomicUsize::new(0),
            diagnostic_debounce: Arc::new(Mutex::new(FxHashMap::default())),
            checked_without_database: AtomicBool::new(false),
            debounce,
            publishing: tokio::sync::Mutex::new(()),
            document_writes: tokio::sync::RwLock::new(()),
            diagnostics_runs: AtomicU64::new(0),
            activity: Activity::default(),
        }
    }

    pub(crate) fn set_config_path(&mut self, path: PathBuf) {
        self.config_path = Some(path);
    }

    /// Initialize this session instance with the incoming initialization parameters from the client
    pub(crate) fn initialize(
        &self,
        client_capabilities: ls_types::ClientCapabilities,
        root_uri: Option<Uri>,
        workspace_folders: Option<Vec<WorkspaceFolder>>,
    ) {
        *self.workspace_folders.write() = workspace_folders.as_ref().map(|folders| {
            folders
                .iter()
                .filter_map(|folder| {
                    let path = folder.uri.to_file_path().map(|path| path.into_owned());
                    if path.is_none() {
                        error!(
                            "The Workspace root URI {:?} could not be parsed as a filesystem path",
                            folder.uri
                        );
                    }
                    path
                })
                .collect()
        });
        let result = self.initialize_params.set(InitializeParams {
            client_capabilities,
            root_uri,
        });

        if let Err(err) = result {
            error!("Failed to initialize session: {err}");
        }
    }

    /// Registers the capabilities that depend on the client and the workspace folders.
    pub(crate) async fn setup_capabilities(&self) {
        let mut capabilities = CapabilitySet::default();

        capabilities.add_capability(
            "pgls_did_change_extension_settings",
            "workspace/didChangeConfiguration",
            if self.can_register_did_change_configuration() {
                CapabilityStatus::Enable(None)
            } else {
                CapabilityStatus::Disable
            },
        );

        let watchers = self.configuration_watchers();
        capabilities.add_capability(
            "pgls_did_change_workspace_settings",
            "workspace/didChangeWatchedFiles",
            if watchers.is_empty() {
                CapabilityStatus::Disable
            } else {
                CapabilityStatus::Enable(Some(json!(DidChangeWatchedFilesRegistrationOptions {
                    watchers
                })))
            },
        );

        self.register_capabilities(capabilities).await;
    }

    /// The watchers for the files the configuration comes from: the configuration files below
    /// each workspace folder (or the root), the explicit configuration file, the user
    /// configuration, and the files the loaded configuration files extend.
    fn configuration_watchers(&self) -> Vec<FileSystemWatcher> {
        let relative_patterns = self
            .client_capabilities()
            .and_then(|capabilities| capabilities.workspace.as_ref())
            .and_then(|workspace| workspace.did_change_watched_files)
            .and_then(|watched_files| watched_files.relative_pattern_support)
            == Some(true);
        let watcher = |folder: &Path, pattern: &str| {
            let glob_pattern = match Uri::from_file_path(folder).filter(|_| relative_patterns) {
                Some(base_uri) => GlobPattern::Relative(RelativePattern {
                    base_uri: OneOf::Right(base_uri),
                    pattern: pattern.to_string(),
                }),
                None => GlobPattern::String(format!("{}/{pattern}", escape_glob(folder))),
            };
            FileSystemWatcher {
                glob_pattern,
                kind: Some(WatchKind::all()),
            }
        };

        let folders = match &self.config_path {
            // A configuration file chosen by the user applies to everything.
            Some(_) => Vec::new(),
            None => self
                .get_workspace_folders()
                .or_else(|| self.base_path().map(|base_path| vec![base_path]))
                .unwrap_or_default(),
        };
        let mut watchers: Vec<_> = folders
            .iter()
            .flat_map(|folder| {
                ConfigName::file_names()
                    .into_iter()
                    .map(move |file_name| watcher(folder, &format!("**/{file_name}")))
            })
            .collect();

        let mut files: Vec<PathBuf> =
            self.configuration_files
                .read()
                .iter()
                .cloned()
                .chain(self.config_path.iter().map(
                    |config_path| match self.fs.working_directory() {
                        Some(working_directory) if config_path.is_relative() => {
                            working_directory.join(config_path)
                        }
                        _ => config_path.clone(),
                    },
                ))
                .chain(
                    self.fs
                        .user_config_directories()
                        .into_iter()
                        .map(|directory| directory.join(ConfigName::pgls_jsonc())),
                )
                .collect();
        files.sort();
        files.dedup();
        watchers.extend(files.iter().filter_map(|file| {
            let file_name = file.file_name()?.to_str()?;
            Some(watcher(file.parent()?, &escape_glob(Path::new(file_name))))
        }));
        watchers
    }

    /// Whether a change of the file at `path` changes the configuration: a configuration file at
    /// or above a workspace folder, or one below it that the nested configuration search looks
    /// at. Others, e.g. in `node_modules` or in ignored folders, are skipped.
    pub(crate) fn is_configuration_change(&self, path: &Path) -> bool {
        if self.configuration_files.read().contains(path) {
            return true;
        }
        let is_configuration_file = path
            .file_name()
            .and_then(|file_name| file_name.to_str())
            .is_some_and(|file_name| ConfigName::file_names().contains(&file_name));
        let Some(directory) = path.parent().filter(|_| is_configuration_file) else {
            return false;
        };
        let projects = self.projects.read();
        let Some((folder, _)) = projects
            .iter()
            .find(|(folder, _)| directory.starts_with(folder))
        else {
            return true;
        };
        let root_files = self.root_files.read().get(folder).cloned();
        is_searched_for_configuration(&self.fs, folder, root_files.as_deref(), directory)
    }

    /// Reloads the configuration and refreshes the diagnostics shortly, once for every
    /// configuration file that changes in the meantime, such as during a `git checkout`.
    pub(crate) fn schedule_configuration_reload(self: &Arc<Self>) {
        if self.reload_scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let session = Arc::clone(self);
        let job = self.activity.job();
        tokio::spawn(async move {
            let _job = job;
            tokio::time::sleep(session.debounce.configuration_reload).await;
            // A change from here on needs another reload, as this one may have read the file
            // before it.
            session.reload_scheduled.store(false, Ordering::Release);
            session.reload_workspace_settings().await;
            session.setup_capabilities().await;
            session.update_all_diagnostics().await;
        });
    }

    /// Register a set of capabilities with the client
    pub(crate) async fn register_capabilities(&self, capabilities: CapabilitySet) {
        let mut registrations = Vec::new();
        let mut unregistrations = Vec::new();

        let mut register_methods = String::new();
        let mut unregister_methods = String::new();

        for (id, (method, status)) in capabilities.registry {
            unregistrations.push(Unregistration {
                id: id.to_string(),
                method: method.to_string(),
            });

            if !unregister_methods.is_empty() {
                unregister_methods.push_str(", ");
            }

            unregister_methods.push_str(method);

            if let CapabilityStatus::Enable(register_options) = status {
                registrations.push(Registration {
                    id: id.to_string(),
                    method: method.to_string(),
                    register_options,
                });

                if !register_methods.is_empty() {
                    register_methods.push_str(", ");
                }

                register_methods.push_str(method);
            }
        }

        match self.client.unregister_capability(unregistrations).await {
            Err(e) => {
                error!(
                    "Error unregistering {unregister_methods:?} capabilities: {}",
                    e
                );
            }
            _ => {
                info!("Unregister capabilities {unregister_methods:?}");
            }
        }

        match self.client.register_capability(registrations).await {
            Err(e) => {
                error!("Error registering {register_methods:?} capabilities: {}", e);
            }
            _ => {
                info!("Register capabilities {register_methods:?}");
            }
        }
    }

    /// Computes diagnostics for the file matching the provided url and publishes
    /// them to the client. Called from [`handlers::text_document`] when a file's
    /// contents changes.
    ///
    /// With [`DatabaseChecks::Reuse`], the checks against the database don't run: the
    /// diagnostics of the unchanged statements are those of the last run. They run when the file
    /// is opened or saved, and when the settings or the database schema change.
    #[tracing::instrument(level = "trace", skip_all, fields(url = display(url.as_str()), diagnostic_count), err)]
    pub(crate) async fn update_diagnostics(
        &self,
        url: ls_types::Uri,
        database_checks: DatabaseChecks,
    ) -> Result<(), LspError> {
        let pgls_path = self.file_path(&url)?;
        let doc = self.document(&url)?;
        let captured_version = doc.version;
        let run = self.next_diagnostics_run();
        if self.configuration_status().is_error() && !self.notified_broken_configuration() {
            self.set_notified_broken_configuration();
            self.client
                    .show_message(MessageType::WARNING, "The configuration file has errors. PgLSP will report only parsing errors until the configuration is fixed.")
                    .await;
        }

        let categories = RuleCategoriesBuilder::default().all();

        let diagnostics: Vec<ls_types::Diagnostic> = {
            // The analysis takes long on large files, so it runs off the async runtime. It stops
            // early if the document changes meanwhile.
            let workspace = Arc::clone(&self.workspace);
            let params = features::diagnostics::PullFileDiagnosticsParams {
                project_key: self.project_key(&pgls_path),
                path: pgls_path.clone(),
                max_diagnostics: u32::MAX,
                categories: categories.build(),
                only: Vec::new(),
                skip: Vec::new(),
                database_checks,
            };
            let result = self
                .spawn_blocking(move || workspace.pull_file_diagnostics(params))
                .await
                .map_err(anyhow::Error::from)??;

            // The workspace and the session take a change one after the other, so the
            // workspace may have analysed another version, or stopped because of a change. Its
            // diagnostics don't fit the line index of this one; the change publishes its own. A
            // settings change that stopped it keeps the version, and the refresh after the
            // settings reload publishes the diagnostics.
            if result.stopped
                || result
                    .version
                    .is_some_and(|version| version != captured_version)
                || !self.is_current_document(&url, &doc)
            {
                debug!(
                    "discarding the diagnostics of version {:?} of {} (stopped: {}): the document is at version {captured_version}",
                    result.version,
                    url.as_str(),
                    result.stopped,
                );
                return Ok(());
            }

            result
                .diagnostics
                .into_iter()
                .filter_map(|d| {
                    match utils::diagnostic_to_lsp(
                        d,
                        &url,
                        &doc.line_index,
                        self.position_encoding(),
                        None,
                    ) {
                        Ok(diag) => Some(diag),
                        Err(err) => {
                            error!("failed to convert diagnostic to LSP: {err:?}");
                            None
                        }
                    }
                })
                .collect()
        };

        self.activity.pause(AwaitPoint::Publish).await;
        if !self.publish_run(url, &doc, run, diagnostics).await {
            return Ok(());
        }

        // A run skips the checks against a database it can't reach, and only an edit, a save or
        // a configuration change would run them again. A failed connection is backed off, so the
        // check finds the database unreachable whenever the run did.
        let workspace = Arc::clone(&self.workspace);
        let params = features::diagnostics::CheckDatabaseConnectionParams {
            project_key: self.project_key(&pgls_path),
        };
        let reachable = self
            .spawn_blocking(move || workspace.check_database_connection(params))
            .await
            .is_ok_and(|connection| {
                connection.is_ok_and(|connection| connection.errors.is_empty())
            });
        if !reachable {
            self.checked_without_database.store(true, Ordering::Relaxed);
        } else if self.checked_without_database.swap(false, Ordering::Relaxed) {
            Box::pin(self.update_all_diagnostics()).await;
        }

        Ok(())
    }

    /// The number of a diagnostics run that starts now, see [`Document::publishes_run`]. It is
    /// taken before the run reads the settings: a run that starts after a settings change
    /// acquires the number of every run before it, so a newer number never has older settings.
    pub(crate) fn next_diagnostics_run(&self) -> u64 {
        self.diagnostics_runs.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Publishes the diagnostics that the run `run` computed for `doc`, and returns whether it
    /// did. They are outdated if a change, or closing and opening the document again, which can
    /// reset its version to the same or a lower number, replaced `doc`, or if a newer run
    /// published already.
    pub(crate) async fn publish_run(
        &self,
        url: ls_types::Uri,
        doc: &Arc<Document>,
        run: u64,
        diagnostics: Vec<ls_types::Diagnostic>,
    ) -> bool {
        let _publishing = self.publishing.lock().await;
        if !self.is_current_document(&url, doc) || !doc.publishes_run(run) {
            debug!(
                "discarding stale diagnostics of run {run} for version {} of {}",
                doc.version,
                url.as_str(),
            );
            return false;
        }
        self.publish_diagnostics(url, diagnostics, Some(doc.version))
            .await;
        true
    }

    /// Forgets the document `url` and clears its diagnostics in the client, as a didClose does
    /// after it closed the file in the workspace.
    #[cfg(test)]
    pub(crate) async fn close_document(&self, url: ls_types::Uri) {
        if let Some(closed) = self.forget_document(&url) {
            self.clear_closed_document(url, closed).await;
        }
    }

    /// Forgets the document `url`, and returns it unless it was forgotten already, e.g. by a
    /// second didClose, whose close cleared its diagnostics already.
    pub(crate) fn forget_document(&self, url: &ls_types::Uri) -> Option<Arc<Document>> {
        // Forgotten before the close waits: the workspace closed the file already, so a request
        // that the transport handles meanwhile would take the document as current and fail. A
        // diagnostics run that found it current before publishes before the clear of
        // [`Session::clear_closed_document`].
        let closed = self.documents.write().remove(url)?;
        self.closing.lock().insert(url.clone(), Arc::clone(&closed));
        Some(closed)
    }

    /// Clears the diagnostics of the document `closed` at `url`, which
    /// [`Session::forget_document`] forgot.
    pub(crate) async fn clear_closed_document(&self, url: ls_types::Uri, closed: Arc<Document>) {
        self.activity.pause(AwaitPoint::Close).await;
        let _publishing = self.publishing.lock().await;
        // The transport handles several messages at once, so a didOpen of `url` can overtake this
        // close while it waits. The reopened document keeps its diagnostics: its own run publishes
        // them, possibly before this close, and clearing them would leave the open document
        // without any until the next edit. If the client closed it again meanwhile, that close
        // clears them, and a clear of this one would come after the reopened document's
        // diagnostics as a second one.
        let newest = {
            let mut closing = self.closing.lock();
            let newest = closing
                .get(&url)
                .is_some_and(|newest| Arc::ptr_eq(newest, &closed));
            if newest {
                closing.remove(&url);
            }
            newest
        };
        if !newest || self.documents.read().contains_key(&url) {
            debug!(
                "keeping the diagnostics of {}, which was opened again",
                url.as_str()
            );
            return;
        }
        self.publish_diagnostics(url, Vec::new(), None).await;
    }

    /// Sends the diagnostics of `url` to the client.
    async fn publish_diagnostics(
        &self,
        url: ls_types::Uri,
        diagnostics: Vec<ls_types::Diagnostic>,
        version: Option<i32>,
    ) {
        self.client
            .publish_diagnostics(url, diagnostics, version)
            .await;
        self.activity.diagnostics_published();
    }

    /// Runs `work` on tokio's blocking thread pool, so that the runtime keeps handling messages
    /// meanwhile, and returns its result or the panic it raised.
    pub(crate) fn spawn_blocking<F, R>(&self, work: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let job = self.activity.job();
        let activity = self.activity.clone();
        tokio::task::spawn_blocking(move || {
            let _job = job;
            activity.pause_blocking(AwaitPoint::Blocking);
            work()
        })
    }

    /// Records that inlay hints or semantic tokens were requested while the database was
    /// unreachable, so that the client is asked to request them again once it is reachable.
    pub(crate) fn checked_without_database(&self) {
        self.checked_without_database.store(true, Ordering::Relaxed);
    }

    /// Asks the client to request inlay hints and semantic tokens again, if it supports that.
    /// Called whenever their results may have changed without an edit: the configuration was
    /// reloaded, the schema changed, or the database became reachable.
    pub(crate) fn refresh_editor_features(&self) {
        let workspace = self
            .client_capabilities()
            .and_then(|capabilities| capabilities.workspace.as_ref());
        let inlay_hints = workspace
            .and_then(|workspace| workspace.inlay_hint.as_ref())
            .and_then(|inlay_hint| inlay_hint.refresh_support)
            .unwrap_or(false);
        let semantic_tokens = workspace
            .and_then(|workspace| workspace.semantic_tokens.as_ref())
            .and_then(|semantic_tokens| semantic_tokens.refresh_support)
            .unwrap_or(false);
        if !inlay_hints && !semantic_tokens {
            return;
        }
        // The client answers these requests asynchronously, so don't wait for it.
        let client = self.client.clone();
        let job = self.activity.job();
        tokio::spawn(async move {
            let _job = job;
            if inlay_hints && let Err(err) = client.inlay_hint_refresh().await {
                error!("Failed to refresh inlay hints: {err}");
            }
            if semantic_tokens && let Err(err) = client.semantic_tokens_refresh().await {
                error!("Failed to refresh semantic tokens: {err}");
            }
        });
    }

    /// Schedules a debounced diagnostic update for the given URL.
    ///
    /// If a diagnostic task for `url` is already pending it is aborted first,
    /// resetting the debounce window. A new task is spawned that waits
    /// [`DebounceDurations::diagnostics`] before calling [`Self::update_diagnostics`].
    /// This prevents a rapid-fire `textDocument/didChange` burst from queuing
    /// one analysis run per keystroke.
    ///
    /// With [`DatabaseChecks::Run`], after a save, it waits
    /// [`DebounceDurations::database_checks`]. A change while that task is pending replaces it
    /// with one that still checks against the database, after
    /// [`DebounceDurations::diagnostics`]: the checks run once the user stops typing.
    pub(crate) fn schedule_diagnostics(
        self: &Arc<Self>,
        url: ls_types::Uri,
        database_checks: DatabaseChecks,
    ) {
        // Cancel any pending task for this URL, and keep its checks against the database.
        let pending = self.diagnostic_debounce.lock().remove(&url);
        let pending_checks = pending.map(|pending| {
            pending.handle.abort();
            pending.database_checks
        });
        let delay = match database_checks {
            DatabaseChecks::Run => self.debounce.database_checks,
            DatabaseChecks::Reuse => self.debounce.diagnostics,
        };
        let database_checks = match pending_checks {
            Some(DatabaseChecks::Run) => DatabaseChecks::Run,
            _ => database_checks,
        };

        let session = Arc::clone(self);
        let url_clone = url.clone();
        // Aborting the task drops the job with it.
        let job = self.activity.job();
        let join_handle = tokio::spawn(async move {
            let _job = job;
            tokio::time::sleep(delay).await;
            session.activity.pause(AwaitPoint::Debounce).await;
            // Remove our own entry so stale handles don't accumulate.
            session.diagnostic_debounce.lock().remove(&url_clone);
            if let Err(err) = session.update_diagnostics(url_clone, database_checks).await {
                error!("Failed to update diagnostics: {}", err);
            }
        });

        self.diagnostic_debounce.lock().insert(
            url,
            PendingDiagnostics {
                handle: join_handle.abort_handle(),
                database_checks,
            },
        );
    }

    /// Cancels any pending debounced diagnostic task for `url`.
    ///
    /// Called from `did_close` to ensure no diagnostics are published after
    /// the document has been closed.
    pub(crate) fn cancel_pending_diagnostics(&self, url: &ls_types::Uri) {
        if let Some(pending) = self.diagnostic_debounce.lock().remove(url) {
            pending.handle.abort();
        }
    }

    /// Updates diagnostics for every [`Document`] in this [`Session`], and asks the client to
    /// request inlay hints and semantic tokens again.
    pub(crate) async fn update_all_diagnostics(&self) {
        // Everything is computed again. A run that still finds the database unreachable records
        // that again.
        self.checked_without_database
            .store(false, Ordering::Relaxed);
        self.activity.pause(AwaitPoint::Refresh).await;
        let mut futures: FuturesUnordered<_> = self
            .documents
            .read()
            .keys()
            .map(|url| self.update_diagnostics(url.clone(), DatabaseChecks::Run))
            .collect();

        while let Some(result) = futures.next().await {
            if let Err(e) = result {
                error!("Error while updating diagnostics: {}", e);
            }
        }

        // Whatever invalidated the diagnostics of every document may have changed the inlay
        // hints and semantic tokens too.
        self.refresh_editor_features();
    }

    /// Get a [`Document`] matching the provided [`ls_types::Uri`]
    ///
    /// If document does not exist, result is [WorkspaceError::NotFound]
    pub(crate) fn document(&self, url: &ls_types::Uri) -> Result<Arc<Document>, Error> {
        self.documents
            .read()
            .get(url)
            .cloned()
            .ok_or_else(|| WorkspaceError::not_found().with_file_path(url.to_string()))
    }

    /// Set the [`Document`] for the provided [`ls_types::Uri`]
    ///
    /// Used by [`handlers::text_document] to synchronize documents with the client.
    pub(crate) fn insert_document(&self, url: ls_types::Uri, document: Document) {
        self.documents.write().insert(url, Arc::new(document));
    }

    /// Holds off requests from taking a document or checking it while the caller changes it in
    /// the workspace and in the session, see [`Session::document_snapshot`].
    pub(crate) async fn write_document(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.document_writes.write().await
    }

    /// The open document at `url`, whose text the workspace has until a didOpen, didChange or
    /// didClose writes it. Each of them changes the document in the workspace and in the session
    /// under [`Session::write_document`], so if [`Session::is_current_snapshot`] finds the
    /// document current after a read of the workspace, the read was of the document's text.
    pub(crate) async fn document_snapshot(&self, url: &ls_types::Uri) -> Option<Arc<Document>> {
        let _writes = self.document_writes.read().await;
        self.document(url).ok()
    }

    /// Whether `doc` of [`Session::document_snapshot`] is still the open document at `url`.
    pub(crate) async fn is_current_snapshot(
        &self,
        url: &ls_types::Uri,
        doc: &Arc<Document>,
    ) -> bool {
        let _writes = self.document_writes.read().await;
        self.is_current_document(url, doc)
    }

    /// Whether `doc` is still the open document at `url`, so that a result computed for it is
    /// up to date. Every open and change of the document stores another one, also when the
    /// document is closed and opened again with the same version. The caller holds `doc`, so no
    /// other document can have its address.
    pub(crate) fn is_current_document(&self, url: &ls_types::Uri, doc: &Arc<Document>) -> bool {
        self.documents
            .read()
            .get(url)
            .is_some_and(|current| Arc::ptr_eq(current, doc))
    }

    pub(crate) fn file_path(&self, url: &ls_types::Uri) -> Result<PgLSPath> {
        Ok(PgLSPath::new(document_path(url)))
    }

    /// True if the client supports dynamic registration of "workspace/didChangeConfiguration" requests
    pub(crate) fn can_register_did_change_configuration(&self) -> bool {
        self.initialize_params
            .get()
            .and_then(|c| c.client_capabilities.workspace.as_ref())
            .and_then(|c| c.did_change_configuration)
            .and_then(|c| c.dynamic_registration)
            == Some(true)
    }

    /// Get the current workspace folders
    pub(crate) fn get_workspace_folders(&self) -> Option<Vec<PathBuf>> {
        self.workspace_folders.read().clone()
    }

    /// Applies a change of the workspace folders. The caller reloads the configuration.
    pub(crate) fn change_workspace_folders(&self, added: Vec<PathBuf>, removed: &[PathBuf]) {
        let mut folders = self.workspace_folders.write();
        // A client without workspace folders at the start used the root URI.
        let folders = folders.get_or_insert_with(|| self.base_path().into_iter().collect());
        folders.retain(|folder| !removed.contains(folder));
        for folder in added {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }

    /// The project that the file at `path` belongs to: the one of the deepest workspace folder
    /// that contains it, which the workspace looks up. A file outside every workspace folder
    /// belongs to a project without a folder, which has the default settings, so that it never
    /// gets the settings (and the database) of an unrelated folder. Without workspace folders or a
    /// root, or with a configuration file chosen by the user, the only project applies to every
    /// file. Before the configuration is loaded, the key of no project, for which the workspace
    /// only reports what needs no settings.
    pub(crate) fn project_key(&self, path: &Path) -> ProjectKey {
        match self.workspace.find_project(FindProjectParams {
            path: PgLSPath::new(path),
        }) {
            Ok(Some(key)) => return key,
            Ok(None) => {}
            Err(error) => error!(
                "Failed to find the project of {}: {}",
                path.display(),
                error
            ),
        }
        let projects = self.projects.read();
        let Some((_, only_project)) = projects.last() else {
            return ProjectKey::default();
        };
        if self.config_path.is_some()
            || (self.get_workspace_folders().is_none() && self.base_path().is_none())
        {
            return *only_project;
        }
        *self.folderless_project.get_or_init(|| {
            self.workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .unwrap_or_else(|error| {
                    error!("Failed to register the project without a folder: {}", error);
                    ProjectKey::default()
                })
        })
    }

    /// Returns the base path of the workspace on the filesystem if it has one
    pub(crate) fn base_path(&self) -> Option<PathBuf> {
        let initialize_params = self.initialize_params.get()?;

        let root_uri = initialize_params.root_uri.as_ref()?;
        match root_uri.to_file_path() {
            Some(base_path) => Some(base_path.into_owned()),
            None => {
                error!(
                    "The Workspace root URI {root_uri:?} could not be parsed as a filesystem path"
                );
                None
            }
        }
    }

    /// Returns a reference to the client capabilities for this session
    pub(crate) fn client_capabilities(&self) -> Option<&ClientCapabilities> {
        self.initialize_params
            .get()
            .map(|params| &params.client_capabilities)
    }

    /// This function attempts to read the `postgres-language-server.jsonc` configuration file of
    /// every workspace folder, or of the root URI, and update the settings of its project
    /// accordingly. The configuration files below a folder apply to the files below them.
    #[tracing::instrument(level = "trace", skip(self))]
    async fn load_workspace_settings(self: &Arc<Self>) {
        let roots = if let Some(config_path) = &self.config_path {
            // Providing a custom configuration path will not allow to support workspaces
            vec![ConfigurationPathHint::FromUser(config_path.clone())]
        } else if let Some(folders) = self.get_workspace_folders() {
            info!("Detected workspace folder.");
            folders
                .into_iter()
                .map(ConfigurationPathHint::FromWorkspace)
                .collect()
        } else {
            vec![match self.base_path() {
                None => ConfigurationPathHint::default(),
                Some(path) => ConfigurationPathHint::FromLsp(path),
            }]
        };

        self.set_configuration_status(ConfigurationStatus::Loading);
        self.activity.pause(AwaitPoint::ConfigurationReload).await;
        let previous_files = std::mem::take(&mut *self.configuration_files.write());
        let mut status = ConfigurationStatus::Loaded;
        let mut projects = Vec::new();
        for root in roots {
            let (project, project_status) = self.load_project(root).await;
            projects.extend(project);
            if !matches!(project_status, ConfigurationStatus::Loaded) {
                status = project_status;
            }
        }

        // Unregister the projects of the workspace folders that were removed.
        let previous = std::mem::take(&mut *self.projects.write());
        for (folder, _) in previous {
            if !projects.iter().any(|(project, _)| project == &folder) {
                self.root_files.write().remove(&folder);
                let result =
                    self.workspace
                        .unregister_project_folder(UnregisterProjectFolderParams {
                            path: PgLSPath::new(&folder),
                        });
                if let Err(error) = result {
                    error!("Failed to unregister the project folder: {}", error);
                }
            }
        }

        projects.sort_by_key(|(folder, _)| std::cmp::Reverse(folder.components().count()));
        *self.projects.write() = projects;
        if !matches!(status, ConfigurationStatus::Loaded) {
            // A broken file can't tell what it extends, so keep watching what it did before.
            self.configuration_files.write().extend(previous_files);
        }
        self.set_configuration_status(status);
    }

    /// Loads the configuration of a project and its nested configuration files. Returns the folder
    /// and the key of the project, unless it could not be registered.
    async fn load_project(
        self: &Arc<Self>,
        base_path: ConfigurationPathHint,
    ) -> (Option<(PathBuf, ProjectKey)>, ConfigurationStatus) {
        // The configuration files below a workspace root apply to their directories. With a
        // configuration file chosen by the user, that file applies to everything.
        let root = match &base_path {
            ConfigurationPathHint::FromWorkspace(path) | ConfigurationPathHint::FromLsp(path) => {
                Some(path.clone())
            }
            ConfigurationPathHint::FromUser(_) | ConfigurationPathHint::None => None,
        };

        let layers = self.layers();
        let project = match configure_project(
            &*self.workspace,
            &self.fs,
            ConfigureProjectParams {
                hint: base_path,
                layers: &layers,
                vcs: VcsIntegration::Enabled,
            },
        ) {
            Ok(project) => project,
            Err(error) => {
                error!("Failed to register the project folder: {}", error);
                self.client.log_message(MessageType::ERROR, &error).await;
                return (None, ConfigurationStatus::Error);
            }
        };
        let ConfiguredProject {
            project_key,
            folder,
            configuration_files,
            notices,
            result,
        } = project;
        self.configuration_files.write().extend(configuration_files);
        for notice in notices {
            self.show_configuration_notice(notice).await;
        }
        let root_files = match result {
            Ok(applied) => Arc::new(applied.files),
            Err(error) => {
                error!("Couldn't load the configuration file, reason:\n {}", error);
                self.client.log_message(MessageType::ERROR, &error).await;
                // A project keeps its settings while its configuration is broken, and a new one
                // has the defaults. Either way its files never fall back to the settings of
                // another folder, which could point at another database.
                return (Some((folder, project_key)), ConfigurationStatus::Error);
            }
        };
        self.root_files
            .write()
            .insert(folder.clone(), Arc::clone(&root_files));
        let project = Some((folder, project_key));

        let status = match root {
            Some(root) => {
                self.load_nested_configuration_files(project_key, root, root_files, layers)
                    .await
            }
            None => ConfigurationStatus::Loaded,
        };
        (project, status)
    }

    /// The layers of the session that are laid over each configuration file: the environment and
    /// the client overrides.
    fn layers(&self) -> ConfigurationLayers {
        ConfigurationLayers {
            environment: self.environment.clone(),
            overrides: self.client_overrides.read().clone(),
        }
    }

    /// Tells the user about a configuration, each deprecation only once per session.
    async fn show_configuration_notice(&self, notice: ConfigurationNotice) {
        match notice {
            ConfigurationNotice::UserConfiguration {
                file_path,
                directory,
            } => {
                self.client
                    .log_message(
                        MessageType::INFO,
                        format!(
                            "Using the user configuration at {} for {}, which has no \
                             configuration file.",
                            file_path.display(),
                            directory.display()
                        ),
                    )
                    .await;
            }
            ConfigurationNotice::DeprecatedFileName(_) => {
                if !self
                    .notified_deprecated_config
                    .swap(true, Ordering::Relaxed)
                {
                    self.client
                        .show_message(
                            MessageType::WARNING,
                            "You are using the deprecated config filename 'postgrestools.jsonc'. \
                             Please rename it to 'postgres-language-server.jsonc'. \
                             Support for the old filename will be removed in a future version.",
                        )
                        .await;
                }
            }
            ConfigurationNotice::DeprecatedSettings(deprecations) => {
                if !self
                    .notified_deprecated_settings
                    .swap(true, Ordering::Relaxed)
                {
                    self.client
                        .show_message(
                            MessageType::WARNING,
                            format!(
                                "Your configuration uses deprecated settings:\n{}",
                                deprecations.join("\n")
                            ),
                        )
                        .await;
                }
            }
            ConfigurationNotice::InvalidConnectionString(error) => {
                self.client
                    .show_message(
                        MessageType::WARNING,
                        format!("{error} Database features are disabled."),
                    )
                    .await;
            }
            ConfigurationNotice::InvalidSettings(problems) => {
                self.client
                    .show_message(MessageType::WARNING, problems.join("\n"))
                    .await;
            }
        }
    }

    /// Applies every configuration file below `root` to the project, with the same layers as the
    /// root configuration, except that the environment only fills in the connection options a
    /// file doesn't set. The folders that `root_files` ignores are not searched.
    async fn load_nested_configuration_files(
        self: &Arc<Self>,
        project_key: ProjectKey,
        root: PathBuf,
        root_files: Arc<FilesSettings>,
        layers: ConfigurationLayers,
    ) -> ConfigurationStatus {
        // Walking a large folder takes a while, so keep it off the async runtime.
        let session = Arc::clone(self);
        let result = self
            .spawn_blocking(move || {
                apply_nested_configurations(
                    &*session.workspace,
                    &session.fs,
                    project_key,
                    NestedConfigurationSearch {
                        root_files: Some(root_files),
                        ..NestedConfigurationSearch::new(root)
                    },
                    &layers,
                )
            })
            .await;
        let nested = match result {
            Ok(Ok(nested)) => nested,
            Ok(Err(error)) => {
                error!("Failed to apply the nested configuration files: {}", error);
                self.client.log_message(MessageType::ERROR, &error).await;
                return ConfigurationStatus::Error;
            }
            Err(error) => {
                error!("Failed to look for nested configuration files: {}", error);
                return ConfigurationStatus::Error;
            }
        };

        if let Some(incomplete) = nested.incomplete {
            warn!("{incomplete}");
            self.client
                .log_message(MessageType::WARNING, incomplete.to_string())
                .await;
        }
        let mut status = ConfigurationStatus::Loaded;
        for NestedConfiguration {
            directory,
            result,
            extended_files,
        } in nested.configurations
        {
            self.configuration_files.write().extend(extended_files);
            match result {
                Ok(()) => info!("Loaded the nested configuration in {}", directory.display()),
                Err(error) => {
                    error!(
                        "Couldn't load the configuration file in {}, reason:\n {}",
                        directory.display(),
                        error
                    );
                    self.client.log_message(MessageType::ERROR, &error).await;
                    status = ConfigurationStatus::Error;
                }
            }
        }
        status
    }

    /// Replaces the sticky client configuration override layer and applies it. `None` clears it.
    ///
    /// Storing the layer, reloading the workspace settings and refreshing the diagnostics of all
    /// open documents happen as one transition under `configuration_transition`, so that two
    /// concurrent calls cannot interleave.
    pub(crate) async fn set_client_overrides(
        self: &Arc<Self>,
        overrides: Option<PartialConfiguration>,
    ) -> ConfigurationStatus {
        let _transition = self.configuration_transition.lock().await;
        #[cfg(test)]
        let _running = self.enter_transition();
        *self.client_overrides.write() = overrides;
        // Everything from here on is synchronous work behind `.await`s that complete immediately, so
        // a transition only ever suspends when something makes the server wait. Yielding here in
        // tests turns that into a reliable suspension point, which is what lets the test suite
        // observe whether two transitions can overlap.
        #[cfg(test)]
        tokio::task::yield_now().await;
        self.load_workspace_settings().await;
        self.update_all_diagnostics().await;
        self.configuration_status()
    }

    /// Whether a client override layer is currently set.
    #[cfg(test)]
    pub(crate) fn has_client_overrides(&self) -> bool {
        self.client_overrides.read().is_some()
    }

    /// Reloads the configuration from disk, re-applying the sticky layers.
    ///
    /// Diagnostics are left alone: the callers decide whether the reload should refresh them.
    pub(crate) async fn reload_workspace_settings(self: &Arc<Self>) -> ConfigurationStatus {
        let _transition = self.configuration_transition.lock().await;
        #[cfg(test)]
        let _running = self.enter_transition();
        self.load_workspace_settings().await;
        self.configuration_status()
    }

    #[cfg(test)]
    fn enter_transition(&self) -> RunningTransition<'_> {
        use std::sync::atomic::AtomicUsize;

        let running = self.running_transitions.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_running_transitions
            .fetch_max(running, Ordering::Relaxed);
        RunningTransition {
            running: &self.running_transitions as &AtomicUsize,
        }
    }

    /// The highest number of configuration transitions that ran at the same time.
    #[cfg(test)]
    pub(crate) fn max_concurrent_transitions(&self) -> usize {
        self.max_running_transitions.load(Ordering::Relaxed)
    }

    /// Broadcast a shutdown signal to all active connections
    pub(crate) fn broadcast_shutdown(&self) {
        self.cancellation.notify_one();
    }

    /// Retrieves information regarding the configuration status
    #[expect(
        clippy::unwrap_used,
        reason = "only `set_configuration_status` writes the value, from a `ConfigurationStatus`"
    )]
    pub(crate) fn configuration_status(&self) -> ConfigurationStatus {
        self.configuration_status
            .load(Ordering::Relaxed)
            .try_into()
            .unwrap()
    }

    /// Updates the status of the configuration
    fn set_configuration_status(&self, status: ConfigurationStatus) {
        self.notified_broken_configuration
            .store(false, Ordering::Relaxed);
        self.configuration_status
            .store(status as u8, Ordering::Relaxed);
    }

    fn notified_broken_configuration(&self) -> bool {
        self.notified_broken_configuration.load(Ordering::Relaxed)
    }
    fn set_notified_broken_configuration(&self) {
        self.notified_broken_configuration
            .store(true, Ordering::Relaxed);
    }

    pub(crate) fn position_encoding(&self) -> PositionEncoding {
        self.client_capabilities().map_or(
            PositionEncoding::Wide(WideEncoding::Utf16),
            negotiated_encoding,
        )
    }
}

/// A path as a glob pattern that matches only it: with `/` as the separator, and the characters
/// that globs treat specially in brackets.
fn escape_glob(path: &Path) -> String {
    let mut pattern = String::new();
    for character in path.to_string_lossy().chars() {
        match character {
            '\\' if cfg!(windows) => pattern.push('/'),
            '*' | '?' | '[' | '{' | '}' => {
                pattern.push('[');
                pattern.push(character);
                pattern.push(']');
            }
            _ => pattern.push(character),
        }
    }
    pattern
}

/// Tracks one running configuration transition for [`Session::max_concurrent_transitions`].
#[cfg(test)]
pub(crate) struct RunningTransition<'a> {
    running: &'a std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl Drop for RunningTransition<'_> {
    fn drop(&mut self) {
        self.running.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The path of the workspace document for `url`.
///
/// Only `file:` URIs are files. Documents of other schemes, like `untitled:` buffers, the `git:`
/// side of a diff, or the cells of a notebook, are keyed by their whole URI. Their URI path is
/// often the path of a file, or the same for every cell of a notebook. The workspace keys
/// documents by path, so they would otherwise share the document of that file, and closing them
/// would close it.
fn document_path(url: &ls_types::Uri) -> PathBuf {
    if !url.scheme().as_str().eq_ignore_ascii_case("file") {
        return PathBuf::from(url.as_str());
    }
    match url.to_file_path() {
        Some(path) => path.into_owned(),
        // If we can't create a path, it's probably because the file doesn't exist.
        // It can be a newly created file that it's not on disk
        None => PathBuf::from(url.path().as_str()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::str::FromStr;

    use tower_lsp_server::ls_types::Uri;

    use super::document_path;

    fn path(uri: &str) -> std::path::PathBuf {
        document_path(&Uri::from_str(uri).expect("a valid URI"))
    }

    #[test]
    fn file_uris_are_decoded_into_paths() {
        let expected = if cfg!(windows) {
            Path::new("c:/Users/a/My Project/café.sql")
        } else {
            Path::new("/c:/Users/a/My Project/café.sql")
        };
        assert_eq!(
            path("file:///c%3A/Users/a/My%20Project/caf%C3%A9.sql"),
            expected
        );
    }

    #[test]
    fn other_schemes_get_paths_of_their_own() {
        let file = path("file:///workspace/a.sql");
        let git = path("git:/workspace/a.sql?%7B%22ref%22%3A%22HEAD%22%7D");
        assert_ne!(git, file);
        assert_eq!(
            git,
            Path::new("git:/workspace/a.sql?%7B%22ref%22%3A%22HEAD%22%7D")
        );
        assert_ne!(
            path("vscode-notebook-cell:/workspace/nb.ipynb#W0sZmlsZQ%3D%3D"),
            path("vscode-notebook-cell:/workspace/nb.ipynb#W1sZmlsZQ%3D%3D"),
        );
        // Not a relative path with its first character stripped on Windows.
        assert_eq!(
            path("untitled:Untitled-1"),
            Path::new("untitled:Untitled-1")
        );
    }
}
