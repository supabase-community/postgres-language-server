//! Drives the real [`WorkspaceState`] through the orders in which the shell can step a workspace's
//! events. The client's changes (opens, edits, closes, a settings change), requests, schema
//! changes and time passing happen in any order, and so do the returns of what requests do
//! without the lock: catalog loads (loaded, failed queries, failed connections) and database
//! checks (results, failed connections). A request steps the core as `WorkspaceServer`, the
//! shell, does, one choice each time it takes the lock: its snapshot, [`Event::Check`], the catalog
//! ([`Event::Connect`] and its status, or waiting for another request's load), the load's return,
//! and the check's return. What the shell's I/O returns is small fixed data, an empty catalog per
//! load and a result per checked statement: the core never looks into either, so only when they
//! arrive varies.
//!
//! [`World::explore`] tries every order within [`Bounds`], with a set of 64-bit fingerprints of
//! the core, the requests and the shell's pools. Checked after every step:
//! - W1: a document never gets settings older than ones it had, and every edit and read leaves it
//!   with the current ones. A read of a document that has them doesn't make it outdated (#1502),
//!   and every snapshot keeps the settings it took, whose migration tool its document has. A
//!   read pinned to the content of the last open or edit works on it, whatever settings changed
//!   since, and one pinned to an older content doesn't (#1538).
//! - W2: at most one catalog load is in flight. None starts while the connection, or the
//!   catalog's queries, failed with the same settings and their backoff holds.
//! - W3: the core's catalog was loaded by a load that started after the last schema change or
//!   invalidation, and a request never reads one whose load started before the request did.
//! - W4: a check's results are kept exactly if the document is still of the checked generation.
//! - W5, whenever no request has anything left to do: no request waits, no load is stuck in
//!   `Loading`, a connection that no settings use has neither state in the core nor pools, and
//!   pools that are kept have a deadline. Catalogs load on a request's first use (#1535), so a
//!   connection that the settings use may have none.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test should fail loudly on what it didn't expect"
)]

use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pgls_catalog::Snapshot;
use pgls_configuration::PartialConfiguration;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::migrations::PartialMigrationsConfiguration;
use pgls_fs::PgLSPath;
use pgls_migrations::MigrationTool;
use rustc_hash::{FxHashSet, FxHasher};

use super::StatementId;
use super::backoff::BackoffDurations;
use super::catalogs::{CatalogError, CatalogStatus, LoadId};
use super::connection_key::ConnectionKey;
use super::document_cache::{DatabaseResults, StatementDatabaseResult};
use super::state::{Effect, Event, FileSnapshot, WorkspaceState};
use crate::diagnostics::DatabaseConnectionError;
use crate::workspace::{ProjectKey, SchemaCacheScope, UpdateSettingsParams};

/// The most states an exploration visits; the bounds of the tests stay below.
const STATES_MAX: usize = 4_000_000;

/// The text of each version of a document: an edit adds a statement, the next one removes the
/// first, so that the results of a check move with the statement they belong to, or are dropped.
const TEXTS: [&str; 3] = ["select 1;\n", "select 1;\nselect 2;\n", "select 2;\n"];

/// What the client and the shell do at most: open each of `documents` documents `opens` times
/// and edit it up to `version`, change the settings `settings` times, send `requests` requests,
/// change the schema `schema_changes` times, and let time pass `waits` times.
#[derive(Clone, Copy, Debug)]
struct Bounds {
    documents: usize,
    opens: u32,
    version: i32,
    settings: u32,
    requests: usize,
    schema_changes: u32,
    waits: u32,
}

/// The settings of the project: the initial ones, and those a settings change applies.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum Configuration {
    /// A database, and dbmate's migrations.
    Initial,
    /// The same database, and plain migrations.
    Migrations,
    /// Another password for the same database: the connection is the same, with settings of
    /// another fingerprint.
    Password,
    /// No database, and plain migrations: no settings use the connection.
    NoDatabase,
}

impl Configuration {
    const CHANGES: [Configuration; 3] = [Self::Migrations, Self::Password, Self::NoDatabase];

    fn params(self, project_key: ProjectKey) -> UpdateSettingsParams {
        let database = PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            password: (self == Self::Password).then(|| "changed".to_string()),
            ..Default::default()
        };
        let tool = match self {
            Self::Initial | Self::Password => MigrationTool::Dbmate,
            Self::Migrations | Self::NoDatabase => MigrationTool::Plain,
        };
        UpdateSettingsParams {
            project_key,
            configuration: PartialConfiguration {
                db: (self != Self::NoDatabase).then_some(database),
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

/// How a catalog load returns.
#[derive(Clone, Copy, Debug)]
enum Load {
    Loaded,
    /// A query failed on a working connection.
    QueryFailed,
    ConnectionFailed,
}

impl Load {
    /// What the shell steps: the load's result, and the result of the connection.
    fn results(
        self,
    ) -> (
        Result<Arc<Snapshot>, CatalogError>,
        Result<(), DatabaseConnectionError>,
    ) {
        match self {
            Self::Loaded => (Ok(Arc::new(Snapshot::default())), Ok(())),
            Self::QueryFailed => {
                let error = DatabaseConnectionError {
                    message: "permission denied for table pg_proc".to_string(),
                    code: Some("42501".to_string()),
                    connection_failure: false,
                };
                (Err(CatalogError::Query(error.clone())), Err(error))
            }
            Self::ConnectionFailed => (
                Err(CatalogError::Unavailable),
                Err(Self::connection_failure()),
            ),
        }
    }

    fn connection_failure() -> DatabaseConnectionError {
        DatabaseConnectionError {
            message: "connection refused".to_string(),
            code: None,
            connection_failure: true,
        }
    }
}

/// Where a request is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// It took its snapshot, and steps [`Event::Check`] next.
    Started,
    /// The core let it check its document: it reads the catalog next.
    Checking,
    /// It waits for the catalog that another request loads, and reads it again once that load
    /// returns.
    Waiting,
    /// It loads the catalog, with `load` that started after `changes` schema changes.
    Loading {
        load: LoadId,
        changes: u32,
    },
    /// It checks its document, against the database if `database`.
    Running {
        database: bool,
    },
    Done,
}

/// A pull of a document's diagnostics that runs the database checks.
#[derive(Clone)]
struct Request {
    doc: usize,
    /// When it came in: all of its decisions use this time.
    now: Duration,
    /// The schema changes before it started.
    changes: u32,
    snapshot: FileSnapshot,
    generation: u64,
    /// The settings version and migration tool of its snapshot.
    settings_version: u64,
    tool: MigrationTool,
    /// The fingerprint of the settings of the connection, if its settings use one.
    fingerprint: Option<u64>,
    phase: Phase,
}

impl Request {
    /// What the checks find: a result for each statement of the document it read.
    fn results(&self) -> DatabaseResults {
        let doc = self.snapshot.document(None).unwrap();
        DatabaseResults::new(doc.top_level_statements().map(|(text, range)| {
            let result = StatementDatabaseResult {
                diagnostics: Vec::new(),
                plpgsql_checked: true,
            };
            (StatementId::new(text), range, result)
        }))
    }
}

#[derive(Clone, Copy, Debug)]
enum Choice {
    Open(usize),
    Change(usize),
    Close(usize),
    Configure(Configuration),
    Request(usize),
    SchemaChanged,
    Invalidate,
    /// The first backoff passes, while something is backed off.
    Retry,
    /// Time passes to the core's next deadline, and a use of a database steps [`Event::Timer`].
    Timer,
    /// The request steps [`Event::Check`].
    Check(usize),
    /// The request reads the catalog.
    Catalog(usize),
    /// The request's catalog load returns.
    Loaded(usize, Load),
    /// The request's check returns, its connection working or not.
    Returned(usize, bool),
}

/// The core, what the requests do, the pools of the shell, and what the checks need to know.
#[derive(Clone)]
struct World {
    state: WorkspaceState,
    project_key: ProjectKey,
    /// The connection of the initial settings, the only one.
    key: ConnectionKey,
    now: Duration,
    configuration: Configuration,
    configured: u32,
    /// How often each document was opened, and its version while it is open.
    opens: Vec<u32>,
    versions: Vec<Option<i32>>,
    /// The content generations that the opens and edits of each document returned, the last one
    /// current (W1). Not fingerprinted: they are history, as the trace is.
    contents: Vec<Vec<u64>>,
    requests: Vec<Request>,
    /// The schema changes and invalidations so far.
    changes: u32,
    waits: u32,
    /// Whether the shell holds pools of the connection.
    pools: bool,
    /// The newest settings version each document had (W1).
    settings_versions: Vec<Option<u64>>,
    /// The catalogs that loads returned, with the schema changes before each load started (W3).
    catalogs: Vec<(Arc<Snapshot>, u32)>,
    /// The fingerprint of the settings that the connection last failed with, until it works (W2).
    connection_failed_with: Option<u64>,
    /// The fingerprint of the settings that the catalog's queries last failed with (W2).
    query_failed_with: Option<u64>,
    /// The choices so far, for the report of a failure.
    trace: Vec<Choice>,
}

impl World {
    fn new(documents: usize) -> Self {
        let mut state = WorkspaceState::with_backoff(BackoffDurations::default());
        let project_key = state.register_project(PathBuf::new(), None);
        state
            .update_settings(Configuration::Initial.params(project_key), &mut Vec::new())
            .expect("valid settings");
        let key = ConnectionKey::from(&state.settings().get_settings(project_key).unwrap().db);
        Self {
            state,
            project_key,
            key,
            now: Duration::ZERO,
            configuration: Configuration::Initial,
            configured: 0,
            opens: vec![0; documents],
            versions: vec![None; documents],
            contents: vec![Vec::new(); documents],
            requests: Vec::new(),
            changes: 0,
            waits: 0,
            pools: false,
            settings_versions: vec![None; documents],
            catalogs: Vec::new(),
            connection_failed_with: None,
            query_failed_with: None,
            trace: Vec::new(),
        }
    }

    fn path(doc: usize) -> PgLSPath {
        PgLSPath::new(format!("2025030112000{doc}_migration.sql"))
    }

    fn text(version: i32) -> String {
        TEXTS[(version as usize - 1) % TEXTS.len()].to_string()
    }

    fn fingerprint(&self) -> u64 {
        // Loads and generations are only compared for equality: each is hashed as the index of
        // its first appearance.
        let mut loads: Vec<LoadId> = self.state.loading(&self.key).into_iter().collect();
        let mut generations: Vec<u64> = Vec::new();
        generations.extend(
            (0..self.opens.len())
                .filter_map(|doc| self.state.document(&Self::path(doc)))
                .map(|doc| doc.generation()),
        );
        for request in &self.requests {
            generations.push(request.generation);
            if let Phase::Loading { load, .. } = request.phase {
                loads.push(load);
            }
        }
        let rank = |generation: u64| generations.iter().position(|g| *g == generation);
        let load_rank = |load: LoadId| loads.iter().position(|l| *l == load);

        let mut state = FxHasher::default();
        self.state.fingerprint(&mut state, &generations, &loads);
        for request in &self.requests {
            if request.phase == Phase::Done {
                request.doc.hash(&mut state);
                continue;
            }
            let version = request.snapshot.document(None).unwrap().version();
            (request.doc, request.now, request.changes, version).hash(&mut state);
            (rank(request.generation), request.settings_version).hash(&mut state);
            (std::mem::discriminant(&request.tool), request.fingerprint).hash(&mut state);
            match request.phase {
                Phase::Loading { load, changes } => (load_rank(load), changes).hash(&mut state),
                Phase::Running { database } => database.hash(&mut state),
                _ => {}
            }
            std::mem::discriminant(&request.phase).hash(&mut state);
        }
        (self.now, self.configuration, self.configured).hash(&mut state);
        (&self.opens, &self.versions, self.changes, self.waits).hash(&mut state);
        (self.pools, &self.settings_versions).hash(&mut state);
        (self.connection_failed_with, self.query_failed_with).hash(&mut state);
        state.finish()
    }

    /// What the requests can do next, in a fixed order.
    fn server_choices(&self) -> Vec<Choice> {
        let mut choices = Vec::new();
        for (r, request) in self.requests.iter().enumerate() {
            match request.phase {
                Phase::Started => choices.push(Choice::Check(r)),
                Phase::Checking => choices.push(Choice::Catalog(r)),
                Phase::Loading { .. } => choices.extend(
                    [Load::Loaded, Load::QueryFailed, Load::ConnectionFailed]
                        .map(|load| Choice::Loaded(r, load)),
                ),
                Phase::Running { database } => {
                    choices.push(Choice::Returned(r, true));
                    if database {
                        choices.push(Choice::Returned(r, false));
                    }
                }
                Phase::Waiting | Phase::Done => {}
            }
        }
        choices
    }

    /// What the client and the shell can do next within `bounds`, in a fixed order.
    fn client_choices(&self, bounds: Bounds) -> Vec<Choice> {
        let mut choices = Vec::new();
        for doc in 0..bounds.documents {
            match self.versions[doc] {
                None if self.opens[doc] < bounds.opens => choices.push(Choice::Open(doc)),
                None => {}
                Some(version) => {
                    if version < bounds.version {
                        choices.push(Choice::Change(doc));
                    }
                    choices.push(Choice::Close(doc));
                    if self.requests.len() < bounds.requests {
                        choices.push(Choice::Request(doc));
                    }
                }
            }
        }
        if self.configured < bounds.settings {
            choices.extend(Configuration::CHANGES.map(Choice::Configure));
        }
        if self.changes < bounds.schema_changes {
            choices.extend([Choice::SchemaChanged, Choice::Invalidate]);
        }
        if self.waits < bounds.waits {
            // Time passing without a backoff only moves the deadlines, which `Timer` reaches.
            if matches!(
                self.state.catalog(&self.key, self.now),
                CatalogStatus::Unavailable(_) | CatalogStatus::Failed(_)
            ) {
                choices.push(Choice::Retry);
            }
            if self.state.next_deadline().is_some() {
                choices.push(Choice::Timer);
            }
        }
        choices
    }

    /// Runs `check` on the world, and reports the choices that led to it if it fails.
    fn checked(&mut self, check: impl FnOnce(&mut Self)) {
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| check(self))) {
            eprintln!("after {} choices: {:?}", self.trace.len(), self.trace);
            resume_unwind(panic);
        }
    }

    fn apply(&mut self, choice: Choice) {
        self.trace.push(choice);
        self.checked(|world| {
            world.choose(choice);
            world.check();
        });
    }

    fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Open(doc) => {
                self.opens[doc] += 1;
                self.versions[doc] = Some(1);
                let (content, replaced) =
                    self.state
                        .open(self.project_key, Self::path(doc), Self::text(1), 1);
                drop(replaced);
                self.contents[doc].push(content);
            }
            Choice::Change(doc) => {
                let version = self.versions[doc].unwrap() + 1;
                self.versions[doc] = Some(version);
                let path = Self::path(doc);
                let (content, stale) =
                    self.state
                        .change(self.project_key, &path, Self::text(version), version);
                drop(stale);
                self.contents[doc].push(content);
                self.check_current_settings(doc);
            }
            Choice::Close(doc) => {
                self.versions[doc] = None;
                drop(self.state.close(&Self::path(doc)));
            }
            Choice::Configure(configuration) => {
                self.configured += 1;
                self.configuration = configuration;
                let mut effects = Vec::new();
                self.state
                    .update_settings(configuration.params(self.project_key), &mut effects)
                    .expect("valid settings");
                assert!(self.run(effects).is_none());
            }
            Choice::Request(doc) => self.request(doc),
            Choice::SchemaChanged => {
                self.changes += 1;
                let key = self.key.clone();
                assert!(
                    self.step(self.now, Event::SchemaMayHaveChanged { key })
                        .is_none()
                );
            }
            Choice::Invalidate => {
                self.changes += 1;
                let scope = SchemaCacheScope::Connections;
                assert!(
                    self.step(self.now, Event::InvalidateCatalog { scope })
                        .is_none()
                );
            }
            Choice::Retry => {
                self.waits += 1;
                self.now += BackoffDurations::default().initial;
            }
            Choice::Timer => {
                self.waits += 1;
                self.now = self.now.max(self.state.next_deadline().unwrap());
                assert!(self.step(self.now, Event::Timer).is_none());
            }
            Choice::Check(r) => self.check_document(r),
            Choice::Catalog(r) => self.catalog(r),
            Choice::Loaded(r, load) => self.loaded(r, load),
            Choice::Returned(r, ok) => self.returned(r, ok),
        }
    }

    /// Steps `event` at `now`, and does what the shell does with its effects under the lock.
    /// Returns the effect to do without it, as [`super::WorkspaceServer`] does.
    fn step(&mut self, now: Duration, event: Event) -> Option<Effect> {
        let mut effects = Vec::new();
        self.state.step(now, event, &mut effects);
        self.run(effects)
    }

    fn run(&mut self, effects: Vec<Effect>) -> Option<Effect> {
        let mut request = None;
        for effect in effects {
            match effect {
                Effect::DropConnection { .. } => self.pools = false,
                effect => {
                    assert!(request.is_none(), "two effects for a request");
                    request = Some(effect);
                }
            }
        }
        request
    }

    /// A request of the document `doc` takes its snapshot.
    fn request(&mut self, doc: usize) {
        let path = Self::path(doc);
        let before = self.state.document(&path).unwrap();
        drop(self.state.refresh(self.project_key, &path));
        let snapshot = self.state.snapshot(&path);
        let generation = snapshot.document(None).unwrap().generation();
        // W1, #1502: a read of a document that has the current settings keeps it current.
        assert_eq!(
            before.generation() == generation,
            before.has_migration_tool_of(self.project_key, self.state.settings_version()),
            "W1: a read made a document with the current settings outdated, or kept one without them"
        );
        self.check_current_settings(doc);
        let contents = &self.contents[doc];
        for (index, &content) in contents.iter().enumerate() {
            assert_eq!(
                snapshot.document(Some(content)).is_ok(),
                index + 1 == contents.len(),
                "W1: a read pinned to the last content failed, or one pinned to an older one worked"
            );
        }

        let settings = snapshot
            .settings_for(self.project_key, path.as_path())
            .unwrap();
        let tool = settings
            .migrations
            .as_ref()
            .map(|migrations| migrations.tool)
            .unwrap_or_default();
        let fingerprint = settings.db.enable_connection.then(|| {
            assert_eq!(ConnectionKey::from(&settings.db), self.key);
            ConnectionKey::fingerprint(&settings.db)
        });
        self.requests.push(Request {
            doc,
            now: self.now,
            changes: self.changes,
            generation,
            settings_version: self.state.settings_version(),
            tool,
            fingerprint,
            snapshot,
            phase: Phase::Started,
        });
    }

    /// The request `r` steps [`Event::Check`].
    fn check_document(&mut self, r: usize) {
        let request = &self.requests[r];
        let now = request.now;
        let check = Event::Check {
            path: Self::path(request.doc),
            generation: request.generation,
        };
        self.requests[r].phase = match self.step(now, check) {
            Some(Effect::CheckDatabase { .. }) => Phase::Checking,
            None => Phase::Done,
            Some(effect) => panic!("unexpected {effect:?}"),
        };
    }

    /// The request `r` reads the catalog: it steps [`Event::Connect`] at its time, after
    /// [`Event::Timer`] if a deadline passed, and reads the status, under one lock.
    fn catalog(&mut self, r: usize) {
        let (now, changes) = (self.requests[r].now, self.requests[r].changes);
        let Some(fingerprint) = self.requests[r].fingerprint else {
            self.requests[r].phase = Phase::Running { database: false };
            return;
        };
        let key = self.key.clone();
        if self
            .state
            .next_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            assert!(self.step(now, Event::Timer).is_none());
        }
        let before = self.state.catalog(&key, now);
        let connect = Event::Connect {
            key: key.clone(),
            fingerprint,
            catalog: true,
        };
        let load = match self.step(now, connect) {
            Some(Effect::LoadCatalog { load, .. }) => {
                assert!(
                    self.requests
                        .iter()
                        .all(|request| !matches!(request.phase, Phase::Loading { .. })),
                    "W2: a second load of the catalog in flight"
                );
                let failed_with = match before {
                    CatalogStatus::Unavailable(_) => self.connection_failed_with,
                    CatalogStatus::Failed(_) => self.query_failed_with,
                    _ => None,
                };
                assert_ne!(
                    failed_with,
                    Some(fingerprint),
                    "W2: a load during the backoff of the settings it failed with"
                );
                self.pools = true;
                Some(load)
            }
            None => None,
            Some(effect) => panic!("unexpected {effect:?}"),
        };
        self.requests[r].phase = match (self.state.catalog(&key, now), load) {
            (CatalogStatus::Loading, Some(load)) => Phase::Loading {
                load,
                changes: self.changes,
            },
            (CatalogStatus::Unavailable(_) | CatalogStatus::Failed(_), None) => {
                Phase::Running { database: false }
            }
            (CatalogStatus::Loaded(catalog), None) => {
                let started = self
                    .catalogs
                    .iter()
                    .find(|(loaded, _)| Arc::ptr_eq(loaded, &catalog))
                    .map(|(_, started)| *started);
                assert!(
                    started.is_some_and(|started| started >= changes),
                    "W3: a request read a catalog whose load started before the schema changes before it"
                );
                // The checks take the pools.
                self.pools = true;
                Phase::Running { database: true }
            }
            (CatalogStatus::Loading, None) => Phase::Waiting,
            (status, load) => panic!("unexpected {status:?} with {load:?}"),
        };
    }

    /// The catalog load of the request `r` returns: the shell steps its result and the
    /// connection's under one lock, at the time it returned, and wakes the requests that wait.
    fn loaded(&mut self, r: usize, outcome: Load) {
        let Phase::Loading { load, changes } = self.requests[r].phase else {
            unreachable!("only a loading request's load returns");
        };
        let fingerprint = self.requests[r].fingerprint.unwrap();
        let (result, connection) = outcome.results();
        if let Ok(catalog) = &result {
            self.catalogs.push((Arc::clone(catalog), changes));
        }
        if let Err(CatalogError::Query(_)) = &result {
            self.query_failed_with = Some(fingerprint);
        }
        let key = self.key.clone();
        let loaded = Event::CatalogLoaded { key, load, result };
        assert!(self.step(self.now, loaded).is_none());
        self.connection_result(fingerprint, connection);

        for request in &mut self.requests {
            if request.phase == Phase::Waiting {
                request.phase = Phase::Checking;
            }
        }
        // The request that loaded it checks with what it loaded, also if the core dropped it.
        self.requests[r].phase = Phase::Running {
            database: matches!(outcome, Load::Loaded),
        };
    }

    /// Steps the result of an operation on the connection with the settings of `fingerprint`.
    fn connection_result(&mut self, fingerprint: u64, result: Result<(), DatabaseConnectionError>) {
        match &result {
            Ok(()) => self.connection_failed_with = None,
            Err(error) if error.connection_failure => {
                self.connection_failed_with = Some(fingerprint);
            }
            Err(_) => {}
        }
        let key = self.key.clone();
        let event = Event::ConnectionResult {
            key,
            fingerprint,
            result,
        };
        assert!(self.step(self.now, event).is_none());
    }

    /// The check of the request `r` returns. The connection's result and the results are two
    /// steps in the shell, but they change disjoint parts of the core (the connections, and the
    /// document), so any step between them is equivalent to one before both.
    fn returned(&mut self, r: usize, ok: bool) {
        let Phase::Running { database } = self.requests[r].phase else {
            unreachable!("only a running request's check returns");
        };
        if database {
            let fingerprint = self.requests[r].fingerprint.unwrap();
            let result = if ok {
                Ok(())
            } else {
                Err(Load::connection_failure())
            };
            self.connection_result(fingerprint, result);
        }
        let request = &self.requests[r];
        let results = if database && ok {
            request.results()
        } else {
            DatabaseResults::default()
        };
        let (now, generation, path) = (request.now, request.generation, Self::path(request.doc));
        // Held across the step, so that a change copies the document.
        let before = self.state.document(&path);
        let checked = Event::DatabaseChecked {
            path: path.clone(),
            generation,
            results,
        };
        assert!(self.step(now, checked).is_none());
        if let (Some(before), Some(after)) = (before, self.state.document(&path)) {
            assert_eq!(
                !Arc::ptr_eq(&before, &after),
                before.generation() == generation,
                "W4: results kept for another generation, or dropped for their own"
            );
        }
        self.requests[r].phase = Phase::Done;
    }

    /// W1: the open document `doc` has the current settings.
    fn check_current_settings(&self, doc: usize) {
        let doc = self.state.document(&Self::path(doc)).unwrap();
        assert!(
            doc.has_migration_tool_of(self.project_key, self.state.settings_version()),
            "W1: a change or read left a document with older settings"
        );
    }

    /// The invariants that hold after every step.
    fn check(&mut self) {
        for doc in 0..self.opens.len() {
            if let Some(document) = self.state.document(&Self::path(doc)) {
                let version = document.settings_version();
                assert!(
                    self.settings_versions[doc].is_none_or(|had| had <= version),
                    "W1: a document got older settings than it had"
                );
                self.settings_versions[doc] = Some(version);
            }
        }
        for request in &self.requests {
            let doc = request.snapshot.document(None).unwrap();
            let path = Self::path(request.doc);
            let tool = request
                .snapshot
                .settings_for(self.project_key, path.as_path())
                .and_then(|settings| settings.migrations.as_ref().map(|m| m.tool))
                .unwrap_or_default();
            assert!(
                doc.settings_version() == request.settings_version
                    && doc.migration_tool() == request.tool
                    && tool == request.tool,
                "W1: a snapshot's settings or its document's changed"
            );
        }
        if let CatalogStatus::Loaded(catalog) = self.state.catalog(&self.key, self.now) {
            let started = self
                .catalogs
                .iter()
                .find(|(loaded, _)| Arc::ptr_eq(loaded, &catalog))
                .map(|(_, started)| *started);
            assert_eq!(
                started,
                Some(self.changes),
                "W3: the core's catalog was loaded before a schema change"
            );
        }
    }

    /// W5: what holds when no request has anything left to do.
    fn check_quiescent(&mut self) {
        assert!(
            self.requests
                .iter()
                .all(|request| request.phase == Phase::Done),
            "W5: a request waits for a load that isn't in flight"
        );
        assert_eq!(self.state.loading(&self.key), None, "W5: a load is stuck");
        if self.configuration == Configuration::NoDatabase {
            assert_eq!(
                self.state.connection_count(),
                0,
                "W5: the core keeps a connection that no settings use"
            );
            assert!(
                !self.pools,
                "W5: pools of a connection that no settings use"
            );
        }
        assert!(
            !self.pools || self.state.next_deadline().is_some(),
            "W5: pools without a deadline"
        );
    }

    /// Explores every order within `bounds`. Returns the states visited.
    fn explore(bounds: Bounds) -> usize {
        let world = World::new(bounds.documents);
        let mut seen = FxHashSet::from_iter([world.fingerprint()]);
        let mut stack = vec![world];
        while let Some(mut world) = stack.pop() {
            let server = world.server_choices();
            if server.is_empty() {
                world.checked(Self::check_quiescent);
            }
            let mut choices: Vec<_> = server
                .into_iter()
                .chain(world.client_choices(bounds))
                .collect();
            // The last choice takes the world itself.
            let last = choices.pop();
            let mut successor = |mut next: World, choice| {
                next.apply(choice);
                if seen.insert(next.fingerprint()) {
                    assert!(seen.len() <= STATES_MAX, "more than {STATES_MAX} states");
                    stack.push(next);
                }
            };
            for choice in choices {
                successor(world.clone(), choice);
            }
            if let Some(choice) = last {
                successor(world, choice);
            }
        }
        seen.len()
    }
}

mod tests {
    use super::{Bounds, World};

    fn explore(bounds: Bounds) {
        let start = std::time::Instant::now();
        let states = World::explore(bounds);
        println!("{bounds:?}: {states} states in {:?}", start.elapsed());
    }

    /// Two requests on one document that changes once, a schema change or invalidation, and time
    /// passing twice: the catalog's loads, failures, backoffs and idle deadlines.
    #[test]
    fn every_order_of_requests_while_the_schema_changes() {
        explore(Bounds {
            documents: 1,
            opens: 1,
            version: 2,
            settings: 0,
            requests: 2,
            schema_changes: 1,
            waits: 2,
        });
    }

    /// Two requests on one document that changes once, a settings change, and time passing once:
    /// requests with the settings from before the change, and the connections it drops.
    #[test]
    fn every_order_of_requests_while_the_settings_change() {
        explore(Bounds {
            documents: 1,
            opens: 1,
            version: 2,
            settings: 1,
            requests: 2,
            schema_changes: 0,
            waits: 1,
        });
    }

    /// One document opened twice and changed once per open, two settings changes and a read:
    /// which settings documents and snapshots get.
    #[test]
    fn every_order_of_edits_reads_and_settings_changes() {
        explore(Bounds {
            documents: 1,
            opens: 2,
            version: 2,
            settings: 2,
            requests: 1,
            schema_changes: 0,
            waits: 0,
        });
    }

    /// The first two together.
    #[test]
    #[ignore]
    fn every_order_of_requests_while_the_schema_and_settings_change() {
        explore(Bounds {
            documents: 1,
            opens: 1,
            version: 2,
            settings: 1,
            requests: 2,
            schema_changes: 1,
            waits: 2,
        });
    }
}
