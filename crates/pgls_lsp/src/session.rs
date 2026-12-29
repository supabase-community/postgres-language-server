use crate::activity::{Activity, Job};
use crate::adapters::negotiated_encoding;
use crate::documents::Document;
use crate::file_stamps::{FILES_MAX, FileStamps};
use crate::session_state::{Analyse, Effect, Event, Found, SessionState, Write};
use crate::utils::apply_document_changes;
use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::{ConfigurationPathHint, PartialConfiguration};
use pgls_fs::{ConfigName, FileSystem, PgLSPath};
use pgls_line_index::{PositionEncoding, WideEncoding};
use pgls_workspace::DynRef;
use pgls_workspace::configuration::{
    ConfigurationLayers, ConfigurationNotice, ConfigureProjectParams, ConfiguredProject,
    NestedConfiguration, NestedConfigurationSearch, VcsIntegration, apply_nested_configurations,
    configure_project, is_searched_for_configuration,
};
use pgls_workspace::settings::FilesSettings;
use pgls_workspace::workspace::maintenance::{DatabaseId, Driver};
use pgls_workspace::workspace::{
    CloseFileParams, FindProjectParams, GetFileContentParams, ProjectKey,
    RegisterProjectFolderParams, UnregisterProjectFolderParams,
};
use pgls_workspace::{Workspace, WorkspaceError};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::OnceCell;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tower_lsp_server::ls_types::Uri;
use tower_lsp_server::ls_types::{self, ClientCapabilities};
use tower_lsp_server::ls_types::{
    DidChangeWatchedFilesRegistrationOptions, FileSystemWatcher, GlobPattern, OneOf,
    RelativePattern, WatchKind,
};
use tower_lsp_server::ls_types::{MessageType, Registration};
use tower_lsp_server::ls_types::{Unregistration, WorkspaceFolder};
use tracing::{debug, error, info, warn};

/// The most rejected logins that the user is told about until they ask to try again. A project has
/// a handful of databases; past this, the messages would only be noise.
const NOTIFIED_REJECTED_LOGINS_MAX: usize = 32;

/// How long the server waits before it reacts to a burst of events. The defaults suit editors;
/// tests set them short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebounceDurations {
    /// The shortest debounce of `textDocument/didChange` diagnostics.
    ///
    /// After each change of a document the server waits before it analyses it: twice as long as
    /// the last analysis of the document took, at least this and at most
    /// [`DebounceDurations::diagnostics_max`]. A change within the wait starts it again, so only
    /// the last text of a burst is analysed, unless the burst lasts longer than
    /// `DIAGNOSTICS_WAIT_MAX`.
    pub diagnostics_min: Duration,
    /// The longest debounce of `textDocument/didChange` diagnostics, also the one of a document
    /// that wasn't analysed yet. See [`DebounceDurations::diagnostics_min`].
    pub diagnostics_max: Duration,
    /// How long the server waits after a configuration file changed before it reloads the
    /// configuration, so that a burst of changes causes one reload.
    pub configuration_reload: Duration,
}

impl Default for DebounceDurations {
    fn default() -> Self {
        Self {
            diagnostics_min: Duration::from_millis(50),
            diagnostics_max: Duration::from_millis(300),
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

    /// Whether the user was told about deprecated settings in the configuration.
    notified_deprecated_settings: AtomicBool,

    /// The rejected logins that the user was told about, at most
    /// [`NOTIFIED_REJECTED_LOGINS_MAX`], until they ask to try again.
    notified_rejected_logins: Mutex<FxHashSet<String>>,

    /// File system to read files inside the workspace
    pub(crate) fs: DynRef<'static, dyn FileSystem>,

    /// Sends to the task that owns the [`SessionState`], see [`Session::send`].
    core: mpsc::UnboundedSender<(CoreMessage, Job)>,
    /// The receiver of `core`, until the task starts.
    core_receiver: Mutex<Option<mpsc::UnboundedReceiver<(CoreMessage, Job)>>>,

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

    /// Those of the configuration that is being loaded. Until the load is done, the files of the
    /// last one count too: a change of one of them, which the load may have read before, needs
    /// another load.
    loading_configuration_files: parking_lot::Mutex<FxHashSet<PathBuf>>,

    /// Whether a reload for changed configuration files is scheduled and hasn't started yet.
    reload_scheduled: AtomicBool,

    /// The configuration files when they were looked at last, if the client can't watch files, see
    /// [`Session::check_configuration_files`]. `None` until the configuration was loaded.
    file_stamps: Mutex<Option<FileStamps>>,

    /// The folders of the documents opened or saved since the last check of the configuration
    /// files started. A check is scheduled or waits exactly while there is one.
    unchecked_folders: Mutex<FxHashSet<PathBuf>>,

    /// Whether the client sent a change of a watched file, so that it watches them although it
    /// can't register watchers, e.g. because the user configured them in the editor.
    client_watches_files: AtomicBool,

    /// Serialises a whole configuration transition: storing the layer, reloading the settings and
    /// refreshing the diagnostics of all open documents.
    ///
    /// Two transitions really can run at the same time — the server runs on a multi-threaded
    /// runtime and tower-lsp handles several messages concurrently — and a burst of client
    /// requests would otherwise run one full reload and one type check pass per message. That an
    /// older transition's diagnostics never replace a newer one's holds either way: only the
    /// current run of a document publishes, see [`SessionState`].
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

    /// How long the debounces wait.
    debounce: DebounceDurations,

    /// The work in flight, which tests wait for.
    pub(crate) activity: Activity,
}

/// The editor features that the client can be asked to request again.
pub(crate) struct RefreshSupport {
    pub(crate) inlay_hints: bool,
    pub(crate) semantic_tokens: bool,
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
        let (core, core_receiver) = mpsc::unbounded_channel();
        Self {
            key,
            client,
            initialize_params: OnceCell::default(),
            workspace,
            configuration_status: AtomicU8::new(ConfigurationStatus::Missing as u8),
            core,
            core_receiver: Mutex::new(Some(core_receiver)),
            fs,
            cancellation,
            config_path: None,
            notified_broken_configuration: AtomicBool::new(false),
            notified_deprecated_settings: AtomicBool::new(false),
            notified_rejected_logins: Mutex::default(),
            environment,
            client_overrides: RwLock::default(),
            workspace_folders: RwLock::default(),
            projects: RwLock::default(),
            folderless_project: OnceLock::new(),
            root_files: parking_lot::RwLock::default(),
            configuration_files: parking_lot::RwLock::default(),
            loading_configuration_files: parking_lot::Mutex::default(),
            reload_scheduled: AtomicBool::new(false),
            file_stamps: Mutex::default(),
            unchecked_folders: Mutex::default(),
            client_watches_files: AtomicBool::new(false),
            configuration_transition: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            running_transitions: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            max_running_transitions: std::sync::atomic::AtomicUsize::new(0),
            debounce,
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

        let files = self.single_configuration_files();
        watchers.extend(files.iter().filter_map(|file| {
            let file_name = file.file_name()?.to_str()?;
            Some(watcher(file.parent()?, &escape_glob(Path::new(file_name))))
        }));
        watchers
    }

    /// The files the configuration comes from besides those in the workspace folders: the loaded
    /// ones and those they extend, the explicit configuration file and the user configuration.
    fn single_configuration_files(&self) -> Vec<PathBuf> {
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
        files
    }

    /// Whether the client tells the server about changed files.
    fn client_watches_files(&self) -> bool {
        self.client_watches_files.load(Ordering::Relaxed)
            || self
                .client_capabilities()
                .and_then(|capabilities| capabilities.workspace.as_ref())
                .and_then(|workspace| workspace.did_change_watched_files)
                .and_then(|watched_files| watched_files.dynamic_registration)
                == Some(true)
    }

    /// The client sent a change of a watched file.
    pub(crate) fn set_client_watches_files(&self) {
        self.client_watches_files.store(true, Ordering::Relaxed);
    }

    /// Reloads the configuration if one of its files changed, for a client that can't watch
    /// files, after it opened or saved the document `uri`: also the configuration file itself, if
    /// the client sends those. The configuration files in the folders above the document are
    /// looked for too, so a new one is found.
    ///
    /// It returns at once. The files are looked at on the blocking thread pool, by one check at a
    /// time, and another one waits at most: on a slow network file system, a burst of saves costs
    /// two checks.
    pub(crate) fn check_configuration_files(self: &Arc<Self>, uri: &Uri) {
        if self.client_watches_files() {
            return;
        }
        let path = document_path(uri);
        let Some(folder) = path.parent() else {
            return;
        };
        {
            let mut folders = self.unchecked_folders.lock();
            let scheduled = !folders.is_empty();
            if folders.len() < FILES_MAX {
                folders.insert(folder.to_path_buf());
            } else {
                debug!(
                    "not looking for configuration files above {}: {FILES_MAX} folders wait",
                    folder.display()
                );
            }
            if scheduled {
                return;
            }
        }
        let session = Arc::clone(self);
        self.spawn(async move {
            // The files of a load in progress are remembered at its end.
            let _transition = session.configuration_transition.lock().await;
            let folders = std::mem::take(&mut *session.unchecked_folders.lock());
            let checked = Arc::clone(&session);
            let changed =
                session.spawn_blocking(move || checked.has_changed_configuration_files(&folders));
            if changed.await.unwrap_or(false) {
                session.schedule_configuration_reload();
            }
        });
    }

    /// Whether a configuration file changed since the last check: one of the
    /// [`Self::single_configuration_files`], a nested one that was loaded, or one in or above
    /// `folders`, up to their workspace folder. Takes a `stat` per file.
    fn has_changed_configuration_files(&self, folders: &FxHashSet<PathBuf>) -> bool {
        let single = self.single_configuration_files();
        let mut candidates = single.clone();
        // A configuration file chosen by the user applies to everything.
        if self.config_path.is_none() {
            let projects = self.projects.read();
            for folder in folders {
                let Some((project, _)) = projects
                    .iter()
                    .find(|(project, _)| folder.starts_with(project))
                else {
                    continue;
                };
                candidates.extend(
                    folder
                        .ancestors()
                        .take_while(|ancestor| ancestor.starts_with(project))
                        .flat_map(configuration_files_in),
                );
            }
        }
        // Only a check takes it for long, and those run one at a time.
        let changed = match self.file_stamps.lock().as_mut() {
            Some(stamps) => stamps.changed(candidates),
            None => return false,
        };
        changed
            .iter()
            .any(|path| single.contains(path) || self.is_configuration_change(path))
    }

    /// Remembers the configuration files after a load, `nested` besides the
    /// [`Self::single_configuration_files`], for [`Self::check_configuration_files`].
    fn remember_configuration_files(&self, nested: impl Iterator<Item = PathBuf>) {
        if !self.client_watches_files() {
            let files = self.single_configuration_files().into_iter().chain(nested);
            self.file_stamps
                .lock()
                .get_or_insert_default()
                .remember(files);
        }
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
            session.send(Event::Refresh.into());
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

    /// Sends `message` to the task that owns the [`SessionState`], and starts the task with the
    /// first message. The task handles the messages in the order they are sent.
    ///
    /// It doesn't wait, so that nothing can come between: the handlers of the client's messages
    /// start in the order the messages arrive ([`crate::server::InOrder`]) and send theirs before
    /// they wait for anything. See [`EVENTS_QUEUED_MAX`] for what limits the queue.
    pub(crate) fn send(self: &Arc<Self>, message: CoreMessage) {
        if let Some(receiver) = self.core_receiver.lock().take() {
            let (session, pending) = (Arc::downgrade(self), Arc::new(AtomicBool::new(false)));
            let is_pending = Arc::clone(&pending);
            // One message for all changes until the task handles it, which limits the queue.
            let on_change = move || {
                if let Some(session) = session.upgrade()
                    && !is_pending.swap(true, Ordering::AcqRel)
                {
                    session.send_from_work(CoreMessage::Databases);
                }
            };
            let driver = Arc::clone(&self.workspace).maintenance(Box::new(on_change));
            // The client's messages come after `initialize`, which negotiates the encoding.
            let core = CoreTask {
                driver,
                pending,
                interest: Vec::new(),
                poll_at: None,
                state: SessionState::new(self.debounce, self.position_encoding()),
                start: tokio::time::Instant::now(),
                timer: None,
            };
            tokio::spawn(core.run(Arc::downgrade(self), receiver));
        }
        self.send_from_work(message);
    }

    /// Like [`Self::send`], for work that only runs once the task started. It doesn't start it, so
    /// it can be called outside of the runtime.
    fn send_from_work(&self, message: CoreMessage) {
        if self.core.send((message, self.activity.job())).is_err() {
            error!("the task of the session's documents stopped");
        }
    }

    /// Sends `message`, a notification of the client about `uri`, and waits until the task handled
    /// it, which limits the queue, see [`EVENTS_QUEUED_MAX`].
    pub(crate) async fn handle(self: &Arc<Self>, message: CoreMessage, uri: &Uri) {
        self.send(message);
        self.snapshot(uri).await;
    }

    /// The current state of the document `uri`, if it is open, after every message sent before.
    pub(crate) async fn snapshot(self: &Arc<Self>, uri: &Uri) -> Option<Document> {
        let (reply, answer) = oneshot::channel();
        self.send(CoreMessage::Snapshot {
            uri: uri.clone(),
            reply,
        });
        answer.await.ok().flatten()
    }

    /// Applies `write`, the `pgls/open_file`, `pgls/change_file` or `pgls/close_file` of the file
    /// at `path`, between the messages sent before and after it. A document that the client has
    /// open is only written by the steps of the [`SessionState`], so the write fails while one is
    /// open at `path`.
    pub(crate) async fn write_file<R: Send + 'static>(
        self: &Arc<Self>,
        path: PgLSPath,
        write: impl FnOnce(&dyn Workspace) -> Result<R, WorkspaceError> + Send + 'static,
    ) -> Result<R, WorkspaceError> {
        let (reply, answer) = oneshot::channel();
        let write: FileWrite = Box::new(move |workspace| {
            let _ = reply.send(workspace.and_then(write));
        });
        self.send(CoreMessage::Write { path, write });
        answer
            .await
            .unwrap_or_else(|_| Err(WorkspaceError::runtime("the write of the file panicked")))
    }

    /// Makes the change of the workspace's documents of a step of the [`SessionState`], and
    /// returns the generation of the text the workspace has after it. A write that fails, e.g.
    /// panics, closes the file, so that no read works on a text that the session's line index
    /// isn't of.
    fn write_document(&self, write: Write) -> Option<u64> {
        let uri = write.uri().clone();
        let path = PgLSPath::new(document_path(&uri));
        let project_key = self.project_key(&path);
        let written = std::panic::catch_unwind(AssertUnwindSafe(|| {
            write.apply(&*self.workspace, project_key)
        }));
        match written {
            Ok(Ok(generation)) => generation,
            failed => {
                error!("Failed to update the document {}: {failed:?}", uri.as_str());
                let close = CloseFileParams { project_key, path };
                let _ =
                    std::panic::catch_unwind(AssertUnwindSafe(|| self.workspace.close_file(close)));
                None
            }
        }
    }

    /// The text of `uri` after `changes`, made from the workspace's text.
    fn changed_text(
        &self,
        uri: &Uri,
        changes: Vec<ls_types::TextDocumentContentChangeEvent>,
    ) -> Option<String> {
        let path = PgLSPath::new(document_path(uri));
        let params = GetFileContentParams {
            project_key: self.project_key(&path),
            path,
            generation: None,
        };
        match self.workspace.get_file_content(params) {
            Ok(text) => Some(apply_document_changes(
                self.position_encoding(),
                text,
                changes,
            )),
            Err(err) => {
                error!("Failed to change {}: {err}", uri.as_str());
                None
            }
        }
    }

    /// Does a diagnostics run of the [`SessionState`] on the blocking thread pool, and reports
    /// its result back.
    async fn analyse(self: Arc<Self>, analyse: Analyse) {
        if self.configuration_status().is_error() && !self.notified_broken_configuration() {
            self.set_notified_broken_configuration();
            self.client
                    .show_message(MessageType::WARNING, "The configuration file has errors. PgLSP will report only parsing errors until the configuration is fixed.")
                    .await;
        }
        let (slot, run) = (analyse.slot, analyse.run);
        let session = Arc::clone(&self);
        let found = self
            .spawn_blocking(move || {
                let project_key = session.project_key(&document_path(&analyse.uri));
                analyse.execute(&*session.workspace, project_key)
            })
            .await
            .unwrap_or_else(|err| {
                error!("A diagnostics run failed: {err}");
                Found::default()
            });
        let analysed = Event::Analysed { slot, run, found };
        self.send(analysed.into());
    }

    /// Sends the diagnostics of `uri` to the client.
    async fn publish(
        self: Arc<Self>,
        uri: Uri,
        version: Option<i32>,
        diagnostics: Vec<ls_types::Diagnostic>,
    ) {
        self.client
            .publish_diagnostics(uri, diagnostics, version)
            .await;
        self.activity.diagnostics_published();
        self.send(Event::Sent.into());
    }

    /// Tells the user once that a login was rejected, although each poll of the databases reports it.
    async fn show_rejected_login(&self, message: String) {
        {
            let mut notified = self.notified_rejected_logins.lock();
            if notified.contains(&message) {
                return;
            }
            if notified.len() >= NOTIFIED_REJECTED_LOGINS_MAX {
                debug!("not showing more than {NOTIFIED_REJECTED_LOGINS_MAX} rejected logins");
                return;
            }
            notified.insert(message.clone());
        }
        self.client
            .show_message(MessageType::WARNING, message)
            .await;
    }

    /// Shows the reason again if the login that the user asked for is rejected too.
    pub(crate) fn forget_rejected_logins(&self) {
        self.notified_rejected_logins.lock().clear();
    }

    /// Runs `work` on the runtime, as a job of [`Activity`].
    pub(crate) fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        let job = self.activity.job();
        tokio::spawn(async move {
            let _job = job;
            work.await;
        })
    }

    /// Runs `work` on tokio's blocking thread pool, so that the runtime keeps handling messages
    /// meanwhile, and returns its result or the panic it raised.
    pub(crate) fn spawn_blocking<F, R>(&self, work: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let job = self.activity.job();
        tokio::task::spawn_blocking(move || {
            let _job = job;
            work()
        })
    }

    /// Which editor features the client can be asked to request again.
    pub(crate) fn refresh_support(&self) -> RefreshSupport {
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
        RefreshSupport {
            inlay_hints,
            semantic_tokens,
        }
    }

    /// Whether the hints or tokens of `doc` at `path` are answered later, because their schema isn't
    /// loaded: the client is asked to request them again once it is, if it `can_refresh` them. Only
    /// until the first complete diagnostics. After a change of the schema they would disappear and
    /// come back.
    pub(crate) fn answers_later(
        &self,
        doc: &Document,
        project_key: ProjectKey,
        path: &PgLSPath,
        can_refresh: bool,
    ) -> bool {
        can_refresh && !doc.is_complete && !self.workspace.is_schema_ready(project_key, path)
    }

    /// Asks the client to request inlay hints and semantic tokens again, if it supports that.
    /// Called whenever their results may have changed without an edit: the configuration was
    /// reloaded, the schema changed, or the database became reachable.
    pub(crate) fn refresh_editor_features(&self) {
        let RefreshSupport {
            inlay_hints,
            semantic_tokens,
        } = self.refresh_support();
        if !inlay_hints && !semantic_tokens {
            return;
        }
        // The client answers these requests asynchronously, so don't wait for it.
        let client = self.client.clone();
        self.spawn(async move {
            if inlay_hints && let Err(err) = client.inlay_hint_refresh().await {
                error!("Failed to refresh inlay hints: {err}");
            }
            if semantic_tokens && let Err(err) = client.semantic_tokens_refresh().await {
                error!("Failed to refresh semantic tokens: {err}");
            }
        });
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
    /// only reports what needs no settings. An empty list of workspace folders has nothing to load.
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
        let folders = self.get_workspace_folders();
        let has_no_folders = folders.as_ref().is_some_and(Vec::is_empty);
        let only_project = self.projects.read().last().map(|(_, project)| *project);
        match only_project {
            Some(project)
                if self.config_path.is_some()
                    || (folders.is_none() && self.base_path().is_none()) =>
            {
                return project;
            }
            None if self.config_path.is_some() || !has_no_folders => return ProjectKey::default(),
            _ => {}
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
        self.loading_configuration_files.lock().clear();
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
        let loaded_files = std::mem::take(&mut *self.loading_configuration_files.lock());
        // A broken file can't tell what it extends, so keep watching what it did before.
        if matches!(status, ConfigurationStatus::Loaded) {
            *self.configuration_files.write() = loaded_files;
        }
        self.remember_configuration_files(std::iter::empty());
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
        self.add_configuration_files(configuration_files);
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

    /// Adds files that the configuration being loaded consists of, also while it is loading.
    fn add_configuration_files(&self, files: impl IntoIterator<Item = PathBuf>) {
        let files: Vec<PathBuf> = files.into_iter().collect();
        self.configuration_files
            .write()
            .extend(files.iter().cloned());
        self.loading_configuration_files.lock().extend(files);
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
        self.remember_configuration_files(
            nested
                .configurations
                .iter()
                .flat_map(|nested| configuration_files_in(&nested.directory)),
        );
        let mut status = ConfigurationStatus::Loaded;
        for NestedConfiguration {
            directory,
            result,
            extended_files,
        } in nested.configurations
        {
            self.add_configuration_files(extended_files);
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
        self.send(Event::Refresh.into());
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

/// The most messages that wait for the task of the [`SessionState`], see [`Session::send`].
///
/// The sender can't wait for a place, so what limits the queue is who sends. A handler of a client's
/// message sends at most two and is done once the task handled them ([`Session::handle`]), and
/// tower-lsp stops reading at 100 handlers that wait for a place among those that run
/// ([`crate::server::MESSAGES_CONCURRENT_MAX`]). That's about 270. A run and a publish send one
/// each when they are done, and the databases have at most one. More than this means that a sender doesn't wait, and is logged.
pub(crate) const EVENTS_QUEUED_MAX: usize = 512;

/// A message to the task that owns the [`SessionState`].
pub(crate) enum CoreMessage {
    Event(Event),
    /// A `didChange`, whose new text the task makes from the workspace's, which only it changes.
    Change {
        uri: Uri,
        version: i32,
        changes: Vec<ls_types::TextDocumentContentChangeEvent>,
    },
    Snapshot {
        uri: Uri,
        reply: oneshot::Sender<Option<Document>>,
    },
    /// A `pgls/open_file`, `pgls/change_file` or `pgls/close_file` of the file at `path`, which
    /// the task applies unless a document at `path` is open, see [`Session::write_file`].
    Write {
        path: PgLSPath,
        write: FileWrite,
    },
    /// The state of a database may have changed.
    Databases,
}

/// The call of a `pgls/*` method that writes a file, see [`CoreMessage::Write`]. It gets the
/// workspace, or the error that refuses the write, and answers the request itself.
type FileWrite = Box<dyn FnOnce(Result<&dyn Workspace, WorkspaceError>) + Send>;

impl From<Event> for CoreMessage {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

/// The task that owns the [`SessionState`]: it steps it with each message and at each deadline,
/// and does the effects.
struct CoreTask {
    state: SessionState,
    /// When the session started, which the state's times count from.
    start: tokio::time::Instant,
    /// Held while a deadline is pending, so that tests wait for its run.
    timer: Option<Job>,
    /// Tells the state of the databases, and which work is due on them.
    driver: Option<Box<dyn Driver>>,
    /// Whether a [`CoreMessage::Databases`] is queued.
    pending: Arc<AtomicBool>,
    /// The databases of the open documents, as `driver` knows them.
    interest: Vec<DatabaseId>,
    /// When to poll `driver` again, also if nothing changes.
    poll_at: Option<tokio::time::Instant>,
}

impl CoreTask {
    /// Handles the messages of `receiver` until the session is dropped. It holds the session only
    /// while it handles a message, as the session holds the sender.
    async fn run(
        mut self,
        session: Weak<Session>,
        mut receiver: mpsc::UnboundedReceiver<(CoreMessage, Job)>,
    ) {
        let mut effects = Vec::new();
        loop {
            let deadline = self.next_deadline();
            let received = match deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, receiver.recv()).await,
                None => Ok(receiver.recv().await),
            };
            let queued = receiver.len();
            debug_assert!(queued <= EVENTS_QUEUED_MAX, "{queued} messages are queued");
            if queued > EVENTS_QUEUED_MAX {
                error!("{queued} messages wait for the session, more than {EVENTS_QUEUED_MAX}");
            }
            let (message, _job) = match received {
                Ok(Some((message, job))) => (message, Some(job)),
                Ok(None) => return,
                // The deadline's job ends with its step.
                Err(_) if self.poll_at == deadline => (CoreMessage::Databases, self.timer.take()),
                Err(_) => (Event::Timer.into(), self.timer.take()),
            };
            let Some(session) = session.upgrade() else {
                return;
            };
            // A panic loses the effects of the message, and may leave the state inconsistent,
            // but the session goes on.
            let handled = std::panic::catch_unwind(AssertUnwindSafe(|| {
                self.handle(&session, message, &mut effects);
            }));
            if handled.is_err() {
                error!("The session's documents panicked while handling a message");
            }
            effects.clear();
            if self.next_deadline().is_none() {
                self.timer = None;
            } else if self.timer.is_none() {
                self.timer = Some(session.activity.job());
            }
        }
    }

    /// When the next debounced run or the next retry of a database is due.
    fn next_deadline(&self) -> Option<tokio::time::Instant> {
        let run = self.state.next_deadline().map(|at| self.start + at);
        run.into_iter().chain(self.poll_at).min()
    }

    fn handle(&mut self, session: &Arc<Session>, message: CoreMessage, effects: &mut Vec<Effect>) {
        let event = match message {
            CoreMessage::Event(event) => event,
            CoreMessage::Change {
                uri,
                version,
                changes,
            } => {
                let Some(text) = session.changed_text(&uri, changes) else {
                    return;
                };
                Event::DidChange { uri, version, text }
            }
            CoreMessage::Snapshot { uri, reply } => {
                let _ = reply.send(self.state.snapshot(&uri));
                return;
            }
            CoreMessage::Write { path, write } => {
                if self.state.has_open(&path) {
                    write(Err(WorkspaceError::protected_file(path.to_string_lossy())));
                } else {
                    write(Ok(&*session.workspace));
                }
                return;
            }
            CoreMessage::Databases => {
                // Before the poll, so that a change after it sends another message.
                self.pending.store(false, Ordering::Release);
                let Some(event) = self.poll(session) else {
                    return;
                };
                event
            }
        };
        self.step(session, event, effects);
        // A run told of a database that no other document uses, or the last one closed.
        let databases = self.state.databases();
        if databases != self.interest {
            if let Some(driver) = &mut self.driver {
                driver.set_interest(&databases);
            }
            self.interest = databases;
            if let Some(event) = self.poll(session) {
                self.step(session, event, effects);
            }
        }
    }

    /// Asks the workspace for the state of the databases, and starts the work that is due.
    fn poll(&mut self, session: &Arc<Session>) -> Option<Event> {
        let plan = self.driver.as_ref()?.poll();
        self.poll_at = plan
            .wake_after
            .map(|wait| tokio::time::Instant::now() + wait);
        for job in plan.jobs {
            session.spawn_blocking(move || job.run());
        }
        for message in plan.rejected_logins {
            let shown = Arc::clone(session);
            session.spawn(async move { shown.show_rejected_login(message).await });
        }
        Some(Event::Schemas(plan.schemas))
    }

    fn step(&mut self, session: &Arc<Session>, event: Event, effects: &mut Vec<Effect>) {
        let write = |write| session.write_document(write);
        self.state.step(self.start.elapsed(), event, write, effects);
        for effect in effects.drain(..) {
            // Each effect on its own, so that one that panics doesn't lose the others.
            let applied =
                std::panic::catch_unwind(AssertUnwindSafe(|| self.apply(session, effect)));
            if applied.is_err() {
                error!("The session's documents panicked while applying an effect");
            }
        }
    }

    /// Starts an effect.
    fn apply(&mut self, session: &Arc<Session>, effect: Effect) {
        match effect {
            Effect::Analyse(analyse) => {
                session.spawn(Arc::clone(session).analyse(analyse));
            }
            Effect::Send {
                uri,
                version,
                diagnostics,
            } => {
                session.spawn(Arc::clone(session).publish(uri, version, diagnostics));
            }
            Effect::Recheck(database) => {
                if let Some(driver) = &self.driver {
                    driver.recheck(database);
                }
            }
            Effect::RefreshEditorFeatures => session.refresh_editor_features(),
        }
    }
}

/// The paths of the configuration files that `folder` can have.
fn configuration_files_in(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    ConfigName::file_names()
        .map(|name| folder.join(name))
        .into_iter()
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
pub(crate) fn document_path(url: &ls_types::Uri) -> PathBuf {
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
