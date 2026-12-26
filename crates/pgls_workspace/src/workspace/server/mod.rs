#[cfg(feature = "db")]
use std::{collections::HashSet, path::PathBuf, time::Instant};
use std::{panic::RefUnwindSafe, path::Path, sync::Arc, time::Duration};

#[cfg(feature = "db")]
use crate::catalog_wait::CatalogWait;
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
use catalogs::{CatalogChange, CatalogError, CatalogStatus, LoadId, LoadedCatalog};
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
            CheckDatabaseConnectionParams, CheckDatabaseConnectionResult, CheckSchemaParams,
            CheckSchemaResult, PullDiagnosticsResult, PullFileDiagnosticsParams,
        },
        format::{PullFileFormattingParams, PullFormattingResult},
        goto_definition::{GoToDefinitionParams, GoToDefinitionResult},
        inlay_hints::{InlayHint, PullInlayHintsParams, PullInlayHintsResult},
        on_hover::{OnHoverParams, OnHoverResult},
        references::{FindReferencesParams, FindReferencesResult},
        semantic_tokens::{PullSemanticTokensParams, PullSemanticTokensResult, SemanticToken},
    },
    settings::{SchemaFiles, Settings, WorkspaceSettings},
};

use super::{
    ChangeFileResult, FindProjectParams, GetFileContentParams, InvalidateSnapshotParams,
    IsPathIgnoredParams, OpenFileParams, OpenFileResult, ProjectKey, RegisterProjectFolderParams,
    ServerInfo, UnregisterProjectFolderParams, UpdateNestedSettingsParams,
    UpdateNestedSettingsResult, UpdateSettingsParams, Workspace,
};

pub use statement_identifier::StatementId;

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
mod pgpass;
#[cfg(feature = "db")]
mod refusal;
#[cfg(feature = "db")]
mod relation_sizes;
#[cfg(feature = "db")]
mod runtime;
#[cfg(all(feature = "db", feature = "testing"))]
pub mod simulated;
mod sql_function;
mod state;
mod statement_identifier;
mod walk;

use state::{Effect, Event, FileSnapshot, WorkspaceState};

/// How long a request waits for the catalog that another request loads, in connection timeouts
/// of its settings. A load's connections time out after one; its queries take a fraction of that
/// on a reachable database.
#[cfg(feature = "db")]
const CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX: u32 = 2;

/// How often a request that waits for the catalog checks whether it was cancelled. A cancelled one
/// gives its thread back then, so the requests that a client gave up while a database doesn't
/// answer don't add up: at most as many wait as the language server handles at a time.
#[cfg(feature = "db")]
const CANCELLATION_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// How long after a schema change a request of the language server waits for the new catalog before
/// it answers with the one from before the change. A local database is loaded again by then, with
/// 5,000 tables too, also on a busy machine. With a slow one, only the requests right after the
/// change wait, and not every one until it's loaded.
#[cfg(feature = "db")]
const RELOAD_WAIT_MAX: Duration = Duration::from_secs(2);

pub struct WorkspaceServer {
    /// The settings, the open documents and the catalogs. Every change holds the lock for the
    /// whole change; requests take a [`FileSnapshot`] under it and work without it, so that an
    /// edit doesn't wait for them. The workspace is the shell around it: it steps what it learns
    /// into it, and does its [`Effect`]s.
    state: Mutex<WorkspaceState>,

    /// Notified whenever a catalog load returned, for the requests that wait for it.
    #[cfg(feature = "db")]
    catalog_loaded: Condvar,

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

/// Tests wait for the caches that the workspace dropped in the background, so that the test
/// process doesn't exit while a thread frees them.
#[cfg(all(feature = "testing", not(target_family = "wasm")))]
impl Drop for WorkspaceServer {
    fn drop(&mut self) {
        document_cache::StaleEntries::join_drop_threads();
    }
}

/// A look for a schema change in flight. Dropping it steps what it found: a look that panics found
/// nothing, and the next one can start.
#[cfg(feature = "db")]
struct Look<'a> {
    workspace: &'a WorkspaceServer,
    key: &'a ConnectionKey,
    /// The revision of the catalog that it checks.
    revision: u64,
    found: Option<(CatalogChange, Duration)>,
}

#[cfg(feature = "db")]
impl Drop for Look<'_> {
    fn drop(&mut self) {
        let failed = (CatalogChange::Unknown, Duration::ZERO);
        let (change, took) = self.found.take().unwrap_or(failed);
        let now = self.workspace.now();
        let checked = Event::CatalogChecked {
            key: self.key.clone(),
            revision: self.revision,
            took,
            change,
        };
        let mut state = self.workspace.state.lock();
        self.workspace.step(&mut state, now, checked);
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
    /// if it is reachable, or else the one of `db.schemaFile` or the one loaded from JSON. The
    /// second value is whether it's still loading and the request doesn't wait for it: there is
    /// then none, or the one from before a schema change.
    fn database_snapshot(
        &self,
        settings: &Settings,
        now: Duration,
    ) -> (Option<Arc<Snapshot>>, bool) {
        match self.request_catalog(Some(settings), now, false) {
            Ok(snapshot) => (snapshot, false),
            Err(error) if Self::is_catalog_loading(&error) => {
                (self.outdated_catalog(settings), true)
            }
            Err(_) => (None, false),
        }
    }

    /// Like [`Self::request_catalog`], but a request that doesn't wait for the catalog that is
    /// loading gets the one from before a schema change, if there is one. The second value is
    /// whether it did.
    fn request_catalog_or_outdated(
        &self,
        settings: Option<&Settings>,
        now: Duration,
        report_backoff: bool,
    ) -> Result<Option<(Arc<Snapshot>, bool)>, WorkspaceError> {
        match self.request_catalog(settings, now, report_backoff) {
            Err(error) if Self::is_catalog_loading(&error) => settings
                .and_then(|settings| self.outdated_catalog(settings))
                .map(|outdated| Some((outdated, true)))
                .ok_or(error),
            result => Ok(result?.map(|catalog| (catalog, false))),
        }
    }

    /// The catalog of the database of `settings` from before its schema may have changed, while the
    /// new one loads.
    #[cfg(feature = "db")]
    fn outdated_catalog(&self, settings: &Settings) -> Option<Arc<Snapshot>> {
        let key = ConnectionKey::from(&settings.db);
        let outdated = self.state.lock().outdated_catalog(&key)?;
        Some(outdated.catalog)
    }

    #[cfg(not(feature = "db"))]
    fn outdated_catalog(&self, _settings: &Settings) -> Option<Arc<Snapshot>> {
        None
    }

    /// Whether `error` is that of a request that doesn't wait for the catalog that is loading.
    #[cfg(feature = "db")]
    fn is_catalog_loading(error: &WorkspaceError) -> bool {
        crate::catalog_wait::current() != CatalogWait::Load
            && matches!(error, WorkspaceError::DatabaseConnectionError(error) if error.is_loading())
    }

    /// Without a database, nothing loads.
    #[cfg(not(feature = "db"))]
    fn is_catalog_loading(_error: &WorkspaceError) -> bool {
        false
    }

    /// Whether the catalog of the database of `settings` is loaded, so that a request that found
    /// it loading can use it.
    #[cfg(feature = "db")]
    fn is_catalog_loaded(&self, settings: &DatabaseSettings) -> bool {
        let key = ConnectionKey::from(settings);
        let fingerprint = ConnectionKey::fingerprint(settings);
        let state = self.state.lock();
        matches!(
            state.catalog_without_waiting(&key, fingerprint),
            CatalogStatus::Loaded(_)
        )
    }

    #[cfg(not(feature = "db"))]
    fn is_catalog_loaded(&self, _settings: &crate::settings::DatabaseSettings) -> bool {
        false
    }

    /// The catalog that a request at `now` with `settings` works with: the one of their database,
    /// which takes precedence, or else the one of their `db.schemaFile`. Without a database
    /// build, the one loaded from JSON takes precedence. `report_backoff` like
    /// [`Self::try_catalog`].
    ///
    /// ## Errors
    ///
    /// The database can't be used and there is no schema file, or its catalog is still loading
    /// and the request doesn't wait for it.
    fn request_catalog(
        &self,
        settings: Option<&Settings>,
        now: Duration,
        report_backoff: bool,
    ) -> Result<Option<Arc<Snapshot>>, WorkspaceError> {
        let schema_file = settings
            .and_then(|settings| settings.db.schema_file.as_ref())
            .map(|schema_file| Arc::clone(&schema_file.catalog));

        #[cfg(feature = "db")]
        let catalog = match settings
            .and_then(|settings| self.catalog_or_backoff(&settings.db, now, report_backoff))
        {
            Some(Ok(catalog)) => Ok(Some(catalog)),
            // The schema file may differ from the database, whose catalog is about to replace it.
            Some(Err(error)) if Self::is_catalog_loading(&error) => Err(error),
            Some(Err(error)) => match schema_file {
                Some(schema_file) => {
                    debug!("Using the schema file, as the database can't be used: {error}");
                    Ok(Some(schema_file))
                }
                None => Err(error),
            },
            None => Ok(schema_file),
        };

        #[cfg(not(feature = "db"))]
        let catalog = {
            let _ = (now, report_backoff);
            Ok(self.get_schema().or(schema_file))
        };

        catalog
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
    /// of a connection the state dropped. A [`Effect::LoadCatalog`] or [`Effect::CheckCatalog`] is returned, for the request
    /// that stepped it to do without the lock.
    #[cfg(feature = "db")]
    fn run(&self, effects: Vec<Effect>) -> Option<Effect> {
        let mut request = None;
        for effect in effects {
            match effect {
                Effect::DropConnection { key } => self.database.drop_connection(&key),
                Effect::LoadCatalog { .. } | Effect::CheckCatalog { .. } => request = Some(effect),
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
    ///
    /// Only one request loads the catalog of a connection: the others wait for it, at most
    /// [`CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX`] connection timeouts.
    #[cfg(feature = "db")]
    fn catalog(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
    ) -> Option<Result<Arc<Snapshot>, WorkspaceError>> {
        self.catalog_or_backoff(settings, now, false)
    }

    /// Like [`Self::catalog`], but returns the error of a connection that failed recently instead
    /// of skipping it during the backoff.
    #[cfg(feature = "db")]
    fn try_catalog(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
    ) -> Option<Result<Arc<Snapshot>, WorkspaceError>> {
        self.catalog_or_backoff(settings, now, true)
    }

    #[cfg(feature = "db")]
    fn catalog_or_backoff(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
        report_backoff: bool,
    ) -> Option<Result<Arc<Snapshot>, WorkspaceError>> {
        if !settings.enable_connection {
            tracing::info!("Database connection disabled.");
            return None;
        }
        let key = ConnectionKey::from(settings);
        let fingerprint = ConnectionKey::fingerprint(settings);
        let wait_max = settings
            .conn_timeout_secs
            .saturating_mul(CATALOG_WAIT_CONNECTION_TIMEOUTS_MAX);
        // The wait is bounded on the clock, but decides nothing in the state.
        let waiting_since = Instant::now();

        let mut state = self.lock_state(now);
        let wait = crate::catalog_wait::current();
        while wait == CatalogWait::Never
            || wait == CatalogWait::UnlessOutdated && state.outdated_catalog(&key).is_some()
        {
            match state.catalog_without_waiting(&key, fingerprint) {
                // The loop below returns it, after noting the use.
                CatalogStatus::Loaded(_) => break,
                // The loop below tries again once the backoff ended.
                CatalogStatus::Unavailable(_) | CatalogStatus::Failed(_)
                    if wait == CatalogWait::UnlessOutdated =>
                {
                    break;
                }
                CatalogStatus::Unavailable(error) => {
                    return report_backoff
                        .then_some(Err(WorkspaceError::DatabaseConnectionError(error)));
                }
                CatalogStatus::Failed(error) => {
                    return Some(Err(WorkspaceError::DatabaseConnectionError(error)));
                }
                CatalogStatus::Loading => {
                    let remaining = self.reload_wait(&state, &key, waiting_since.elapsed());
                    if remaining.is_zero() || crate::cancellation::is_cancelled() {
                        return Some(Err(WorkspaceError::DatabaseConnectionError(
                            DatabaseConnectionError::still_loading(),
                        )));
                    }
                    let wait = remaining.min(CANCELLATION_CHECK_INTERVAL);
                    self.catalog_loaded.wait_for(&mut state, wait);
                }
            }
        }
        loop {
            let connect = Event::Connect {
                key: key.clone(),
                fingerprint,
                catalog: true,
            };
            let load = self.step(&mut state, now, connect);
            match state.catalog(&key, now) {
                CatalogStatus::Unavailable(error) => {
                    return report_backoff
                        .then_some(Err(WorkspaceError::DatabaseConnectionError(error)));
                }
                CatalogStatus::Loaded(catalog) => return Some(Ok(catalog)),
                CatalogStatus::Failed(error) => {
                    return Some(Err(WorkspaceError::DatabaseConnectionError(error)));
                }
                CatalogStatus::Loading => {}
            }
            if let Some(Effect::LoadCatalog { key, load }) = load {
                drop(state);
                return self.load_catalog(settings, key, fingerprint, load);
            }

            // Another request loads it.
            let remaining = wait_max.saturating_sub(waiting_since.elapsed());
            let cancelled = crate::cancellation::is_cancelled();
            if !remaining.is_zero() && !cancelled {
                let wait = remaining.min(CANCELLATION_CHECK_INTERVAL);
                self.catalog_loaded.wait_for(&mut state, wait);
            } else {
                if !cancelled {
                    tracing::warn!(
                        "Waited {wait_max:?} for another request to load the catalog of {}:{}/{}",
                        key.host,
                        key.port,
                        key.database
                    );
                }
                return Some(Err(WorkspaceError::DatabaseConnectionError(
                    DatabaseConnectionError::still_loading(),
                )));
            }
        }
    }

    /// How long a request that has the catalog from before a schema change goes on waiting for the new
    /// one, when it `waited` already: until [`RELOAD_WAIT_MAX`] after the change. Zero without an
    /// old one, as at the first load.
    #[cfg(feature = "db")]
    fn reload_wait(
        &self,
        state: &WorkspaceState,
        key: &ConnectionKey,
        waited: Duration,
    ) -> Duration {
        // The simulation loads catalogs between the requests, never during one.
        #[cfg(feature = "testing")]
        if self.database.simulated.is_some() {
            return Duration::ZERO;
        }
        let Some(outdated) = state.outdated_catalog(key) else {
            return Duration::ZERO;
        };
        let passed = self.now().saturating_sub(outdated.since).max(waited);
        RELOAD_WAIT_MAX.saturating_sub(passed)
    }

    /// Does the [`Effect::LoadCatalog`] `load` that a request for the database of `settings`
    /// stepped, steps its result, and wakes the requests that wait for it. The request that loaded
    /// it gets what it loaded, also if the state doesn't install it.
    #[cfg(feature = "db")]
    fn load_catalog(
        &self,
        settings: &DatabaseSettings,
        key: ConnectionKey,
        fingerprint: u64,
        load: LoadId,
    ) -> Option<Result<Arc<Snapshot>, WorkspaceError>> {
        let loaded = self
            .database
            .pools(settings)
            .map(|pools| pools.map(|pools| self.database.load_catalog(&pools)));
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

        let result = match &loaded {
            Some(Ok(loaded)) => Ok(loaded.clone()),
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
        self.step(
            &mut state,
            now,
            Event::CatalogLoaded {
                key: key.clone(),
                load,
                result,
            },
        );
        if let Some(loaded) = &loaded {
            self.record_result(&mut state, now, key, fingerprint, loaded);
        }
        drop(state);
        self.catalog_loaded.notify_all();
        loaded.map(|loaded| loaded.map(|LoadedCatalog { catalog, .. }| catalog))
    }

    /// Looks whether the schema of the database of `settings` changed since `loaded`, see
    /// [`Database::check_catalog`].
    #[cfg(feature = "db")]
    fn look_for_change(
        &self,
        settings: &DatabaseSettings,
        loaded: &LoadedCatalog,
    ) -> (CatalogChange, Duration) {
        #[cfg(feature = "testing")]
        if let Some(simulated) = &self.database.simulated {
            return (simulated.check_catalog(settings, loaded), Duration::ZERO);
        }
        match (self.database.pools(settings), &loaded.mark) {
            (Ok(Some(pools)), Some(mark)) => {
                self.database.check_catalog(&pools, &loaded.catalog, mark)
            }
            _ => (CatalogChange::Unknown, Duration::ZERO),
        }
    }

    /// Steps the result of an operation on the connection of `key` with the settings of
    /// `fingerprint` that returned at `now`: a connection failure holds back the next connection
    /// attempt, a success ends that.
    #[cfg(feature = "db")]
    fn record_result<T>(
        &self,
        state: &mut WorkspaceState,
        now: Duration,
        key: ConnectionKey,
        fingerprint: u64,
        result: &Result<T, WorkspaceError>,
    ) {
        let result = match result {
            Ok(_) => Ok(()),
            Err(WorkspaceError::DatabaseConnectionError(error)) => Err(error.clone()),
            // Not a result of the database, e.g. the runtime didn't start.
            Err(_) => return,
        };
        self.step(
            state,
            now,
            Event::ConnectionResult {
                key,
                fingerprint,
                result,
            },
        );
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

    /// Whether a request at `now` may use the database of `settings`: connections are enabled, and
    /// it isn't backed off. It doesn't connect.
    #[cfg(feature = "db")]
    fn may_connect(&self, settings: &DatabaseSettings, now: Duration) -> bool {
        if !settings.enable_connection {
            return false;
        }
        let key = ConnectionKey::from(settings);
        let connect = Event::Connect {
            key: key.clone(),
            fingerprint: ConnectionKey::fingerprint(settings),
            catalog: false,
        };
        let mut state = self.lock_state(now);
        self.step(&mut state, now, connect);
        !matches!(state.catalog(&key, now), CatalogStatus::Unavailable(_))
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
        let fingerprint = ConnectionKey::fingerprint(settings);
        {
            let mut state = self.lock_state(now);
            let connect = Event::Connect {
                key: key.clone(),
                fingerprint,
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
        self.record_result(
            &mut self.state.lock(),
            returned_at,
            key,
            fingerprint,
            &result,
        );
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

        // Not with the catalog from before a schema change: the edit would miss a new column.
        let Some(snapshot) = self.request_catalog(settings, now, false).ok().flatten() else {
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
    #[ignored_path(project=params.project_key, path=&params.path)]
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
    #[ignored_path(project=params.project_key, path=&params.path)]
    fn close_file(&self, params: super::CloseFileParams) -> Result<(), WorkspaceError> {
        let closed = self
            .state
            .lock()
            .close(&params.path)
            .ok_or_else(WorkspaceError::not_found)?;
        self.document_caches.remove(&params.path);
        drop(closed);

        Ok(())
    }

    /// Change the content of an open file
    #[tracing::instrument(level = "debug", skip_all, fields(
        path = params.path.as_os_str().to_str(),
        version = params.version
    ), err)]
    #[ignored_path(project=params.project_key, path=&params.path)]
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

    #[ignored_path(project=params.project_key, path=&params.path)]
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
                        .reported()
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
            Some(settings) if self.may_connect(&settings.db, now) => None,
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
    fn fix_file(&self, params: FixFileParams) -> Result<FixFileResult, WorkspaceError> {
        let now = self.now();
        let snapshot = self.snapshot(params.project_key, &params.path);
        let document = snapshot.document(params.generation)?;
        let code = document.get_document_content().to_string();

        let Some(settings) = snapshot.settings_for(params.project_key, params.path.as_path())
        else {
            return Ok(FixFileResult {
                code,
                fixes_applied: 0,
                skipped_suggested_fixes: 0,
            });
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
        Ok(result)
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
            let ast = doc.parse(&stmt).as_ref().as_ref().ok().cloned();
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

        let Some(ast) = ast else {
            return Ok(ExecuteStatementResult {
                message: "Statement is invalid.".into(),
                ..Default::default()
            });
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
            return Ok(no_connection);
        };

        let mut result = result?;
        // Diagnostics, completions and hover should see the objects the statement created, also if it
        // failed after it committed them.
        let schema_may_have_changed = if result.error.is_none() {
            execution::may_change_schema(&ast)
        } else {
            execution::can_commit_partway(&ast)
        };
        if schema_may_have_changed {
            let key = ConnectionKey::from(&db);
            let now = self.now();
            self.step(
                &mut self.state.lock(),
                now,
                Event::SchemaMayHaveChanged { key },
            );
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
        self.step(
            &mut self.state.lock(),
            now,
            Event::InvalidateCatalog {
                scope: params.scope,
            },
        );
        Ok(())
    }

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_file_diagnostics(
        &self,
        params: PullFileDiagnosticsParams,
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

        let should_stop = self.should_stop(&params.path, doc);
        let request = AnalysisRequest {
            categories: params.categories,
            only: &params.only,
            skip: &params.skip,
            should_stop: &should_stop,
            now,
        };
        let Some(analysis) =
            self.analyse_document(params.project_key, &settings, &params.path, doc, &request)
        else {
            // The document changed or the request was cancelled. The diagnostics would be
            // outdated anyway.
            return Ok(PullDiagnosticsResult::stopped());
        };

        let lint_diagnostics: Vec<SDiagnostic> = analysis
            .reported()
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
            let covered = diagnostic.location().span.is_some_and(|syntax_span| {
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
                    diagnostic
                        .clone()
                        .with_file_path(path.clone())
                        .with_severity(Severity::Error),
                ));
            }
        }

        diagnostics.extend(lint_diagnostics);

        let suppressions = analysis.suppressions(doc);

        let disabled_suppression_errors =
            suppressions.get_disabled_diagnostic_suppressions_as_errors(analysis.disabled_rules());

        let mut unused_suppression_errors =
            suppressions.get_unused_suppressions_as_errors(&diagnostics);
        // A suppression may be for a diagnostic that needs the catalog.
        unused_suppression_errors.retain(|error| {
            (analysis.with_database() || !analysis.is_provisional())
                && !analysis.is_skipped(error.span.start())
        });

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
            provisional: analysis.is_provisional(),
            catalog: analysis.catalog_revision(),
            #[cfg(feature = "db")]
            database: ConnectionKey::id(&settings.db),
            ..PullDiagnosticsResult::limited(diagnostics, params.max_diagnostics)
        })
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
                    loading: false,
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

    #[ignored_path(project=params.project_key, path=&params.path)]
    fn pull_file_formatting(
        &self,
        params: PullFileFormattingParams,
    ) -> Result<PullFormattingResult, WorkspaceError> {
        let snapshot = self.snapshot(params.project_key, &params.path);

        let settings = match snapshot.settings_for(params.project_key, params.path.as_path()) {
            Some(settings) => settings,
            None => {
                return Ok(PullFormattingResult::default());
            }
        };

        if !settings.formatter.is_formatted(settings.path()) {
            return Ok(PullFormattingResult::default());
        }

        let doc: &Document = snapshot.document(params.generation)?;

        let should_stop = self.should_stop(&params.path, doc);
        let result = formatting::format_document(
            doc,
            &settings.formatter,
            params.range,
            &params.path.as_path().display().to_string(),
            &should_stop,
        );
        self.charge_document_caches(&params.path, doc);
        // The document changed or the request was cancelled, so the result would be discarded.
        // An empty result has no edits.
        Ok(result.unwrap_or_default())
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
            let existing = connections.iter_mut().find(|(db, _)| {
                ConnectionKey::from(db) == ConnectionKey::from(&settings.db)
                    && db.connection_string == settings.db.connection_string
                    && db.password == settings.db.password
                    && db.conn_timeout_secs == settings.db.conn_timeout_secs
            });
            match existing {
                Some((_, folders)) => folders.push(folder.to_path_buf()),
                None => connections.push((settings.db.clone(), vec![folder.to_path_buf()])),
            }
        }

        // Concurrently, so that unreachable databases time out together rather than one after
        // the other.
        let check =
            |db: &DatabaseSettings| self.try_catalog(db, now).map(|catalog| catalog.map(|_| ()));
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
                            Some(Err(WorkspaceError::runtime("A connection check panicked.")))
                        })
                    })
                    .collect()
            })
        };

        // The earliest end of the backoffs of the databases that can't be used.
        let mut retry_after: Option<Duration> = None;
        let mut loading = false;
        for ((db, folders), result) in connections.iter().zip(results) {
            match result {
                None | Some(Ok(())) => {}
                Some(Err(err @ WorkspaceError::DatabaseConnectionError(_))) => {
                    loading |= matches!(
                        &err,
                        WorkspaceError::DatabaseConnectionError(error) if error.is_loading()
                    );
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
                Some(Err(err)) => return Err(err),
            }
        }
        Ok(CheckDatabaseConnectionResult {
            errors,
            retry_after_ms: retry_after
                .map(|retry| u64::try_from(retry.as_millis()).unwrap_or(u64::MAX)),
            loading,
        })
    }

    #[cfg(feature = "db")]
    fn check_schema(&self, params: CheckSchemaParams) -> Result<CheckSchemaResult, WorkspaceError> {
        let now = self.now();
        let settings = self.settings();
        let Some(db) = settings
            .get_settings_for_path(params.project_key, params.path.as_path())
            .map(|settings| settings.db.clone())
            .filter(|db| db.enable_connection)
        else {
            return Ok(CheckSchemaResult::default());
        };
        // The settings can change meanwhile.
        drop(settings);

        let key = ConnectionKey::from(&db);
        let mut state = self.lock_state(now);
        let check = self.step(&mut state, now, Event::CheckCatalog { key: key.clone() });
        let loaded = state.loaded_catalog(&key).cloned();
        let result = |state: &WorkspaceState, retry_after: Option<Duration>| CheckSchemaResult {
            catalog: state
                .loaded_catalog(&key)
                .map(|loaded| loaded.catalog.revision),
            retry_after_ms: retry_after
                .map(|retry| u64::try_from(retry.as_millis()).unwrap_or(u64::MAX).max(1)),
            database: ConnectionKey::id(&db),
        };
        let (Some(loaded), Some(_)) = (loaded.as_ref(), check) else {
            return Ok(result(&state, state.check_retry_after(now, &key)));
        };
        drop(state);

        let mut look = Look {
            workspace: self,
            key: &key,
            revision: loaded.catalog.revision,
            found: None,
        };
        let (change, took) = self.look_for_change(&db, loaded);
        if let CatalogChange::Reloaded(reloaded) = &change {
            // The first request with the new catalog doesn't have to index it.
            self.catalog_base(&reloaded.catalog);
        }
        let failed = matches!(change, CatalogChange::Unknown);
        look.found = Some((change, took));
        drop(look);
        let now = self.now();
        let state = self.state.lock();
        // Nothing else may ask again once the database is back.
        let retry_after = failed.then(|| state.check_retry_after(now, &key)).flatten();
        Ok(result(&state, retry_after))
    }

    #[cfg(not(feature = "db"))]
    fn check_schema(
        &self,
        _params: CheckSchemaParams,
    ) -> Result<CheckSchemaResult, WorkspaceError> {
        Ok(CheckSchemaResult::default())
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

        let Some((snapshot, provisional)) =
            self.request_catalog_or_outdated(settings, self.now(), false)?
        else {
            tracing::debug!(
                "No database connection or schema file available. Skipping completions."
            );
            return Ok(CompletionsResult::default());
        };

        match get_statement_for_completions(doc, params.position) {
            None => {
                tracing::debug!("No statement found.");
                Ok(CompletionsResult {
                    provisional,
                    ..CompletionsResult::default()
                })
            }
            Some((stmt, cst, plpgsql_slot)) => {
                let position = stmt.statement_offset(params.position);
                let request =
                    self.editor_request(params.project_key, &params.path, settings, snapshot, doc);
                let (snapshot, catalog) = self.catalog_before(&request, doc, &stmt);
                let search_path = settings
                    .map(|settings| settings.db.search_path.as_slice())
                    .unwrap_or_default();

                let items = pgls_completions::complete(pgls_completions::CompletionParams {
                    position,
                    schema: snapshot.as_ref(),
                    catalog: catalog.as_deref(),
                    search_path,
                    tree: &cst,
                    text: doc.sql(&stmt).to_string(),
                    function: stmt.function(),
                    plpgsql_slot,
                });

                self.charge_document_caches(&params.path, doc);
                Ok(CompletionsResult {
                    provisional,
                    ..CompletionsResult::in_document(items, &stmt)
                })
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

        let Some((snapshot, provisional)) =
            self.request_catalog_or_outdated(settings, self.now(), false)?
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
                    .flatten();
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
                Ok(OnHoverResult {
                    markdown_blocks,
                    provisional,
                })
            }
            None => Ok(OnHoverResult {
                provisional,
                ..Default::default()
            }),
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

        let Some(snapshot) = self.request_catalog(settings, self.now(), false)? else {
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

        let Some(snapshot) = self.request_catalog(settings, self.now(), false)? else {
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
        let Some((snapshot, provisional)) =
            self.request_catalog_or_outdated(settings, self.now(), true)?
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
        Ok(PullInlayHintsResult { hints, provisional })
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
        let Some((snapshot, provisional)) =
            self.request_catalog_or_outdated(settings, self.now(), true)?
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
        Ok(PullSemanticTokensResult {
            tokens,
            provisional,
        })
    }
}

// Two attributes, because clippy only exempts tests from the panic lints under a plain `cfg(test)`.
#[cfg(test)]
#[cfg(feature = "db")]
mod tests;
