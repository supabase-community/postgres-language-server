use std::{cell::Cell, panic::RefUnwindSafe, path::Path, sync::Arc, time::Duration};
#[cfg(feature = "db")]
use std::{collections::HashSet, path::PathBuf, time::Instant};

#[cfg(feature = "db")]
use crate::diagnostics::DatabaseConnectionError;
#[cfg(feature = "db")]
use crate::features::code_actions::execute_statement::{
    execution,
    running::{RUNNING_STATEMENTS_MAX, RunningStatements},
};
#[cfg(feature = "db")]
use analyser::AnalyserVisitorBuilder;
use analysis::AnalysisRequest;
#[cfg(feature = "db")]
use catalogs::{CatalogError, CatalogStatus, LoadId};
#[cfg(feature = "db")]
use database::Database;
use document::Document;
use document_cache::{CacheBudget, CacheKey, ResolvedStatement};
pub use document_cache::{DOCUMENT_CACHE_ENTRIES_MAX, DocumentCacheStats};
use parking_lot::Mutex;
#[cfg(feature = "db")]
use parking_lot::{Condvar, MutexGuard};
#[cfg(feature = "db")]
use pgls_analyse::{AnalysisFilter, RuleCategories, RuleFilter};
use pgls_catalog::CatalogBase;

use pgls_analyser::FileKind;
use pgls_catalog::Snapshot;
use pgls_configuration::inlay_hints::ParameterNameHints;
use pgls_diagnostics::{
    Diagnostic, DiagnosticExt, Error, Severity, serde::Diagnostic as SDiagnostic,
};
use pgls_fs::{ConfigName, PgLSPath};
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace_macros::ignored_path;
use tracing::{debug, info};

use crate::{
    WorkspaceError,
    features::{
        code_actions::{
            self, CodeAction, CodeActionsParams, CodeActionsResult, ExecuteStatementParams,
            ExecuteStatementResult, FixFileParams, FixFileResult,
        },
        completions::{CompletionsResult, GetCompletionsParams, get_statement_for_completions},
        diagnostics::{
            CheckDatabaseConnectionParams, CheckDatabaseConnectionResult, PullDiagnosticsResult,
            PullFileDiagnosticsParams,
        },
        format::{PullFileFormattingParams, PullFormattingResult},
        goto_definition::{GoToDefinitionParams, GoToDefinitionResult},
        inlay_hints::{InlayHint, PullInlayHintsParams, PullInlayHintsResult},
        on_hover::{OnHoverParams, OnHoverResult},
        references::{FindReferencesParams, FindReferencesResult},
        semantic_tokens::{PullSemanticTokensParams, PullSemanticTokensResult, SemanticToken},
    },
    settings::{FormatterSettings, SchemaFiles, Settings, WorkspaceSettings},
};

use super::{
    ChangeFileResult, FindProjectParams, GetFileContentParams, InvalidateSnapshotParams,
    IsPathIgnoredParams, OpenFileParams, OpenFileResult, ProjectKey, RegisterProjectFolderParams,
    ServerInfo, UnregisterProjectFolderParams, UpdateNestedSettingsParams,
    UpdateNestedSettingsResult, UpdateSettingsParams, Workspace,
};

pub use statement_identifier::StatementId;

mod acquisition;
pub(crate) mod analyser;
mod analysis;
#[cfg(feature = "db")]
mod backoff;
#[cfg(feature = "db")]
pub use backoff::BackoffDurations;
#[cfg(feature = "db")]
mod connection_key;
#[cfg(feature = "db")]
use crate::features::diagnostics::CONNECTION_CHECK_PATHS_MAX;
#[cfg(feature = "db")]
use crate::settings::DatabaseSettings;
#[cfg(feature = "db")]
use connection_key::ConnectionKey;
mod catalogs;
#[cfg(feature = "db")]
mod database;
#[cfg(feature = "db")]
pub(crate) use database::DatabasePools;
pub(crate) mod document;
mod document_cache;
#[cfg(all(test, feature = "db"))]
mod explore;
mod formatting;
#[cfg(feature = "db")]
mod maintenance;
#[cfg(feature = "db")]
mod pgpass;
#[cfg(feature = "db")]
mod refusal;
#[cfg(feature = "db")]
mod relation_sizes;
#[cfg(feature = "db")]
mod runtime;
#[cfg(debug_assertions)]
mod self_check;
#[cfg(all(feature = "db", feature = "testing"))]
pub mod simulated;
mod sql_function;
mod state;
mod statement_identifier;
mod walk;

use acquisition::Acquisition;
use state::{Effect, Event, FileSnapshot, WorkspaceState};

/// How often a formatting request starts again because the document or its settings changed while it
/// ran. The configuration is loaded a few times at most in a row, so more means that something
/// keeps changing it.
const FORMATTING_RUNS_MAX: usize = 8;

/// How often the check of a file starts without the catalog and again because a load ended. More than
/// once means that the schema changes meanwhile; the last one finishes, and is outdated then.
const EARLY_ANALYSES_MAX: usize = 3;

/// How long a request waits for the catalog that another request loads, in connection timeouts
/// of its settings. A load's connections time out after one; its queries take a fraction of that
/// on a reachable database.
#[cfg(feature = "db")]
const CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX: u32 = 2;

/// How often a request that waits for another request's load checks whether it was cancelled. The
/// wait holds a thread, and a cancel can't wake it.
#[cfg(feature = "db")]
const CATALOG_WAIT_CANCEL_INTERVAL: Duration = Duration::from_millis(50);

/// How often one request loads the catalog, because the schema changed while it loaded. Statements
/// executed in the editor change it, so more means that something keeps changing it.
#[cfg(feature = "db")]
const CATALOG_LOADS_MAX: usize = 3;

pub struct WorkspaceServer {
    /// The settings, the open documents and the catalogs. Every change holds the lock for the
    /// whole change; requests take a [`FileSnapshot`] under it and work without it, so that an
    /// edit doesn't wait for them. The workspace is the shell around it: it steps what it learns
    /// into it, and does its [`Effect`]s.
    state: Mutex<WorkspaceState>,

    /// Notified whenever a catalog load returned, for the requests that wait for it.
    #[cfg(feature = "db")]
    catalog_loaded: Condvar,

    /// Woken whenever the state of a database may have changed.
    #[cfg(feature = "db")]
    clients: maintenance::Clients,

    /// The indexed database snapshots that catalogs start from, the most recently used last, see
    /// [`WorkspaceServer::catalog_base`].
    catalog_bases: Mutex<Vec<Arc<CatalogBase>>>,

    /// What the caches of the open documents keep together, see
    /// [`DOCUMENT_CACHE_ENTRIES_MAX`].
    document_caches: CacheBudget<PgLSPath>,

    /// The pools and the runtime of the database queries
    #[cfg(feature = "db")]
    database: Database,

    /// When the workspace started, see [`WorkspaceServer::now`].
    #[cfg(feature = "db")]
    started: Instant,

    /// The time a test set, which [`WorkspaceServer::now`] reads instead of the clock's, see
    /// [`WorkspaceServer::with_clock`].
    #[cfg(all(feature = "db", feature = "testing"))]
    clock: Option<Clock>,

    /// The statements that are being executed, to cancel them
    #[cfg(feature = "db")]
    running_statements: RunningStatements,

    /// The sizes of tables and schemas that hover looked up recently
    #[cfg(feature = "db")]
    relation_sizes: relation_sizes::RelationSizeCache,

    /// The statements that the editor walks visited, to test that they resume from
    /// checkpoints.
    #[cfg(test)]
    walked_statements: std::sync::atomic::AtomicUsize,

    /// The statements that the analyses visited, to test that they resume from checkpoints.
    #[cfg(test)]
    analysed_statements: std::sync::atomic::AtomicUsize,
}

/// The time of a [`WorkspaceServer::with_clock`], shared with the test that advances it.
#[cfg(all(feature = "db", feature = "testing"))]
#[derive(Clone, Debug, Default)]
pub struct Clock(Arc<Mutex<Duration>>);

#[cfg(all(feature = "db", feature = "testing"))]
impl Clock {
    /// The time since the workspace started.
    pub fn now(&self) -> Duration {
        *self.0.lock()
    }

    /// Lets `duration` pass.
    pub fn advance(&self, duration: Duration) {
        let mut now = self.0.lock();
        *now = now.saturating_add(duration);
    }
}

/// The `Workspace` object is long-lived, so we want it to be able to cross
/// unwind boundaries.
/// In return, we have to make sure operations on the workspace either do not
/// panic, of that panicking will not result in any broken invariant (it would
/// not result in any undefined behavior as catching an unwind is safe, but it
/// could lead too hard to debug issues)
impl RefUnwindSafe for WorkspaceServer {}

impl Default for WorkspaceServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Why the database of `db` can't be used until its backoff ends, and how to try again before.
/// `error` is what the server or the connection attempt returned, which never has the password.
#[cfg(feature = "db")]
fn unavailable_message(db: &DatabaseSettings, error: &DatabaseConnectionError) -> String {
    let database = format!("{}@{}:{}/{}", db.username, db.host, db.port, db.database);
    let reason = error.message();
    let retry = "run the command \"Invalidate Snapshot\" (`pgls.invalidateSnapshot`) to try again";
    if error.is_rejected_login() {
        format!(
            "The login to {database} was rejected: {reason}. Correct the password or the connection settings, then {retry}."
        )
    } else {
        format!("Could not connect to {database}: {reason}. Once the database is up, {retry}.")
    }
}

/// Tests wait for the caches that the workspace dropped in the background, so that the test
/// process doesn't exit while a thread frees them.
#[cfg(all(feature = "testing", not(target_family = "wasm")))]
impl Drop for WorkspaceServer {
    fn drop(&mut self) {
        document_cache::StaleEntries::join_drop_threads();
    }
}

impl WorkspaceServer {
    /// Create a new [Workspace]. Its database queries run on a runtime of its own, which it
    /// creates on first use.
    #[cfg(feature = "db")]
    pub fn new() -> Self {
        Self::with_backoff(BackoffDurations::default())
    }

    /// Create a new [Workspace] that waits `backoff` before it retries a database connection or
    /// snapshot that failed. Tests set it short.
    #[cfg(feature = "db")]
    pub fn with_backoff(backoff: BackoffDurations) -> Self {
        Self {
            state: Mutex::new(WorkspaceState::with_backoff(backoff)),
            catalog_loaded: Condvar::new(),
            clients: Default::default(),
            catalog_bases: Mutex::default(),
            document_caches: CacheBudget::new(DOCUMENT_CACHE_ENTRIES_MAX),
            database: Database::default(),
            started: Instant::now(),
            #[cfg(feature = "testing")]
            clock: None,
            running_statements: RunningStatements::default(),
            relation_sizes: Default::default(),
            #[cfg(test)]
            walked_statements: Default::default(),
            #[cfg(test)]
            analysed_statements: Default::default(),
        }
    }

    /// Create a new [Workspace] like [`Self::with_backoff`], whose time is that of `clock`: it
    /// only passes when the test advances it, so that backoffs and idle deadlines pass without
    /// waiting, at the times the test chooses.
    #[cfg(all(feature = "db", feature = "testing"))]
    pub fn with_clock(backoff: BackoffDurations, clock: Clock) -> Self {
        let mut workspace = Self::with_backoff(backoff);
        workspace.clock = Some(clock);
        workspace
    }

    /// Create a new [Workspace] like [`Self::with_clock`], with the backoffs and the clock of
    /// `database`, that talks to `database` instead of Postgres. It starts no thread: the
    /// database answers at once on the thread that asks.
    #[cfg(all(feature = "db", feature = "testing"))]
    pub fn simulated(database: Arc<simulated::SimulatedDatabase>) -> Self {
        let mut workspace = Self::with_clock(database.backoff(), database.clock().clone());
        workspace.database.simulated = Some(database);
        workspace
    }

    /// Create a new [Workspace] without database support
    #[cfg(not(feature = "db"))]
    pub fn new() -> Self {
        Self {
            state: Mutex::default(),
            catalog_bases: Mutex::default(),
            document_caches: CacheBudget::new(DOCUMENT_CACHE_ENTRIES_MAX),
            #[cfg(test)]
            walked_statements: Default::default(),
            #[cfg(test)]
            analysed_statements: Default::default(),
        }
    }

    /// The time since the workspace started. It's the only place the workspace reads the clock:
    /// once when a request comes in and once when a database operation returns, and the state
    /// takes it as an argument.
    #[cfg(feature = "db")]
    fn now(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(clock) = &self.clock {
            return clock.now();
        }
        self.started.elapsed()
    }

    /// Without a database, nothing in the workspace depends on the time.
    #[cfg(not(feature = "db"))]
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    /// The settings as they are now. The lock is only held to copy the `Arc`.
    fn settings(&self) -> Arc<WorkspaceSettings> {
        self.state.lock().settings()
    }

    /// What the caches of the open document at `path` hold, for tests of their memory.
    #[doc(hidden)]
    pub fn document_cache_stats(&self, path: &PgLSPath) -> Option<DocumentCacheStats> {
        let doc = self.state.lock().document(path);
        doc.map(|doc| doc.cache_stats())
    }

    /// The open document at `path`. The lock is only held to look it up.
    #[cfg(test)]
    fn document(&self, path: &PgLSPath) -> Result<Arc<Document>, WorkspaceError> {
        self.state
            .lock()
            .document(path)
            .ok_or_else(WorkspaceError::not_found)
    }

    /// What a request on the file at `path` works on, after the open document there got the
    /// current settings of `project_key` if it didn't have them, see [`WorkspaceState::refresh`].
    /// Both are taken under one lock, so the document has the settings of the snapshot.
    fn snapshot(&self, project_key: ProjectKey, path: &PgLSPath) -> FileSnapshot {
        let mut state = self.state.lock();
        let stale = state.refresh(project_key, path);
        let snapshot = state.snapshot(path);
        drop(state);
        if let Some(stale) = stale {
            stale.drop_in_background();
        }
        snapshot
    }

    /// Whether a request on `doc` should stop: the client cancelled it, or changed the document
    /// at `path` while it was running, so its result would be outdated.
    pub(super) fn should_stop<'a>(
        &'a self,
        path: &'a PgLSPath,
        doc: &'a Document,
    ) -> impl Fn() -> bool + 'a {
        move || crate::cancellation::is_cancelled() || self.is_outdated(path, doc)
    }

    /// Whether `doc` is no longer the content of the document at `path`, e.g. because the client
    /// changed it while a request was running.
    pub(super) fn is_outdated(&self, path: &PgLSPath, doc: &Document) -> bool {
        !self.state.lock().is_current(path, doc)
    }

    /// Records what the caches of the document at `path` keep after a request, and drops the
    /// caches of the least recently used other documents to stay within
    /// [`DOCUMENT_CACHE_ENTRIES_MAX`], off the thread of the request. The document of the request
    /// is never dropped, so a single file larger than the budget stays cached while it is used.
    fn charge_document_caches(&self, path: &PgLSPath, doc: &Document) {
        let evicted = self.document_caches.record(path, doc.cache().usage());
        if evicted.is_empty() {
            return;
        }
        let state = self.state.lock();
        let evicted: Vec<_> = evicted
            .into_iter()
            .filter_map(|evicted| Some((state.document(&evicted)?, evicted)))
            .collect();
        drop(state);
        for (doc, evicted) in evicted {
            tracing::debug!(
                "Dropping the caches of {} to keep at most {} cache entries",
                evicted.display(),
                self.document_caches.max()
            );
            doc.cache().clear().drop_in_background();
        }
    }

    /// The database snapshot of the database in `settings` for a request that came in at `now`,
    /// if it is reachable, or else the one of `db.schemaFile` or the one loaded from JSON.
    fn database_snapshot(&self, settings: &Settings, now: Duration) -> Option<Arc<Snapshot>> {
        self.request_catalog(Some(settings), now)
            .skipping_backoff()
            .ok()
            .flatten()
    }

    /// The catalog that a request at `now` with `settings` works with: the one of their database,
    /// which takes precedence, or else the one of their `db.schemaFile`. Without a database
    /// build, the one loaded from JSON takes precedence.
    fn request_catalog(&self, settings: Option<&Settings>, now: Duration) -> Acquisition {
        #[cfg(feature = "db")]
        let acquired = settings.map_or(Acquisition::Disabled, |settings| {
            self.acquire_catalog(&settings.db, now)
        });
        #[cfg(not(feature = "db"))]
        let acquired = {
            let _ = now;
            self.get_schema()
                .map_or(Acquisition::Disabled, Acquisition::Ready)
        };

        let schema_file = settings
            .and_then(|settings| settings.db.schema_file.as_ref())
            .map(|schema_file| Arc::clone(&schema_file.catalog));
        acquired.or_schema_file(schema_file)
    }

    /// Like [`Self::request_catalog`], but if the catalog isn't loaded, it doesn't wait for it, and
    /// returns true: a client then loads it, see [`super::maintenance`]. The `db.schemaFile` doesn't
    /// stand in meanwhile, since the database can refute what is found with it.
    fn request_early_catalog(&self, settings: &Settings, now: Duration) -> (Acquisition, bool) {
        #[cfg(feature = "db")]
        if self.answers_early(&settings.db, now) {
            return (Acquisition::Loading, true);
        }
        (self.request_catalog(Some(settings), now), false)
    }

    /// Whether a client answers at `now` without the catalog of the database of `settings`, because it
    /// isn't loaded. The client then loads it.
    #[cfg(feature = "db")]
    fn answers_early(&self, settings: &DatabaseSettings, now: Duration) -> bool {
        if !settings.enable_connection {
            return false;
        }
        let key = ConnectionKey::from(settings);
        let mut state = self.lock_state(now);
        // Under the same lock, so that no load ends in between.
        let is_early = matches!(state.catalog(&key, now), CatalogStatus::Loading)
            && state.catalogs_mut().answer_early(&key);
        drop(state);
        if is_early {
            self.clients.wake();
        }
        is_early
    }

    /// Steps `event` at `now` into the locked `state`, and does its effects, see [`Self::run`].
    #[cfg(feature = "db")]
    fn step(&self, state: &mut WorkspaceState, now: Duration, event: Event) -> Option<Effect> {
        let mut effects = Vec::new();
        state.step(now, event, &mut effects);
        self.run(effects)
    }

    #[cfg(not(feature = "db"))]
    fn step(&self, state: &mut WorkspaceState, now: Duration, event: Event) {
        let mut effects = Vec::new();
        state.step(now, event, &mut effects);
        self.run(effects);
    }

    /// Does the effects of a step while the state is still locked. A [`Effect::DropConnection`]
    /// closes the pools then, which doesn't wait for anything, so that no request takes the pools
    /// of a connection the state dropped. A [`Effect::LoadCatalog`] is returned, for the request
    /// that stepped it to do without the lock.
    #[cfg(feature = "db")]
    fn run(&self, effects: Vec<Effect>) -> Option<Effect> {
        let mut request = None;
        for effect in effects {
            match effect {
                Effect::DropConnection { key } => self.database.drop_connection(&key),
                Effect::ForgetPools { key } => self.database.forget_pools(&key),
                Effect::LoadCatalog { .. } => request = Some(effect),
            }
        }
        request
    }

    /// Without a database there are no effects.
    #[cfg(not(feature = "db"))]
    fn run(&self, effects: Vec<Effect>) {
        if let Some(effect) = effects.into_iter().next() {
            match effect {}
        }
    }

    /// Without a database there is no schema that changes on its own.
    #[cfg(not(feature = "db"))]
    fn schema_version(
        &self,
        _settings: &crate::settings::DatabaseSettings,
    ) -> Option<super::maintenance::SchemaVersion> {
        None
    }

    /// Locks the state, after stepping [`Event::Timer`] if one of its deadlines passed at `now`.
    /// There is no timer thread: the deadlines are checked when a request uses a database.
    #[cfg(feature = "db")]
    fn lock_state(&self, now: Duration) -> MutexGuard<'_, WorkspaceState> {
        let mut state = self.state.lock();
        if state
            .next_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.step(&mut state, now, Event::Timer);
        }
        state
    }

    /// The catalog of the database of `settings` for a request that came in at `now`. `None` if
    /// connections are disabled or the connection failed recently.
    #[cfg(feature = "db")]
    fn catalog(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
    ) -> Option<Result<Arc<Snapshot>, WorkspaceError>> {
        self.acquire_catalog(settings, now)
            .skipping_backoff()
            .transpose()
    }

    /// Gets the catalog of the database of `settings` for a request that came in at `now`, and
    /// loads it if needed.
    ///
    /// Only one request loads the catalog of a connection: the others wait for it, at most
    /// [`CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX`] connection timeouts, or until they are cancelled.
    /// A load that a schema change overtook is no answer: the request loads the catalog again, at
    /// most [`CATALOG_LOADS_MAX`] times.
    ///
    /// A request that has to do without the catalog is remembered: once the catalog is there, the
    /// schema has a new version, and the clients ask again.
    #[cfg(feature = "db")]
    fn acquire_catalog(&self, settings: &DatabaseSettings, now: Duration) -> Acquisition {
        let acquired = self.load_or_wait(settings, now);
        let is_missed = !matches!(acquired, Acquisition::Ready(_) | Acquisition::Disabled);
        // Nobody reads the answer of a cancelled request.
        if is_missed && !crate::cancellation::is_cancelled() {
            let key = ConnectionKey::from(settings);
            self.state.lock().catalogs_mut().missed(&key);
            self.clients.wake();
        }
        acquired
    }

    /// See [`Self::acquire_catalog`].
    #[cfg(feature = "db")]
    fn load_or_wait(&self, settings: &DatabaseSettings, now: Duration) -> Acquisition {
        if !settings.enable_connection {
            tracing::info!("Database connection disabled.");
            return Acquisition::Disabled;
        }
        let key = ConnectionKey::from(settings);
        let wait_max = settings
            .conn_timeout_secs
            .saturating_mul(CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX);
        // The waits are bounded on the clock, but decide nothing in the state.
        let mut waited = Duration::ZERO;
        let mut loads = 0;

        let mut state = self.lock_state(now);
        loop {
            let connect = Event::Connect {
                key: key.clone(),
                catalog: true,
            };
            let load = self.step(&mut state, now, connect);
            match state.catalog(&key, now) {
                CatalogStatus::Unavailable(error) => {
                    // A catalog that is loaded takes no connection, so one that failed since,
                    // e.g. for the size of a table that a hover shows, doesn't take it away. No
                    // backoff lasts until then.
                    if let CatalogStatus::Loaded(catalog) = state.catalog(&key, Duration::MAX) {
                        return Acquisition::Ready(catalog);
                    }
                    return Acquisition::BackedOff(error);
                }
                CatalogStatus::Loaded(catalog) => return Acquisition::Ready(catalog),
                CatalogStatus::Failed(error) => {
                    return Acquisition::Failed(WorkspaceError::DatabaseConnectionError(error));
                }
                CatalogStatus::Loading => {}
            }
            if let Some(Effect::LoadCatalog { key: loading, load }) = load {
                drop(state);
                if let Some(acquired) = self.load_catalog(settings, loading, load) {
                    return acquired;
                }
                loads += 1;
                if loads == CATALOG_LOADS_MAX {
                    tracing::warn!(
                        "The schema of {}:{}/{} changed during {CATALOG_LOADS_MAX} loads",
                        key.host,
                        key.port,
                        key.database
                    );
                    return Acquisition::Loading;
                }
                state = self.lock_state(now);
                continue;
            }

            // Another request loads it.
            if crate::cancellation::is_cancelled() {
                return Acquisition::Loading;
            }
            let remaining = wait_max.saturating_sub(waited);
            if remaining.is_zero() {
                tracing::warn!(
                    "Waited {wait_max:?} for another request to load the catalog of {}:{}/{}",
                    key.host,
                    key.port,
                    key.database
                );
                return Acquisition::Loading;
            }
            let waiting_since = Instant::now();
            self.catalog_loaded
                .wait_for(&mut state, remaining.min(CATALOG_WAIT_CANCEL_INTERVAL));
            waited = waited.saturating_add(waiting_since.elapsed());
        }
    }

    /// Does the [`Effect::LoadCatalog`] `load` that a request for the database of `settings`
    /// stepped, steps its result, and wakes the requests that wait for it. `None` if the schema may
    /// have changed since the load started: its queries may have read the one from before.
    #[cfg(feature = "db")]
    fn load_catalog(
        &self,
        settings: &DatabaseSettings,
        key: ConnectionKey,
        load: LoadId,
    ) -> Option<Acquisition> {
        let loaded = self.database.pools(settings).map(|pools| {
            // Only a client looks for changes, and the mark takes time.
            let with_mark = !self.clients.is_empty();
            pools.map(|pools| self.database.load_catalog(settings, &pools, with_mark))
        });
        #[cfg(feature = "testing")]
        let loaded = match &self.database.simulated {
            Some(simulated) => Ok(Some(simulated.load_catalog(settings))),
            None => loaded,
        };
        let loaded = match loaded {
            Ok(Some(loaded)) => Some(loaded),
            Ok(None) => None,
            Err(err) => Some(Err(err)),
        };
        let mut mark = None;
        let loaded = loaded.map(|loaded| {
            loaded.map(|(catalog, marked)| {
                mark = marked;
                catalog
            })
        });

        let result = match &loaded {
            Some(Ok(catalog)) => Ok(Arc::clone(catalog)),
            Some(Err(WorkspaceError::DatabaseConnectionError(error)))
                if !error.connection_failure =>
            {
                Err(CatalogError::Query(error.clone()))
            }
            _ => Err(CatalogError::Unavailable),
        };
        // A connection fails when its timeout ends, which can be after the first backoff, so the
        // backoffs start when the load returned.
        let now = self.now();
        let mut state = self.state.lock();
        let is_overtaken = state.is_overtaken(&key, load);
        self.step(
            &mut state,
            now,
            Event::CatalogLoaded {
                key: key.clone(),
                load,
                result,
            },
        );
        if let Some(Ok(catalog)) = &loaded {
            state.catalogs_mut().set_mark(&key, catalog, mark);
        }
        if let Some(loaded) = &loaded {
            self.record_result(&mut state, now, key, loaded);
        }
        drop(state);
        self.catalog_loaded.notify_all();
        self.clients.wake();
        match loaded {
            Some(Ok(_)) if is_overtaken => None,
            Some(Ok(catalog)) => Some(Acquisition::Ready(catalog)),
            Some(Err(error)) => Some(Acquisition::Failed(error)),
            None => Some(Acquisition::Disabled),
        }
    }

    /// Steps the result of an operation on the connection of `key` that returned at `now`: a connection failure holds back the next connection
    /// attempt, a success ends that.
    #[cfg(feature = "db")]
    fn record_result<T>(
        &self,
        state: &mut WorkspaceState,
        now: Duration,
        key: ConnectionKey,
        result: &Result<T, WorkspaceError>,
    ) {
        let result = match result {
            Ok(_) => Ok(()),
            Err(WorkspaceError::DatabaseConnectionError(error)) => Err(error.clone()),
            // Not a result of the database, e.g. the runtime didn't start.
            Err(_) => return,
        };
        self.step(state, now, Event::ConnectionResult { key, result });
    }

    /// Runs `operation` with the pools of the database in `settings` for a request that came in
    /// at `now`. `None` if connections are disabled or the connection failed recently.
    #[cfg(feature = "db")]
    fn with_pools<T>(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
        operation: impl FnOnce(&DatabasePools) -> Result<T, WorkspaceError>,
    ) -> Option<Result<T, WorkspaceError>> {
        self.with_connection(settings, now, || match self.database.pools(settings) {
            Ok(Some(pools)) => Some(operation(&pools)),
            Ok(None) => None,
            Err(err) => Some(Err(err)),
        })
    }

    /// Runs `operation` on the connection of the database in `settings` for a request that came
    /// in at `now`, and steps its result. `None` if connections are disabled, the connection
    /// failed recently, or `operation` has no result yet or didn't run.
    #[cfg(feature = "db")]
    fn with_connection<T>(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
        operation: impl FnOnce() -> Option<Result<T, WorkspaceError>>,
    ) -> Option<Result<T, WorkspaceError>> {
        if !settings.enable_connection {
            tracing::info!("Database connection disabled.");
            return None;
        }
        let key = ConnectionKey::from(settings);
        {
            let mut state = self.lock_state(now);
            let connect = Event::Connect {
                key: key.clone(),
                catalog: false,
            };
            self.step(&mut state, now, connect);
            if let CatalogStatus::Unavailable(_) = state.catalog(&key, now) {
                return None;
            }
        }

        let result = operation()?;
        // A connection fails when its timeout ends, which can be after the first backoff, so the
        // backoff starts when the operation returned.
        let returned_at = self.now();
        self.record_result(&mut self.state.lock(), returned_at, key, &result);
        Some(result)
    }

    /// What the caches of `doc` of `project_key` depend on besides its text, when the analysis
    /// starts from `snapshot`: the version of the settings it got with its snapshot.
    fn cache_key(
        &self,
        project_key: ProjectKey,
        doc: &Document,
        snapshot: Option<&Arc<Snapshot>>,
    ) -> CacheKey {
        CacheKey::new(
            doc.settings_version(),
            project_key,
            snapshot.map(|snapshot| self.catalog_base(snapshot)),
        )
    }

    /// Load schema from JSON string.
    /// This allows setting a database snapshot without a database connection.
    pub fn set_schema_json(&self, json: &str) -> Result<(), WorkspaceError> {
        let schema = Snapshot::from_json(json).map_err(|e| WorkspaceError::runtime(&e))?;
        let now = self.now();
        self.step(
            &mut self.state.lock(),
            now,
            Event::SchemaJson(Some(Arc::new(schema))),
        );
        Ok(())
    }

    /// Clear the schema.
    pub fn clear_schema(&self) {
        let now = self.now();
        self.step(&mut self.state.lock(), now, Event::SchemaJson(None));
    }

    /// Formats a file with `formatter`, whatever its own formatter settings are, their paths
    /// included. The settings don't change, so the open documents keep their caches, which
    /// [`Workspace::update_settings`] followed by [`Workspace::pull_file_formatting`] drops.
    #[ignored_path(project=params.project_key, path=&params.path)]
    pub fn format_file_with(
        &self,
        params: PullFileFormattingParams,
        formatter: &FormatterSettings,
    ) -> Result<PullFormattingResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let doc: &Document = snapshot.document(params.generation)?;
        let should_stop = self.should_stop(&params.path, doc);
        let result = formatting::format_document(
            doc,
            formatter,
            params.range,
            &params.path.as_path().display().to_string(),
            &should_stop,
        );
        self.charge_document_caches(&params.path, doc);
        Ok(result.unwrap_or_default())
    }

    /// Split raw SQL into byte ranges of individual statements.
    pub fn split_statements(&self, sql: &str) -> Vec<TextRange> {
        pgls_statement_splitter::split(sql).ranges
    }

    /// Get a clone of the current schema.
    pub fn get_schema(&self) -> Option<Arc<Snapshot>> {
        self.state.lock().schema_json()
    }

    /// Check whether a file is ignored by the settings of its project that apply to it
    fn is_ignored(&self, project_key: ProjectKey, path: &Path) -> bool {
        // Never ignore config files regardless `include`/`ignore`
        if self.is_config_file(path) {
            return false;
        }

        let settings = self.settings();
        let Some(settings) = settings.get_settings_for_path(project_key, path) else {
            return false;
        };

        // Apply top-level `include`/`ignore`
        settings.files.is_ignored(settings.path())
            || is_ignored_by_migration_settings(&settings, path)
    }

    /// See [`Workspace::pull_file_diagnostics`], and [`Workspace::pull_early_file_diagnostics`] with
    /// `may_be_early`.
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn file_diagnostics(
        &self,
        params: PullFileDiagnosticsParams,
        may_be_early: bool,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        let now = self.now();
        let snapshot = self.snapshot(params.project_key, &params.path);

        let settings = match snapshot.settings_for(params.project_key, params.path.as_path()) {
            Some(settings) => settings,
            None => {
                // return an empty result if no settings are available
                // we might want to return an error here in the future
                return Ok(PullDiagnosticsResult::default());
            }
        };

        let doc: &Document = snapshot.document(None)?;

        /*
         * The statements in the document might already have associated diagnostics,
         * e.g. if they contain syntax errors that surfaced while parsing/splitting the statements
         */
        let mut diagnostics: Vec<SDiagnostic> = doc.document_diagnostics().to_vec();
        let path = params.path.as_path().display().to_string();

        diagnostics.extend(
            doc.migration_script()
                .marker_diagnostics(doc.statement_ranges())
                .into_iter()
                .map(|diagnostic| SDiagnostic::new(Error::from(diagnostic).with_file_path(&path))),
        );
        if self.file_kind(&settings, &params.path) == FileKind::Migration {
            diagnostics.extend(
                doc.psql_diagnostics().into_iter().map(|diagnostic| {
                    SDiagnostic::new(Error::from(diagnostic).with_file_path(&path))
                }),
            );
        }

        let is_outdated = self.should_stop(&params.path, doc);
        let mut runs = 0;
        let mut waited = Duration::ZERO;
        let (schema, early, analysis) = loop {
            // Before the catalog is read, so that a change during the pull makes the result outdated.
            let schema = self.schema_version(&settings.db);
            let asked_at = self.now();
            let (acquired, early) = if may_be_early {
                self.request_early_catalog(&settings, now)
            } else {
                (self.request_catalog(Some(&settings), now), false)
            };
            waited = waited.saturating_add(self.now().saturating_sub(asked_at));
            runs += 1;
            // An early analysis of a large file takes longer than many loads. It starts again once the
            // catalog is there rather than being thrown away when it is done.
            let load_ended = Cell::new(false);
            let should_stop = || {
                if early && runs < EARLY_ANALYSES_MAX && self.schema_version(&settings.db) != schema
                {
                    load_ended.set(true);
                }
                load_ended.get() || is_outdated()
            };
            let request = AnalysisRequest {
                categories: params.categories,
                only: &params.only,
                skip: &params.skip,
                should_stop: &should_stop,
                now,
            };
            let analysis = self.analyse_document_with(
                params.project_key,
                &settings,
                &params.path,
                doc,
                acquired.skipping_backoff().ok().flatten(),
                &request,
            );
            match analysis {
                Some(analysis) => break (schema, early, analysis),
                None if load_ended.get() && !is_outdated() => {}
                // The document changed or the request was cancelled. The diagnostics would be
                // outdated anyway.
                None => return Ok(PullDiagnosticsResult::stopped()),
            }
        };

        let lint_diagnostics: Vec<SDiagnostic> = analysis
            .lint_diagnostics()
            .iter()
            // The others could show an error that disappears once the catalog is there.
            .filter(|diagnostic| !(early && diagnostic.needs_database()))
            .cloned()
            .map(Error::from)
            .map(|d| {
                let severity = d
                    .category()
                    .and_then(|category| settings.get_severity_from_rule_code(category))
                    .unwrap_or(Severity::Warning);

                let span = d.location().span;
                SDiagnostic::new(
                    d.with_file_path(path.clone())
                        .with_file_span(span)
                        .with_severity(severity),
                )
            })
            .collect();

        // Ignore a syntax error if we already have more specialized diagnostics for the same
        // statement. The spans are sorted
        // by their start, so that each syntax error only looks at the diagnostics that start in
        // it. The syntax errors are of different statements and don't overlap, so the ones added
        // below don't cover each other.
        let mut covering: Vec<TextRange> = diagnostics
            .iter()
            .filter_map(|d| d.location().span)
            .collect();
        covering.sort_unstable_by_key(|span| (span.start(), span.end()));
        for diagnostic in analysis.syntax_diagnostics() {
            // That a statement isn't checked is no less true with other diagnostics in it.
            let covered = !diagnostic.is_too_deep()
                && diagnostic.location().span.is_some_and(|syntax_span| {
                    let first = covering.partition_point(|span| span.start() < syntax_span.start());
                    covering
                        .get(first..)
                        .unwrap_or_default()
                        .iter()
                        .take_while(|span| span.start() <= syntax_span.end())
                        .any(|span| span.end() <= syntax_span.end())
                });
            if !covered {
                diagnostics.push(SDiagnostic::new(
                    diagnostic.clone().with_file_path(path.clone()),
                ));
            }
        }

        diagnostics.extend(lint_diagnostics);

        let suppressions = analysis.suppressions(doc);

        let disabled_suppression_errors =
            suppressions.get_disabled_diagnostic_suppressions_as_errors(analysis.disabled_rules());

        let mut unused_suppression_errors =
            suppressions.get_unused_suppressions_as_errors(&diagnostics);
        // An early analysis can't tell: what a suppression is for may need the catalog.
        unused_suppression_errors
            .retain(|error| !early && !analysis.is_skipped(error.span.start()));

        let suppression_errors: Vec<Error> = suppressions
            .diagnostics
            .iter()
            .chain(disabled_suppression_errors.iter())
            .chain(unused_suppression_errors.iter())
            .cloned()
            .map(Error::from)
            .collect::<Vec<pgls_diagnostics::Error>>();

        diagnostics.retain(|d| !suppressions.is_suppressed(d));
        diagnostics.extend(suppression_errors.into_iter().map(SDiagnostic::new));

        self.charge_document_caches(&params.path, doc);
        info!("Pulled {:?} diagnostic(s)", diagnostics.len());
        Ok(PullDiagnosticsResult {
            version: Some(doc.version()),
            without_database: settings.db.enable_connection && !analysis.with_database(),
            schema,
            early,
            waited,
            ..PullDiagnosticsResult::limited(diagnostics, params.max_diagnostics)
        })
    }

    /// The refactors offered at `position`: expanding a `*` into its columns. `settings` are the
    /// ones of the file.
    fn refactor_code_actions(
        &self,
        project_key: ProjectKey,
        path: &PgLSPath,
        settings: Option<&Settings>,
        doc: &Document,
        position: TextSize,
        now: Duration,
    ) -> Vec<CodeAction> {
        // Code actions are requested whenever the cursor moves, so don't resolve the file unless
        // the cursor is on a `*` of a select list.
        let content = doc.get_document_content();
        if !code_actions::expand_star::is_at_star(content, position) {
            return Vec::new();
        }

        let Some(snapshot) = self
            .request_catalog(settings, now)
            .skipping_backoff()
            .ok()
            .flatten()
        else {
            return Vec::new();
        };
        let request = self.editor_request(project_key, path, settings, snapshot, doc);
        self.references_at(&request, doc, position, |stmt, reference| {
            code_actions::expand_star::expand_star_action(reference, stmt, content)
        })
    }

    /// Check whether a file is a configuration file
    fn is_config_file(&self, path: &Path) -> bool {
        path.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|file_name| ConfigName::file_names().contains(&file_name))
    }
}

/// Check whether a file is a migration up to `migrations.after`. Both versions are read in the
/// format of the migration tool; an `after` that isn't one ignores nothing.
fn is_ignored_by_migration_settings(settings: &Settings, path: &Path) -> bool {
    settings
        .migrations
        .as_ref()
        .and_then(|migration_settings| {
            let migrations_dir = migration_settings.path.as_ref()?;
            let tool = migration_settings.tool;
            let after = tool.version(&migration_settings.after.as_ref()?.text())?;
            let version = tool.file(path, migrations_dir).version?;

            Some(version <= after)
        })
        .unwrap_or(false)
}

/// The filter for the enabled and the disabled `rules` of splinter or pglinter.
#[cfg(feature = "db")]
fn database_lint_filter<'a>(
    categories: RuleCategories,
    (enabled_rules, disabled_rules): &'a (Vec<RuleFilter<'static>>, Vec<RuleFilter<'static>>),
) -> AnalysisFilter<'a> {
    AnalysisFilter {
        categories,
        enabled_rules: Some(enabled_rules),
        disabled_rules,
    }
}

impl Workspace for WorkspaceServer {
    fn register_project_folder(
        &self,
        params: RegisterProjectFolderParams,
    ) -> Result<ProjectKey, WorkspaceError> {
        Ok(self
            .state
            .lock()
            .register_project(params.path.unwrap_or_default(), params.real_path))
    }

    fn find_project(
        &self,
        params: FindProjectParams,
    ) -> Result<Option<ProjectKey>, WorkspaceError> {
        Ok(self.settings().find_project(params.path.as_path()))
    }

    fn unregister_project_folder(
        &self,
        params: UnregisterProjectFolderParams,
    ) -> Result<(), WorkspaceError> {
        let mut effects = Vec::new();
        let mut state = self.state.lock();
        state.unregister_project(params.path.as_path(), &mut effects);
        self.run(effects);
        Ok(())
    }

    /// Update the root settings of a project
    #[tracing::instrument(level = "trace", skip(self), err)]
    fn update_settings(&self, params: UpdateSettingsParams) -> Result<(), WorkspaceError> {
        // Before taking the lock, which requests wait for.
        let schema_files =
            SchemaFiles::load([(&params.configuration, params.workspace_directory.as_deref())]);
        let mut effects = Vec::new();
        let mut state = self.state.lock();
        state.update_settings(params, &schema_files, &mut effects)?;
        self.run(effects);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self), err)]
    fn update_nested_settings(
        &self,
        params: UpdateNestedSettingsParams,
    ) -> Result<UpdateNestedSettingsResult, WorkspaceError> {
        // Before taking the lock, which requests wait for.
        let schema_files = SchemaFiles::load(
            params
                .nested
                .iter()
                .map(|entry| (&entry.configuration, Some(entry.directory.as_path()))),
        );
        let mut effects = Vec::new();
        let mut state = self.state.lock();
        let result = state.update_nested_settings(params, &schema_files, &mut effects)?;
        self.run(effects);
        Ok(result)
    }

    /// Add a new file to the workspace
    ///
    /// Also if the settings ignore the file, like [`Self::change_file`], [`Self::close_file`] and
    /// [`Self::get_file_content`]: they may stop ignoring it while it is open, and the text has
    /// to be the client's then. Only the requests that work on the text skip an ignored file.
    #[tracing::instrument(level = "info", skip_all, fields(path = params.path.as_path().as_os_str().to_str()), err)]
    fn open_file(&self, params: OpenFileParams) -> Result<OpenFileResult, WorkspaceError> {
        // The content is split without the lock, which every request waits for: O(content), as
        // long as the splitter takes on the file. A change of the settings in between makes
        // `open_read` read it again under the lock.
        let settings = self
            .state
            .lock()
            .document_settings(params.project_key, &params.path);
        let document = Document::read_content(settings, params.content, params.version);
        let (generation, replaced) =
            self.state
                .lock()
                .open_read(params.project_key, params.path.clone(), document);
        self.document_caches.remove(&params.path);
        drop(replaced);

        Ok(OpenFileResult {
            generation: Some(generation),
        })
    }

    /// Remove a file from the workspace
    fn close_file(&self, params: super::CloseFileParams) -> Result<(), WorkspaceError> {
        let closed = self.state.lock().close(&params.path);
        let Some(closed) = closed else {
            // Nothing works on an ignored file, so a client may close one that it didn't open.
            if self.is_ignored(params.project_key, &params.path) {
                return Ok(());
            }
            return Err(WorkspaceError::not_found());
        };
        self.document_caches.remove(&params.path);
        drop(closed);

        Ok(())
    }

    /// Change the content of an open file
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        version = params.version
    ), err)]
    fn change_file(
        &self,
        params: super::ChangeFileParams,
    ) -> Result<ChangeFileResult, WorkspaceError> {
        let (generation, stale) = self.state.lock().change(
            params.project_key,
            &params.path,
            params.content,
            params.version,
        );
        for stale in stale.into_iter().flatten() {
            stale.drop_in_background();
        }

        Ok(ChangeFileResult {
            generation: Some(generation),
        })
    }

    fn server_info(&self) -> Option<&ServerInfo> {
        None
    }

    #[cfg(feature = "db")]
    fn maintenance(
        self: Arc<Self>,
        on_change: super::maintenance::OnChange,
    ) -> Option<Box<dyn super::maintenance::Driver>> {
        Some(self.connect_client(on_change))
    }

    fn get_file_content(&self, params: GetFileContentParams) -> Result<String, WorkspaceError> {
        let snapshot = self.state.lock().snapshot(&params.path);
        let document = snapshot.document(params.generation)?;
        Ok(document.get_document_content().to_string())
    }

    fn is_path_ignored(&self, params: IsPathIgnoredParams) -> Result<bool, WorkspaceError> {
        Ok(self.is_ignored(params.project_key, params.pgls_path.as_path()))
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_code_actions(
        &self,
        params: CodeActionsParams,
    ) -> Result<CodeActionsResult, WorkspaceError> {
        let now = self.now();
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot.settings_for(params.project_key, params.path.as_path());

        let disabled_reason = match settings.as_deref() {
            Some(settings) => settings.db.statement_execution_disabled_reason(),
            None => Some("Statement execution not allowed against database.".into()),
        };

        let mut actions = Vec::new();
        if let Some(settings) = &settings {
            // Editors request code actions whenever the cursor moves. Without a rule selection,
            // this is the analysis that the diagnostics of the last edit cached.
            let should_stop = self.should_stop(&params.path, doc);
            if let Some(analysis) = self.analyse_document(
                params.project_key,
                settings,
                &params.path,
                doc,
                &AnalysisRequest::all(&params.only, &params.skip, &should_stop, now),
            ) {
                // Only the diagnostics at the cursor, before the suppressions look at them.
                let suppressions = analysis.suppressions(doc);
                actions.extend(code_actions::lint::lint_actions(
                    analysis
                        .lint_diagnostics()
                        .iter()
                        .filter(|diagnostic| {
                            diagnostic
                                .location()
                                .span
                                .is_some_and(|span| span.contains_inclusive(params.cursor_position))
                        })
                        .filter(|diagnostic| !suppressions.is_suppressed(*diagnostic)),
                    doc,
                    params.cursor_position,
                ));
            }
        }
        actions.extend(self.refactor_code_actions(
            params.project_key,
            &params.path,
            settings.as_deref(),
            doc,
            params.cursor_position,
            now,
        ));
        actions.extend(code_actions::execute_statement::execute_statement_actions(
            doc,
            params.cursor_position,
            disabled_reason,
        ));

        #[cfg(feature = "db")]
        let invalidate_disabled_reason = match settings {
            // Also during a backoff, which the command ends.
            Some(settings) if settings.db.enable_connection => None,
            _ => Some("No database connection available.".into()),
        };

        #[cfg(not(feature = "db"))]
        let invalidate_disabled_reason: Option<String> =
            Some("Database support not enabled.".into());

        actions.push(code_actions::snapshot::invalidate_snapshot_action(
            invalidate_disabled_reason,
        ));

        self.charge_document_caches(&params.path, doc);
        Ok(CodeActionsResult { actions })
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn fix_file(&self, params: FixFileParams) -> Result<Option<FixFileResult>, WorkspaceError> {
        let now = self.now();
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let code = document.get_document_content().to_string();

        let Some(settings) = snapshot.settings_for(params.project_key, params.path.as_path())
        else {
            return Ok(Some(FixFileResult {
                code,
                fixes_applied: 0,
                skipped_suggested_fixes: 0,
            }));
        };

        let result = code_actions::lint::fix_file(
            &params.path,
            document,
            code,
            params.fix_file_mode,
            |doc| {
                self.lint_diagnostics(
                    params.project_key,
                    &settings,
                    &params.path,
                    doc,
                    // Each pass works on a version of its own, the open document of the
                    // snapshot or a copy, which a change doesn't make outdated.
                    &AnalysisRequest::all(&params.only, &params.skip, &|| false, now),
                )
            },
        );
        // The first pass analysed the open document.
        self.charge_document_caches(&params.path, document);
        Ok(Some(result))
    }

    #[cfg(feature = "db")]
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn execute_statement(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<ExecuteStatementResult, WorkspaceError> {
        let now = self.now();
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(None)?;
        let doc: &Document = document;

        let stmt = doc.statement(&params.statement_id).map(|stmt| {
            let ast = doc.parse(&stmt).as_ref().clone();
            (stmt.range(), doc.sql(&stmt).to_owned(), ast)
        });
        // Finding the statement parsed it, or the statement it is embedded in.
        self.charge_document_caches(&params.path, doc);
        // The content is the analysed text, which is the statement as written outside of the
        // parts that the migration tool replaces. With such parts, neither is what it runs.
        let touches_placeholder = stmt
            .as_ref()
            .is_some_and(|(range, _, _)| doc.touches_placeholder(*range));
        // Files can change while the statement runs, so don't keep the version it is in.
        drop(snapshot);
        let Some((range, content, ast)) = stmt else {
            return Ok(ExecuteStatementResult {
                message: "Statement was not found in document.".into(),
                ..Default::default()
            });
        };

        let ast = match ast {
            Ok(ast) => ast,
            Err(error) => {
                let message = if error.is_too_deep() {
                    "Statement is nested too deeply for us to read, so it can't be executed from here."
                } else {
                    "Statement is invalid."
                };
                return Ok(ExecuteStatementResult {
                    message: message.into(),
                    ..Default::default()
                });
            }
        };

        if touches_placeholder {
            return Ok(ExecuteStatementResult {
                message: code_actions::execute_statement::PLACEHOLDER_EXECUTION_DISABLED.into(),
                ..Default::default()
            });
        }

        if let Some(message) = execution::refusal(&ast) {
            return Ok(ExecuteStatementResult {
                message,
                ..Default::default()
            });
        }

        let settings = self.settings();
        let no_connection = ExecuteStatementResult {
            message: "No database connection available.".into(),
            ..Default::default()
        };
        let Some(db) = settings
            .get_settings_for_path(params.project_key, params.path.as_path())
            .map(|settings| settings.db.clone())
        else {
            return Ok(no_connection);
        };
        // The settings can change while the statement runs.
        drop(settings);

        if let Some(reason) = db.statement_execution_disabled_reason() {
            return Ok(ExecuteStatementResult {
                message: reason,
                ..Default::default()
            });
        }

        let options = execution::ExecuteOptions {
            is_query: execution::is_query(&ast),
            timeout: db.statement_timeout,
        };
        let Some((_running, cancelled)) = self.running_statements.start(&params) else {
            return Ok(ExecuteStatementResult {
                message: format!(
                    "{RUNNING_STATEMENTS_MAX} statements are already running. Wait for one to finish, or cancel it."
                ),
                ..Default::default()
            });
        };

        #[cfg(feature = "testing")]
        let simulated = self.database.simulated.as_ref().map(|simulated| {
            self.with_connection(&db, now, || Some(simulated.execute(&db, &content)))
        });
        #[cfg(not(feature = "testing"))]
        let simulated = None;
        let result = simulated.unwrap_or_else(|| {
            self.with_pools(&db, now, |pools| {
                let statement_pools = pools.clone();
                self.database
                    .runtime
                    .run(async move {
                        execution::execute_statement(&statement_pools, &content, options, cancelled)
                            .await
                    })?
                    .map_err(WorkspaceError::from)
            })
        });

        let Some(result) = result else {
            let status = self.state.lock().catalog(&ConnectionKey::from(&db), now);
            return Ok(match status {
                CatalogStatus::Unavailable(error) => ExecuteStatementResult {
                    message: unavailable_message(&db, &error),
                    ..Default::default()
                },
                _ => no_connection,
            });
        };

        let mut result = result?;
        // Diagnostics, completions and hover should see the objects the statement created, also if it
        // failed after it committed them.
        let schema_may_have_changed = match &result.error {
            Some(error) if error.code != execution::OUTCOME_UNKNOWN => {
                execution::can_commit_partway(&ast)
            }
            _ => execution::may_change_schema(&ast),
        };
        if schema_may_have_changed {
            let key = ConnectionKey::from(&db);
            let now = self.now();
            self.step(
                &mut self.state.lock(),
                now,
                Event::SchemaMayHaveChanged { key },
            );
            self.clients.wake();
        }
        if let Some(position) = result
            .error
            .as_mut()
            .and_then(|error| error.position.as_mut())
        {
            *position += range.start();
        }
        Ok(result)
    }

    #[cfg(not(feature = "db"))]
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn execute_statement(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<ExecuteStatementResult, WorkspaceError> {
        Ok(ExecuteStatementResult {
            message: "Statement execution requires database support.".into(),
            ..Default::default()
        })
    }

    #[cfg(feature = "db")]
    fn cancel_statement_execution(
        &self,
        params: ExecuteStatementParams,
    ) -> Result<(), WorkspaceError> {
        self.running_statements.cancel(&params);
        Ok(())
    }

    #[cfg(not(feature = "db"))]
    fn cancel_statement_execution(
        &self,
        _params: ExecuteStatementParams,
    ) -> Result<(), WorkspaceError> {
        Ok(())
    }

    fn invalidate_snapshot(&self, params: InvalidateSnapshotParams) -> Result<(), WorkspaceError> {
        let now = self.now();
        #[cfg(feature = "db")]
        self.relation_sizes.forget_failures();
        self.step(
            &mut self.state.lock(),
            now,
            Event::InvalidateCatalog {
                scope: params.scope,
            },
        );
        #[cfg(feature = "db")]
        self.clients.wake();
        Ok(())
    }

    fn pull_file_diagnostics(
        &self,
        params: PullFileDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        self.file_diagnostics(params, false)
    }

    fn pull_early_file_diagnostics(
        &self,
        params: PullFileDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        self.file_diagnostics(params, true)
    }

    #[cfg(feature = "db")]
    fn is_schema_ready(&self, project_key: ProjectKey, path: &PgLSPath) -> bool {
        if self.is_ignored(project_key, path.as_path()) {
            return true;
        }
        let settings = self.settings();
        settings
            .get_settings_for_path(project_key, path.as_path())
            // If the database can't be used, `db.schemaFile` stands in. The client isn't told of that.
            .filter(|settings| settings.db.schema_file.is_none())
            .is_none_or(|settings| !self.answers_early(&settings.db, self.now()))
    }

    #[cfg(feature = "db")]
    fn pull_db_diagnostics(
        &self,
        params: crate::features::diagnostics::PullDatabaseDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        let now = self.now();
        let settings = self.settings();
        let Some(settings) = settings.get_settings(params.project_key) else {
            debug!("No settings available. Returning empty diagnostics.");
            return Ok(PullDiagnosticsResult::default());
        };

        let splinter_enabled = settings.splinter.enabled;
        let pglinter_enabled = settings.pglinter.enabled;
        if !splinter_enabled && !pglinter_enabled {
            debug!("Splinter and pglinter are disabled. Skipping database linting.");
            return Ok(PullDiagnosticsResult::default());
        }
        if !settings.db.enable_connection && settings.db.schema_file.is_some() {
            return Err(WorkspaceError::DatabaseConnectionError(
                DatabaseConnectionError {
                    message: format!(
                        "Database linting {}",
                        crate::settings::SCHEMA_FILE_NEEDS_DATABASE
                    ),
                    code: None,
                    connection_failure: false,
                    refused: false,
                },
            ));
        }

        // A filter per tool, each from its own registry and configuration.
        let splinter_rules = AnalyserVisitorBuilder::new(settings)
            .with_splinter_rules(&params.only, &params.skip)
            .finish();
        let pglinter_rules = AnalyserVisitorBuilder::new(settings)
            .with_pglinter_rules(&params.only, &params.skip)
            .finish();

        let categories = params.categories;
        let run_splinter = splinter_enabled
            && pgls_splinter::has_enabled_rules(&database_lint_filter(categories, &splinter_rules));
        let run_pglinter = pglinter_enabled
            && pgls_pglinter::has_enabled_rules(&database_lint_filter(categories, &pglinter_rules));
        if !run_splinter && !run_pglinter {
            debug!("No database lint rule is enabled. Skipping database linting.");
            return Ok(PullDiagnosticsResult::default());
        }

        let splinter_config = settings.splinter.to_configuration();
        let pglinter_levels = settings.pglinter.rules.clone();
        // Only pglinter needs the snapshot, to name the objects it reports. Loading it opens a
        // connection per query and reads the whole catalog, so splinter runs without it.
        let snapshot = if run_pglinter {
            match self.catalog(&settings.db, now) {
                None => {
                    debug!("No database connection available. Skipping database linting.");
                    return Ok(PullDiagnosticsResult::default());
                }
                Some(Ok(snapshot)) => Some(snapshot),
                Some(Err(err @ WorkspaceError::DatabaseConnectionError(_))) => return Err(err),
                Some(Err(err)) => {
                    debug!("Unable to load the database snapshot. Skipping pglinter: {err}");
                    None
                }
            }
        } else {
            None
        };
        let Some(database_diagnostics) = self.with_pools(&settings.db, now, |pools| {
            let DatabasePools { pool, address, .. } = pools.clone();
            let lint = async move {
                let mut splinter_diagnostics = Vec::new();
                if run_splinter {
                    let filter = database_lint_filter(categories, &splinter_rules);
                    let splinter_params = pgls_splinter::SplinterParams {
                        conn: &pool,
                        config: Some(&splinter_config),
                    };
                    splinter_diagnostics =
                        pgls_splinter::run_splinter(splinter_params, &filter).await?;
                }

                let mut pglinter_diagnostics = Vec::new();
                if let Some(snapshot) = snapshot.as_deref() {
                    let filter = database_lint_filter(categories, &pglinter_rules);
                    let pglinter_params = pgls_pglinter::PglinterParams {
                        conn: &pool,
                        snapshot,
                        rules: pglinter_levels.as_ref(),
                    };
                    // Each run reads the rules and the messages of the extension again, so
                    // that changes to them show on the next run.
                    pglinter_diagnostics =
                        pgls_pglinter::run_pglinter(pglinter_params, &filter).await?;
                }

                Ok::<_, sqlx::Error>((splinter_diagnostics, pglinter_diagnostics))
            };
            self.database
                .runtime
                .run(async move { address.unless_refused(lint).await })?
                .map_err(WorkspaceError::from)
        }) else {
            debug!("No database connection available. Skipping database linting.");
            return Ok(PullDiagnosticsResult::default());
        };
        let (splinter_diagnostics, pglinter_diagnostics) = database_diagnostics?;

        Ok(PullDiagnosticsResult::limited(
            splinter_diagnostics
                .into_iter()
                .map(SDiagnostic::new)
                .chain(pglinter_diagnostics.into_iter().map(SDiagnostic::new))
                .collect(),
            params.max_diagnostics,
        ))
    }

    fn pull_file_formatting(
        &self,
        params: PullFileFormattingParams,
    ) -> Result<PullFormattingResult, WorkspaceError> {
        // New settings, like when the configuration is loaded right after the file was opened,
        // stop a formatting that runs with the previous ones. The text is the same, so it starts
        // again with the new ones: without edits, a save would leave the file as it is.
        for _ in 0..FORMATTING_RUNS_MAX {
            let snapshot = self.snapshot(params.project_key, &params.path);

            // An ignored file may not be open.
            if self.is_ignored(params.project_key, &params.path) {
                return Ok(snapshot
                    .document(params.generation)
                    .map(|doc| PullFormattingResult::unchanged(doc.get_document_content()))
                    .unwrap_or_default());
            }

            // Fails if the text changed since the request.
            let doc: &Document = snapshot.document(params.generation)?;
            let unchanged = || PullFormattingResult::unchanged(doc.get_document_content());
            let settings = match snapshot.settings_for(params.project_key, params.path.as_path()) {
                Some(settings) if settings.formatter.is_formatted(settings.path()) => settings,
                _ => return Ok(unchanged()),
            };

            let should_stop = self.should_stop(&params.path, doc);
            let result = formatting::format_document(
                doc,
                &settings.formatter,
                params.range,
                &params.path.as_path().display().to_string(),
                &should_stop,
            );
            self.charge_document_caches(&params.path, doc);
            match result {
                Some(result) => return Ok(result),
                // Nobody reads the result of a cancelled request. The text as it is has no edits.
                None if crate::cancellation::is_cancelled() => return Ok(unchanged()),
                None => debug!("The document or its settings changed, formatting it again"),
            }
        }
        tracing::warn!(
            "Not formatting {}: it or its settings changed during {FORMATTING_RUNS_MAX} runs",
            params.path.display()
        );
        Err(WorkspaceError::document_changed())
    }

    #[cfg(feature = "db")]
    fn check_database_connection(
        &self,
        params: CheckDatabaseConnectionParams,
    ) -> Result<CheckDatabaseConnectionResult, WorkspaceError> {
        let now = self.now();
        let all_settings = self.settings();
        // The settings of the configuration files that the paths use, or `None` for all of them.
        let paths_count = params.paths.as_ref().map_or(0, Vec::len);
        let used_settings: Option<HashSet<*const Settings>> = if params.path.is_none()
            && params.paths.is_none()
        {
            None
        } else if paths_count > CONNECTION_CHECK_PATHS_MAX {
            tracing::warn!(
                "Checking every database of the project: the connection check got more than {CONNECTION_CHECK_PATHS_MAX} paths."
            );
            None
        } else {
            Some(
                params
                    .path
                    .iter()
                    .chain(params.paths.iter().flatten())
                    .filter_map(|path| {
                        all_settings.get_settings_for_path(params.project_key, path.as_path())
                    })
                    .map(|settings| std::ptr::from_ref(settings.settings()))
                    .collect(),
            )
        };
        // Every configuration file of the project can have its own database, so check each of
        // them once, with the folders that use it.
        let mut connections: Vec<(DatabaseSettings, Vec<PathBuf>)> = Vec::new();
        let mut errors = Vec::new();
        for (folder, settings) in all_settings.get_all_settings(params.project_key) {
            if used_settings
                .as_ref()
                .is_some_and(|used| !used.contains(&std::ptr::from_ref(settings)))
            {
                continue;
            }
            // An invalid connection string disables the connection, so say why.
            if let Some(error) = &settings.db.connection_string_error {
                if !errors.contains(error) {
                    errors.push(error.clone());
                }
                continue;
            }
            if !settings.db.enable_connection {
                continue;
            }
            let key = ConnectionKey::from(&settings.db);
            let existing = connections
                .iter_mut()
                .find(|(db, _)| ConnectionKey::from(db) == key);
            match existing {
                Some((_, folders)) => folders.push(folder.to_path_buf()),
                None => connections.push((settings.db.clone(), vec![folder.to_path_buf()])),
            }
        }

        // Concurrently, so that unreachable databases time out together rather than one after
        // the other.
        let check = |db: &DatabaseSettings| {
            self.acquire_catalog(db, now)
                .reporting_backoff()
                .map(|_| ())
        };
        // The simulated database answers at once, and in the order of the connections.
        #[cfg(feature = "testing")]
        let simulated = self.database.simulated.is_some();
        #[cfg(not(feature = "testing"))]
        let simulated = false;
        let results: Vec<_> = if simulated {
            connections.iter().map(|(db, _)| check(db)).collect()
        } else {
            std::thread::scope(|scope| {
                let checks: Vec<_> = connections
                    .iter()
                    .map(|(db, _)| scope.spawn(|| check(db)))
                    .collect();
                checks
                    .into_iter()
                    .map(|check| {
                        check.join().unwrap_or_else(|_| {
                            Err(WorkspaceError::runtime("A connection check panicked."))
                        })
                    })
                    .collect()
            })
        };

        // The earliest end of the backoffs of the databases that can't be used.
        let mut retry_after: Option<Duration> = None;
        let mut rejected_logins = Vec::new();
        for ((db, folders), result) in connections.iter().zip(results) {
            match result {
                Ok(()) => {}
                Err(WorkspaceError::DatabaseConnectionError(error)) => {
                    if error.is_rejected_login() {
                        rejected_logins.push(unavailable_message(db, &error));
                    }
                    let err = WorkspaceError::DatabaseConnectionError(error);
                    // A check that failed just now started the backoff, one during it found it.
                    let checked_at = self.now();
                    let retry = self
                        .state
                        .lock()
                        .retry_at(&ConnectionKey::from(db), checked_at)
                        .map(|at| at.saturating_sub(checked_at));
                    retry_after = match (retry_after, retry) {
                        (Some(first), Some(retry)) => Some(first.min(retry)),
                        (first, retry) => first.or(retry),
                    };
                    let folders: Vec<_> = folders
                        .iter()
                        .filter(|folder| !folder.as_os_str().is_empty())
                        .map(|folder| folder.display().to_string())
                        .collect();
                    let used_by = if folders.is_empty() {
                        String::new()
                    } else {
                        format!(", the database of {}", folders.join(", "))
                    };
                    errors.push(format!(
                        "Could not connect to {}@{}:{}/{}{used_by}: {err}",
                        db.username, db.host, db.port, db.database
                    ));
                }
                Err(err) => return Err(err),
            }
        }
        Ok(CheckDatabaseConnectionResult {
            errors,
            retry_after_ms: retry_after
                .map(|retry| u64::try_from(retry.as_millis()).unwrap_or(u64::MAX)),
            rejected_logins,
        })
    }

    #[cfg(not(feature = "db"))]
    fn check_database_connection(
        &self,
        _params: CheckDatabaseConnectionParams,
    ) -> Result<CheckDatabaseConnectionResult, WorkspaceError> {
        Ok(CheckDatabaseConnectionResult::default())
    }

    #[cfg(not(feature = "db"))]
    fn pull_db_diagnostics(
        &self,
        _params: crate::features::diagnostics::PullDatabaseDiagnosticsParams,
    ) -> Result<PullDiagnosticsResult, WorkspaceError> {
        debug!("Database diagnostics require database support.");
        Ok(PullDiagnosticsResult::default())
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn get_completions(
        &self,
        params: GetCompletionsParams,
    ) -> Result<CompletionsResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .skipping_backoff()?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping completions."
            );
            return Ok(CompletionsResult::default());
        };

        match get_statement_for_completions(doc, params.position) {
            None => {
                tracing::debug!("No statement found.");
                Ok(CompletionsResult::default())
            }
            Some((stmt, cst, plpgsql_slot)) => {
                let position = stmt.statement_offset(params.position);
                let request =
                    self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
                let (snapshot, catalog) = self.catalog_before(&request, doc, &stmt);
                let search_path = settings
                    .map(|settings| settings.db.search_path.as_slice())
                    .unwrap_or_default();
                let (catalog, session_search_path) = catalog
                    .map(|session| (session.catalog, session.search_path))
                    .unzip();

                let items = pgls_completions::complete(pgls_completions::CompletionParams {
                    position,
                    schema: snapshot.as_ref(),
                    catalog: catalog.as_deref(),
                    search_path,
                    session_search_path: session_search_path.as_deref().unwrap_or_default(),
                    tree: &cst,
                    text: doc.sql(&stmt).to_string(),
                    function: stmt.function(),
                    plpgsql_slot,
                });

                self.charge_document_caches(&params.path, doc);
                Ok(CompletionsResult::in_document(items, &stmt))
            }
        }
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn on_hover(&self, params: OnHoverParams) -> Result<OnHoverResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .skipping_backoff()?
        else {
            tracing::debug!("No database connection or schema file available. Skipping hover.");
            return Ok(OnHoverResult::default());
        };

        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        match self.hover_references(&request, doc, params.position) {
            Some(walk::HoverReferences {
                stmt,
                references,
                snapshot,
                function,
            }) => {
                let ts_tree = doc.tree(&stmt);
                let position_in_stmt = stmt.statement_offset(params.position);
                // The column of a field of a record needs the catalog.
                let catalog = references
                    .iter()
                    .any(|reference| matches!(reference, pgls_resolve::Reference::Field { .. }))
                    .then(|| self.catalog_before(&request, doc, &stmt).1)
                    .flatten()
                    .map(|session| session.catalog);
                let search_path = settings
                    .map(|settings| settings.db.search_path.as_slice())
                    .unwrap_or_default();
                // The sizes come from the database, if hover can reach it: one small query for
                // each table or schema it shows that isn't cached, which hover waits for only
                // shortly, see `relation_sizes`.
                #[cfg(feature = "db")]
                let database_sizes = settings.map(|settings| relation_sizes::DatabaseSizes {
                    workspace: self,
                    settings: &settings.db,
                    now: self.now(),
                });
                #[cfg(feature = "db")]
                let sizes: &dyn pgls_hover::RelationSizes = match &database_sizes {
                    Some(sizes) => sizes,
                    None => &pgls_hover::NoRelationSizes,
                };
                #[cfg(not(feature = "db"))]
                let sizes = &pgls_hover::NoRelationSizes;

                let markdown_blocks = pgls_hover::on_hover(pgls_hover::OnHoverParams {
                    ts_tree: &ts_tree,
                    snapshot: &snapshot,
                    position: position_in_stmt,
                    stmt_sql: doc.sql(&stmt),
                    references: &references,
                    function: function.as_ref(),
                    catalog: catalog.as_deref(),
                    search_path,
                    sizes,
                })
                .unwrap_or_default();

                self.charge_document_caches(&params.path, doc);
                Ok(OnHoverResult { markdown_blocks })
            }
            None => Ok(OnHoverResult::default()),
        }
    }

    /// Only variables, parameters and labels of PL/pgSQL functions, which are declared in the same
    /// file.
    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn go_to_definition(
        &self,
        params: GoToDefinitionParams,
    ) -> Result<GoToDefinitionResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .skipping_backoff()?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping go to definition."
            );
            return Ok(GoToDefinitionResult::default());
        };

        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let Some(symbol) = self.plpgsql_symbol_at(&request, doc, params.position) else {
            return Ok(GoToDefinitionResult::default());
        };
        let ranges = symbol.declaration.into_iter().collect();

        self.charge_document_caches(&params.path, doc);
        Ok(GoToDefinitionResult { ranges })
    }

    /// Only variables, parameters and labels of PL/pgSQL functions, which are used in their
    /// function.
    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        position = params.position.to_string()
    ), err)]
    fn find_references(
        &self,
        params: FindReferencesParams,
    ) -> Result<FindReferencesResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());

        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .skipping_backoff()?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping find references."
            );
            return Ok(FindReferencesResult::default());
        };

        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let Some(symbol) = self.plpgsql_symbol_at(&request, doc, params.position) else {
            return Ok(FindReferencesResult::default());
        };
        let declaration = symbol.declaration.filter(|_| params.include_declaration);
        let ranges = declaration.into_iter().chain(symbol.references).collect();

        self.charge_document_caches(&params.path, doc);
        Ok(FindReferencesResult { ranges })
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        range = ?params.range
    ), err)]
    fn pull_inlay_hints(
        &self,
        params: PullInlayHintsParams,
    ) -> Result<PullInlayHintsResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());
        let parameter_names = match settings.map_or(Some(ParameterNameHints::All), |settings| {
            settings
                .inlay_hints
                .enabled
                .then_some(settings.inlay_hints.parameter_names)
        }) {
            Some(ParameterNameHints::All) => pgls_inlay_hints::ParameterNameHints::All,
            Some(ParameterNameHints::Literals) => pgls_inlay_hints::ParameterNameHints::Literals,
            Some(ParameterNameHints::None) | None => return Ok(PullInlayHintsResult::default()),
        };

        // During the reconnect backoff this returns the connection error too, unless a schema
        // file stands in, so that the client is asked to request them again once the database is
        // reachable.
        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .reporting_backoff()?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping inlay hints."
            );
            return Ok(PullInlayHintsResult::default());
        };

        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let mut hints = Vec::new();
        for statements in self.resolved_statements(&request, doc, params.range) {
            for resolved in statements.iter() {
                let stmt = &resolved.stmt;
                let Some(sql) = stmt.sql.as_deref() else {
                    continue;
                };
                if stmt.range.intersect(params.range).is_none() {
                    continue;
                }
                hints.extend(
                    pgls_inlay_hints::inlay_hints_of_references(
                        &resolved.references,
                        sql,
                        parameter_names,
                    )
                    .into_iter()
                    .map(|hint| InlayHint {
                        offset: stmt.document_offset(hint.offset),
                        label: hint.label,
                        kind: hint.kind.into(),
                    }),
                );
            }
        }

        hints.sort_by_key(|hint| hint.offset);
        self.charge_document_caches(&params.path, doc);
        Ok(PullInlayHintsResult { hints })
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        range = ?params.range
    ), err)]
    fn pull_semantic_tokens(
        &self,
        params: PullSemanticTokensParams,
    ) -> Result<PullSemanticTokensResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let doc: &Document = document;

        let settings = snapshot
            .settings_for(params.project_key, params.path.as_path())
            .map(|settings| settings.settings());
        if !settings.is_none_or(|settings| settings.semantic_tokens.enabled) {
            return Ok(PullSemanticTokensResult::default());
        }

        // During the reconnect backoff this returns the connection error too, unless a schema
        // file stands in, so that the client is asked to request them again once the database is
        // reachable.
        let Some(snapshot) = self
            .request_catalog(settings, self.now())
            .reporting_backoff()?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping semantic tokens."
            );
            return Ok(PullSemanticTokensResult::default());
        };

        let range = params
            .range
            .unwrap_or_else(|| TextRange::up_to(TextSize::of(doc.get_document_content())));
        let request =
            self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
        let mut tokens = Vec::new();
        for statements in self.resolved_statements(&request, doc, range) {
            // The variables that a PL/pgSQL function declares, in the statement that creates it,
            // and the names that its statements name without an expression for them, like
            // `x := ...` and `INTO x`, also where the query of a statement blanks them.
            if let (Some(top), Some(function)) = (
                statements.first(),
                ResolvedStatement::plpgsql_function(&statements),
            ) && top.stmt.function.is_none()
                && top.stmt.range.intersect(range).is_some()
            {
                let sql = top.stmt.sql.as_deref().unwrap_or_default();
                tokens.extend(
                    function
                        .plpgsql
                        .iter()
                        .flat_map(|scope| {
                            pgls_semantic_tokens::semantic_tokens_of_declarations(&scope.names)
                                .into_iter()
                                .chain(pgls_semantic_tokens::semantic_tokens_of_targets(
                                    &scope.names,
                                    sql,
                                ))
                        })
                        .map(|token| SemanticToken {
                            range: top.stmt.document_range(token.range),
                            kind: token.kind.into(),
                            default_library: token.default_library,
                        }),
                );
            }
            for resolved in statements.iter() {
                let stmt = &resolved.stmt;
                let Some(sql) = stmt.sql.as_deref() else {
                    continue;
                };
                if stmt.range.intersect(range).is_none() {
                    continue;
                }
                tokens.extend(
                    pgls_semantic_tokens::semantic_tokens_of_references(&resolved.references, sql)
                        .into_iter()
                        .map(|token| SemanticToken {
                            range: stmt.document_range(token.range),
                            kind: token.kind.into(),
                            default_library: token.default_library,
                        }),
                );
            }
        }

        // The body of a SQL function is a statement of its own, inside its `CREATE FUNCTION`.
        tokens.sort_by_key(|token| (token.range.start(), token.range.end()));
        let mut end = TextSize::default();
        tokens.retain(|token| {
            let keep = token.range.start() >= end;
            if keep {
                end = token.range.end();
            }
            keep
        });
        self.charge_document_caches(&params.path, doc);
        Ok(PullSemanticTokensResult { tokens })
    }
}

// Two attributes, because clippy only exempts tests from the panic lints under a plain `cfg(test)`.
#[cfg(test)]
#[cfg(feature = "db")]
mod tests;
