//! The seeded simulation with faults: a long random walk of the [`World`] whose live workspace is
//! a real [`WorkspaceServer`] that talks to simulated databases ([`SimulatedDatabase`]) on a
//! simulated clock. The databases answer with what the test database answered once
//! ([`RECORDING`]); only the orders, the faults and the time are the walk's choice. A
//! [`Picker`] makes every choice, from a seed or from the bytes of a fuzz input, so that the
//! seed or the bytes alone reproduce a failure.
//!
//! Beyond the client of the scheduler's random mode, on more documents, the walk changes the
//! settings of two projects and of a nested folder, removes and adds one project, points them at
//! two databases, breaks and repairs those, executes statements that change their schema, migrates them outside of the editor,
//! invalidates the catalogs, sets and clears the catalog from JSON, and lets time pass across the
//! backoffs and idle deadlines. While the shell waits for a database, the walk does up to
//! [`INTERLEAVED_MAX`] other choices (see [`SimulatedDatabase::set_hook`]): a run, a request or
//! the session's steps in the middle of a catalog load or a statement.
//!
//! Checked after every step: the scheduler's checks of the session (I1, I2, I9, I10, a document
//! has the same generation in the session and the workspace, and I9 on the live workspace for a
//! request's read) and the invariants of the
//! workspace's core that hold whatever the shell does (W1, W3, see
//! [`WorkspaceServer::check_core`]), and that at most one catalog load of a database is in flight
//! (W2, by the simulated database). At every settle, which repairs
//! the databases, saves every open document, lets the backoffs pass and waits until nothing is
//! left to do: what the client shows of every open document is what a fresh session and
//! workspace with healthy databases publish (I5, so no document is left stale while its
//! database is reachable), and W5.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test should fail loudly on what it didn't expect"
)]

use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use pgls_configuration::StringSet;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::typecheck::PartialTypecheckConfiguration;
use pgls_configuration::{PartialConfiguration, PartialLinterConfiguration};
use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::Workspace;
use pgls_workspace::WorkspaceError;
use pgls_workspace::features::code_actions::ExecuteStatementParams;
use pgls_workspace::features::inlay_hints::PullInlayHintsParams;
use pgls_workspace::workspace::maintenance::{DatabaseId, Driver, Job, SchemaState};
use pgls_workspace::workspace::server::simulated::{
    CoreChecks, Fault, Recording, SimulatedDatabase,
};
use pgls_workspace::workspace::server::{BackoffDurations, Clock, WorkspaceServer};
use pgls_workspace::workspace::{
    GetFileContentParams, InvalidateSnapshotParams, NestedSettingsParams, ProjectKey,
    RegisterProjectFolderParams, SnapshotScope, StatementId, UnregisterProjectFolderParams,
    UpdateNestedSettingsParams, UpdateSettingsParams,
};
use tower_lsp_server::ls_types::Uri;

use super::{Choice, Message, Request, Server, SplitMix64, Workspaces, World};
use crate::session::document_path;
use crate::testing::simulation::{SNIPPETS, STATEMENTS};

/// What the simulated databases answer, recorded by `record_the_simulated_database`.
const RECORDING: &[u8] = include_bytes!("faults.json.gz");

/// The schemas the simulated databases can have: a fresh database, and one with the table of the
/// statements, made by running each one's statements after those of the ones before.
const SCHEMAS: [&[&str]; 2] = [&[], &["create table t (id int primary key, name text);"]];

/// The statements that change a schema into another when the walk executes them, see
/// [`Recording::record`].
const EXECUTIONS: [(usize, &str, usize); 2] = [
    (0, "create table t (id int primary key, name text);", 1),
    (1, "drop table t;", 0),
];

/// Statements whose diagnostics depend on the table: typecheck errors once it exists.
const DATABASE_STATEMENTS: &[&str] = &[
    "insert into t values ('x', 'y');\n",
    "select id from t group by name;\n",
];

/// The names of the simulated databases.
const DATABASES: [&str; 2] = ["a", "b"];

/// The folders of the two projects, and the nested folder of the first, whose configuration
/// file can point at another database.
const PROJECTS: [&str; 2] = ["a", "b"];
const NESTED: &str = "a/nested";

/// The folders of the documents, in turn: each project, the nested folder, and the root, which
/// belongs to the project without a folder.
const DOCUMENT_FOLDERS: [&str; 4] = ["a", "a/nested", "b", ""];

/// The settings a project or the nested folder can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Settings {
    /// The index of the database in [`DATABASES`], if the connection is enabled.
    database: Option<usize>,
    linter: bool,
    /// Whether the typecheck runs.
    checks: bool,
}

impl Settings {
    const ALL: [Settings; 6] = [
        Settings {
            database: Some(0),
            linter: true,
            checks: true,
        },
        Settings {
            database: Some(1),
            linter: true,
            checks: true,
        },
        Settings {
            database: None,
            linter: true,
            checks: true,
        },
        Settings {
            database: Some(0),
            linter: false,
            checks: true,
        },
        Settings {
            database: Some(1),
            linter: true,
            checks: false,
        },
        Settings {
            database: Some(0),
            linter: true,
            checks: false,
        },
    ];

    fn configuration(self) -> PartialConfiguration {
        let mut configuration = PartialConfiguration::init();
        configuration.db = Some(match self.database {
            Some(database) => PartialDatabaseConfiguration {
                host: Some("127.0.0.1".to_string()),
                database: Some(DATABASES[database].to_string()),
                // A request that waits for another one's catalog load gives up at once: the load
                // returns only after the walk's choices during it, on the same thread.
                conn_timeout_secs: Some(0),
                allow_statement_executions_against: Some(StringSet::from_iter(["*".to_string()])),
                ..Default::default()
            },
            None => PartialDatabaseConfiguration {
                disable_connection: Some(true),
                ..Default::default()
            },
        });
        configuration.linter = Some(PartialLinterConfiguration {
            enabled: Some(self.linter),
            ..Default::default()
        });
        configuration.typecheck = Some(PartialTypecheckConfiguration {
            enabled: Some(self.checks),
        });
        configuration
    }
}

/// The time a [`Act::Wait`] lets pass: a moment, the first and the longest backoff, and past the
/// idle deadlines of the pools and the catalogs.
const WAITS: [Duration; 5] = [
    Duration::from_millis(1),
    Duration::from_secs(5),
    Duration::from_secs(60),
    Duration::from_secs(5 * 60 + 1),
    Duration::from_secs(30 * 60 + 1),
];

/// The backoffs of the workspace, the production ones.
const BACKOFF: BackoffDurations = BackoffDurations {
    initial: Duration::from_secs(5),
    max: Duration::from_secs(60),
    refused: Duration::from_secs(2),
    look: Duration::from_secs(3),
};

/// The most statements a document opens with.
const OPEN_STATEMENTS_MAX: usize = 4;

/// The most characters an edit replaces.
const EDIT_LENGTH_MAX: usize = 8;

/// The most choices the walk does while the shell waits for a database. The hook isn't called
/// for the operations they start, so they don't nest further.
const INTERLEAVED_MAX: usize = 3;

/// The most choices of a settle until nothing is left to do. A settle starts at most a run and
/// a publish per document and a poll per change, so a few hundred suffice.
const SETTLE_STEPS_MAX: usize = 10_000;

/// What the client, the configuration, the databases and the clock do. The numbers are indices
/// into the lists they name, modulo their lengths, and a document is skipped if it is closed or,
/// for an open, open already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// Opens a document with up to [`OPEN_STATEMENTS_MAX`] statements of [`Faults::statements`].
    Open {
        doc: usize,
        statements: [u8; OPEN_STATEMENTS_MAX],
        count: u8,
    },
    /// Replaces up to [`EDIT_LENGTH_MAX`] characters with a statement or a snippet.
    Edit {
        doc: usize,
        start: u16,
        length: u8,
        insert: u8,
    },
    Save(usize),
    Close(usize),
    /// Takes a snapshot of a document for a request, which reads its inlay hints later.
    Request(usize),
    /// Gives a project other settings.
    Configure {
        project: usize,
        settings: usize,
    },
    /// Gives the nested folder settings of its own, or removes them.
    Nest(Option<usize>),
    /// Removes or adds the second project.
    ToggleProject,
    Fault {
        database: usize,
        fault: Fault,
    },
    Wait(usize),
    /// Executes a statement of [`EXECUTIONS`] of a document, or of the next one that has it.
    Execute {
        doc: usize,
        execution: usize,
    },
    Invalidate(SnapshotScope),
    /// A migration outside of the editor gives a database another schema.
    Migrate {
        database: usize,
        schema: usize,
    },
    /// Sets or clears the catalog from JSON.
    SchemaJson(bool),
}

/// Where the choices of the walk come from: a seed, or the bytes of a fuzz input, after which
/// every choice is the first.
pub(super) enum Picker {
    Seeded(SplitMix64),
    Bytes { bytes: Vec<u8>, at: usize },
}

impl Picker {
    /// A number below `n`, which is at least 1.
    fn pick(&mut self, n: usize) -> usize {
        match self {
            Picker::Seeded(random) => (random.next() % n as u64) as usize,
            Picker::Bytes { bytes, at } => {
                let width = if n > 256 { 2 } else { 1 };
                let mut value = 0usize;
                for _ in 0..width {
                    value = (value << 8) | usize::from(bytes.get(*at).copied().unwrap_or(0));
                    *at += 1;
                }
                value % n
            }
        }
    }

    /// Whether a fuzz input has no bytes left.
    fn exhausted(&self) -> bool {
        match self {
            Picker::Seeded(_) => false,
            Picker::Bytes { bytes, at } => *at >= bytes.len(),
        }
    }

    fn act(&mut self, documents: usize, statements: usize) -> Act {
        let doc = self.pick(documents);
        // Edits are the most frequent.
        match self.pick(21) {
            0..=2 => Act::Open {
                doc,
                statements: std::array::from_fn(|_| self.pick(statements) as u8),
                count: 1 + self.pick(OPEN_STATEMENTS_MAX) as u8,
            },
            3..=7 => Act::Edit {
                doc,
                start: self.pick(512) as u16,
                length: self.pick(EDIT_LENGTH_MAX + 1) as u8,
                insert: self.pick(statements + SNIPPETS.len()) as u8,
            },
            8 => Act::Save(doc),
            9 => Act::Close(doc),
            10 => Act::Request(doc),
            11 => Act::Configure {
                project: self.pick(PROJECTS.len()),
                settings: self.pick(Settings::ALL.len()),
            },
            12 => Act::Nest((self.pick(2) == 0).then(|| self.pick(Settings::ALL.len()))),
            13 => Act::ToggleProject,
            14 | 15 => Act::Fault {
                database: self.pick(DATABASES.len()),
                fault: [
                    Fault::None,
                    Fault::Refused,
                    Fault::TimedOut,
                    Fault::Denied,
                    Fault::Terminated,
                ][self.pick(5)],
            },
            16 | 17 => Act::Wait(self.pick(WAITS.len())),
            18 => Act::Execute {
                doc,
                execution: self.pick(EXECUTIONS.len()),
            },
            19 => Act::Migrate {
                database: self.pick(DATABASES.len()),
                schema: self.pick(SCHEMAS.len()),
            },
            _ => match self.pick(3) {
                0 => Act::Invalidate(SnapshotScope::Connections),
                1 => Act::Invalidate(SnapshotScope::All),
                _ => Act::SchemaJson(self.pick(2) == 0),
            },
        }
    }
}

/// The databases, the clock and the projects of the walk, see [`Workspaces::faults`].
pub(super) struct Faults {
    clock: Clock,
    /// The live workspace's databases, which the walk breaks, and the scratch workspace's, which
    /// get the live ones' schemas before a fresh analysis.
    live: Arc<SimulatedDatabase>,
    scratch: Arc<SimulatedDatabase>,
    /// The keys of the projects in the live and the scratch workspace.
    keys: [[ProjectKey; 2]; 2],
    settings: [Settings; 2],
    /// Whether the second project is registered.
    second: bool,
    /// Incremented whenever the settings change, for the cache of fresh analyses.
    version: u64,
    checks: CoreChecks,
    /// The session's connection to the live workspace's databases.
    driver: Box<dyn Driver>,
    /// Whether the live workspace called the driver's callback since the last poll.
    woken: Arc<AtomicBool>,
    /// The retries in flight.
    retries: Vec<Job>,
}

impl Faults {
    /// The recording, read once.
    fn recording() -> Arc<Recording> {
        static RECORDING_READ: OnceLock<Arc<Recording>> = OnceLock::new();
        Arc::clone(RECORDING_READ.get_or_init(|| {
            let mut json = String::new();
            flate2::read::GzDecoder::new(RECORDING)
                .read_to_string(&mut json)
                .expect("the recording is gzipped");
            Arc::new(serde_json::from_str(&json).expect("the recording is valid"))
        }))
    }

    /// The statements of the documents.
    fn statements() -> Vec<&'static str> {
        STATEMENTS
            .iter()
            .chain(DATABASE_STATEMENTS)
            .copied()
            .collect()
    }

    fn folder(folder: &str) -> PathBuf {
        document_path(&Server::uri(folder))
    }

    /// The key of the cache of a fresh analysis of `text` in document `doc`: the settings, the
    /// schemas, the document's folder and the text. Gives the scratch workspace's databases the
    /// live ones' schemas first.
    pub(super) fn fresh_key(
        &mut self,
        scratch: &WorkspaceServer,
        doc: usize,
        text: &str,
    ) -> String {
        let schemas = DATABASES.map(|database| self.live.schema(database));
        for (database, schema) in DATABASES.iter().zip(schemas) {
            if self.scratch.schema(database) != schema {
                self.scratch.set_schema(database, schema);
                scratch
                    .invalidate_snapshot(InvalidateSnapshotParams {
                        scope: SnapshotScope::Connections,
                    })
                    .unwrap();
            }
        }
        format!("{}/{schemas:?}/{doc}/{text}", self.version)
    }

    /// What the walk set up, for the report of a failure.
    fn describe(&self) -> String {
        let schemas = DATABASES.map(|database| self.live.schema(database));
        format!(
            "settings {:?}, second project {}, schemas {schemas:?}",
            self.settings, self.second
        )
    }

    pub(super) fn recheck(&self, database: DatabaseId) {
        self.driver.recheck(database);
    }

    /// Checks the invariants of the live workspace's core after a step, see
    /// [`WorkspaceServer::check_core`].
    pub(super) fn check_core(&mut self, live: &WorkspaceServer) {
        live.check_core(&mut self.checks);
    }
}

impl Workspaces {
    /// The workspaces of the walk on `documents` documents, with the projects' first settings.
    fn with_faults(documents: usize) -> Self {
        let clock = Clock::default();
        let recording = Faults::recording();
        let live_database = Arc::new(SimulatedDatabase::new(
            Arc::clone(&recording),
            BACKOFF,
            clock.clone(),
        ));
        // The scratch workspace's clock stays at the start: its databases never fail.
        let scratch_database =
            Arc::new(SimulatedDatabase::new(recording, BACKOFF, Clock::default()));
        let workspace = |database: &Arc<SimulatedDatabase>| {
            let workspace = Arc::new(WorkspaceServer::simulated(Arc::clone(database)));
            let folderless = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .unwrap();
            let keys = PROJECTS.map(|project| {
                workspace
                    .register_project_folder(RegisterProjectFolderParams {
                        path: Some(Faults::folder(project)),
                        real_path: None,
                    })
                    .unwrap()
            });
            (workspace, folderless, keys)
        };
        let (live, live_folderless, live_keys) = workspace(&live_database);
        let (scratch, scratch_folderless, scratch_keys) = workspace(&scratch_database);
        let woken = Arc::new(AtomicBool::new(false));
        let is_woken = Arc::clone(&woken);
        let on_change = move || is_woken.store(true, Ordering::Relaxed);
        let driver = Arc::clone(&live).maintenance(Box::new(on_change)).unwrap();
        let mut workspaces = Self {
            uris: (0..documents)
                .map(|doc| {
                    let folder = DOCUMENT_FOLDERS[doc % DOCUMENT_FOLDERS.len()];
                    let separator = if folder.is_empty() { "" } else { "/" };
                    Server::uri(&format!("{folder}{separator}doc{doc}.sql"))
                })
                .collect(),
            live: Some((live, live_folderless)),
            scratch: (scratch, scratch_folderless),
            faults: Some(Faults {
                clock,
                live: live_database,
                scratch: scratch_database,
                keys: [live_keys, scratch_keys],
                settings: [Settings::ALL[0], Settings::ALL[1]],
                second: true,
                version: 0,
                checks: CoreChecks::default(),
                driver,
                woken,
                retries: Vec::new(),
            }),
            fresh: Default::default(),
            results: Vec::new(),
            analyses: Default::default(),
        };
        for project in 0..PROJECTS.len() {
            workspaces.configure(project, Settings::ALL[project]);
        }
        workspaces
    }

    /// The live and the scratch workspace.
    fn both(&self) -> [&WorkspaceServer; 2] {
        [&self.live.as_ref().unwrap().0, &self.scratch.0]
    }

    fn faults(&mut self) -> &mut Faults {
        self.faults.as_mut().unwrap()
    }

    /// Gives `project` `settings` in both workspaces.
    fn configure(&mut self, project: usize, settings: Settings) {
        let faults = self.faults.as_ref().unwrap();
        let (keys, registered) = (faults.keys, project == 0 || faults.second);
        for (index, workspace) in self.both().into_iter().enumerate() {
            if !registered {
                continue;
            }
            workspace
                .update_settings(UpdateSettingsParams {
                    project_key: keys[index][project],
                    configuration: settings.configuration(),
                    gitignore_matches: vec![],
                    vcs_base_path: None,
                    workspace_directory: Some(Faults::folder(PROJECTS[project])),
                    replace: true,
                })
                .unwrap();
        }
        let faults = self.faults();
        faults.settings[project] = settings;
        faults.version += 1;
    }

    /// Gives the nested folder `settings`, or removes its configuration file.
    fn nest(&mut self, settings: Option<Settings>) {
        let keys = self.faults.as_ref().unwrap().keys;
        for (index, workspace) in self.both().into_iter().enumerate() {
            let nested = settings
                .map(|settings| NestedSettingsParams {
                    directory: Faults::folder(NESTED),
                    configuration: settings.configuration(),
                    vcs_base_path: None,
                    gitignore_matches: vec![],
                })
                .into_iter()
                .collect();
            workspace
                .update_nested_settings(UpdateNestedSettingsParams {
                    project_key: keys[index][0],
                    nested,
                })
                .unwrap();
        }
        self.faults().version += 1;
    }

    /// Removes the second project, or adds it again with its last settings.
    fn toggle_project(&mut self) {
        let second = !self.faults.as_ref().unwrap().second;
        let mut keys = self.faults.as_ref().unwrap().keys;
        for (index, workspace) in self.both().into_iter().enumerate() {
            if second {
                keys[index][1] = workspace
                    .register_project_folder(RegisterProjectFolderParams {
                        path: Some(Faults::folder(PROJECTS[1])),
                        real_path: None,
                    })
                    .unwrap();
            } else {
                workspace
                    .unregister_project_folder(UnregisterProjectFolderParams {
                        path: PgLSPath::new(Faults::folder(PROJECTS[1])),
                    })
                    .unwrap();
            }
        }
        let faults = self.faults();
        faults.second = second;
        faults.keys = keys;
        faults.version += 1;
        if second {
            let settings = faults.settings[1];
            self.configure(1, settings);
        }
    }

    /// Sets or clears the catalog from JSON in both workspaces. The database builds keep it, but
    /// read the catalogs of their connections.
    fn schema_json(&mut self, set: bool) {
        for workspace in self.both() {
            if set {
                // An empty catalog: every other field has a default.
                workspace
                    .set_schema_json(r#"{"typing_metadata": true}"#)
                    .unwrap();
            } else {
                workspace.clear_schema();
            }
        }
        self.faults().version += 1;
    }

    /// Reads the inlay hints of the whole document of `request`, pinned to its snapshot's
    /// generation, as the handler does. Whether it answered without the database.
    fn read_with(
        live: &WorkspaceServer,
        fallback: ProjectKey,
        uri: &Uri,
        request: &Request,
    ) -> bool {
        let generation = request.snapshot.as_ref().and_then(|doc| doc.generation);
        let text_len = TextSize::of(&*request.text);
        let project_key = Self::project_key(live, fallback, uri);
        let path = PgLSPath::new(document_path(uri));
        // As the handler does for a client that can be asked to request them again.
        let is_complete = request.snapshot.as_ref().is_some_and(|doc| doc.is_complete);
        if !is_complete && !live.is_schema_ready(project_key, &path) {
            return true;
        }
        let result = live.pull_inlay_hints(PullInlayHintsParams {
            project_key,
            path: path.clone(),
            range: TextRange::new(TextSize::from(0), text_len),
            generation,
        });
        // I9 on the live workspace: a read pinned to the snapshot's generation reads the client's
        // text or nothing, also when the session changed the document while the read waited for
        // the database (#1503).
        if let Ok(text) = live.get_file_content(GetFileContentParams {
            project_key,
            path,
            generation,
        }) {
            assert_eq!(
                text, *request.text,
                "I9: a read pinned to the snapshot's generation read another text"
            );
        }
        matches!(result, Err(WorkspaceError::DatabaseConnectionError(_)))
    }

    /// Executes the statement `sql` of `uri`.
    fn execute_with(live: &WorkspaceServer, fallback: ProjectKey, uri: &Uri, sql: &str) {
        let _ = live.execute_statement(ExecuteStatementParams {
            project_key: Self::project_key(live, fallback, uri),
            statement_id: StatementId::new(sql),
            path: PgLSPath::new(document_path(uri)),
        });
    }

    /// What a run of document `doc` finds in the live workspace now, see [`Walk::settle`].
    fn analyse_live(&self, doc: usize) -> Vec<String> {
        let (live, key) = self.live.as_ref().unwrap();
        let uri = self.uris[doc].clone();
        let project_key = Self::project_key(live, *key, &uri);
        let analyse = crate::session_state::Analyse {
            slot: 0,
            run: 0,
            uri,
            early: false,
        };
        let found = analyse.execute(&**live, project_key).diagnostics;
        let found = found.unwrap_or_default();
        found
            .iter()
            .map(|diagnostic| diagnostic.description_text().to_string())
            .collect()
    }

    pub(super) fn read(&self, request: &Request) -> bool {
        let (live, key) = self.live.as_ref().unwrap();
        Self::read_with(live, *key, &self.uris[request.doc], request)
    }
}

impl World {
    /// Moves the clock to `at`, unless it is past it.
    pub(super) fn advance_to(&mut self, at: Duration, workspaces: &Workspaces) {
        if at <= self.now {
            return;
        }
        if let Some(faults) = &workspaces.faults {
            faults.clock.advance(at - self.now);
        }
        self.now = at;
    }

    /// Polls the driver of the live workspace, as the session's task does.
    pub(super) fn poll_live(&mut self, faults: &mut Faults) -> Vec<SchemaState> {
        faults.driver.set_interest(&self.interest);
        let plan = faults.driver.poll();
        self.poll_at = plan.wake_after.map(|wait| self.now + wait);
        self.retries += plan.jobs.len();
        faults.retries.extend(plan.jobs);
        plan.schemas
    }

    /// Takes the retry `index` in flight, to run it.
    pub(super) fn start_retry(&mut self, index: usize, workspaces: &mut Workspaces) -> Job {
        self.retries -= 1;
        workspaces.faults().retries.remove(index)
    }

    /// Whether `request` reads the workspace, which checks what it reads (I9, I10).
    pub(super) fn start_read(&self, request: &Request) -> bool {
        request.read(self.workspace[request.doc].as_ref()).is_some()
    }

    /// The text of an open of `statements`, the first `count` of them.
    fn open_text(statements: [u8; OPEN_STATEMENTS_MAX], count: u8) -> String {
        let corpus = Faults::statements();
        statements[..usize::from(count).min(OPEN_STATEMENTS_MAX)]
            .iter()
            .map(|statement| corpus[usize::from(*statement) % corpus.len()])
            .collect()
    }

    fn is_open(&self, doc: usize) -> bool {
        self.client.get(doc).is_some_and(|slot| slot.is_open)
    }

    /// Does `act`.
    pub(super) fn act_with_faults(&mut self, act: Act, workspaces: &mut Workspaces) {
        match act {
            Act::Open {
                doc,
                statements,
                count,
            } => {
                if doc < self.client.len() && !self.is_open(doc) {
                    self.open(doc, Self::open_text(statements, count).into());
                }
            }
            Act::Edit {
                doc,
                start,
                length,
                insert,
            } if self.is_open(doc) => {
                let corpus = Faults::statements();
                let insert = usize::from(insert);
                let insert = corpus
                    .get(insert)
                    .copied()
                    .unwrap_or_else(|| SNIPPETS[(insert - corpus.len()) % SNIPPETS.len()]);
                let current = self.client[doc].open().unwrap().text();
                let (_, edited) = current.edit(usize::from(start), usize::from(length), insert);
                self.change(doc, edited.0.into());
            }
            Act::Save(doc) if self.is_open(doc) => self.send(Message::Save { doc }),
            Act::Close(doc) if self.is_open(doc) => self.close(doc),
            Act::Request(doc) if self.is_open(doc) => self.request(doc),
            Act::Configure { project, settings } => {
                workspaces.configure(project, Settings::ALL[settings % Settings::ALL.len()]);
                self.send(Message::Refresh);
            }
            Act::Nest(settings) => {
                workspaces
                    .nest(settings.map(|settings| Settings::ALL[settings % Settings::ALL.len()]));
                self.send(Message::Refresh);
            }
            Act::ToggleProject => {
                workspaces.toggle_project();
                self.send(Message::Refresh);
            }
            Act::Fault { database, fault } => {
                let database = DATABASES[database % DATABASES.len()];
                workspaces.faults().live.set_fault(database, fault);
            }
            Act::Wait(wait) => {
                let at = self.now + WAITS[wait % WAITS.len()];
                self.advance_to(at, workspaces);
            }
            Act::Execute { doc, execution } => {
                if let Some((uri, sql)) = self.start_execute(doc, execution, workspaces) {
                    let (live, key) = workspaces.live.as_ref().unwrap();
                    Workspaces::execute_with(live, *key, &uri, sql);
                }
            }
            Act::Invalidate(scope) => {
                let (live, _) = workspaces.live.as_ref().unwrap();
                live.invalidate_snapshot(InvalidateSnapshotParams { scope })
                    .unwrap();
            }
            Act::Migrate { database, schema } => {
                let database = DATABASES[database % DATABASES.len()];
                (workspaces.faults().live).migrate(database, schema % SCHEMAS.len());
            }
            Act::SchemaJson(set) => workspaces.schema_json(set),
            Act::Edit { .. } | Act::Save(_) | Act::Close(_) | Act::Request(_) => {}
        }
    }

    /// The document and the statement of an [`Act::Execute`]: the first open document from `doc` on
    /// whose text has it, as few do.
    fn start_execute(
        &self,
        doc: usize,
        execution: usize,
        workspaces: &Workspaces,
    ) -> Option<(Uri, &'static str)> {
        let (_, sql, _) = EXECUTIONS[execution % EXECUTIONS.len()];
        let documents = self.client.len();
        let doc = (doc..doc + documents)
            .map(|doc| doc % documents)
            .find(|&doc| {
                let open = self.client[doc].open();
                open.is_some_and(|document| document.text().0.contains(sql))
            })?;
        Some((workspaces.uris[doc].clone(), sql))
    }

    /// The next choice of the walk: the server's, or the client's or the shell's one time in
    /// three, or always if the server has none.
    fn walk_choice(&self, workspaces: &Workspaces, picker: &mut Picker) -> Choice {
        let server = self.server_choices();
        if server.is_empty() || picker.pick(3) == 0 {
            let statements = Faults::statements().len();
            return Choice::Act(picker.act(workspaces.uris.len(), statements));
        }
        server[picker.pick(server.len())]
    }
}

/// The walk: the world, the workspaces and the picker, which the hook of the simulated database
/// reaches too, see [`Walk::interleave`].
pub struct Walk {
    world: Mutex<World>,
    workspaces: Mutex<Workspaces>,
    picker: Mutex<Picker>,
    /// Whether the walk does choices while the shell waits; not during a settle, which may
    /// hold the locks.
    interleaving: AtomicBool,
}

impl Walk {
    pub(super) fn new(documents: usize, picker: Picker) -> Arc<Self> {
        let workspaces = Workspaces::with_faults(documents);
        let faults = workspaces.faults.as_ref().unwrap();
        let database = Arc::clone(&faults.live);
        let mut world = World::new(documents);
        world.woken = Arc::clone(&faults.woken);
        let walk = Arc::new(Self {
            world: Mutex::new(world),
            workspaces: Mutex::new(workspaces),
            picker: Mutex::new(picker),
            interleaving: AtomicBool::new(true),
        });
        let weak: Weak<Walk> = Arc::downgrade(&walk);
        database.set_hook(move |_| {
            if let Some(walk) = weak.upgrade() {
                walk.interleave();
            }
        });
        walk
    }

    /// Does up to [`INTERLEAVED_MAX`] choices while the shell waits for a database. Their own
    /// operations on a database don't call this again, so they run with the locks held.
    fn interleave(&self) {
        if !self.interleaving.load(Ordering::Relaxed) {
            return;
        }
        let mut world = self.world.lock();
        let mut workspaces = self.workspaces.lock();
        let mut picker = self.picker.lock();
        let count = picker.pick(INTERLEAVED_MAX + 1);
        for _ in 0..count {
            let choice = world.walk_choice(&workspaces, &mut picker);
            world.trace.push(choice);
            world.choose(choice, &mut workspaces);
        }
    }

    /// Does `choice`. The choices that wait for a database do so without the locks, so that
    /// [`Self::interleave`] can take them.
    fn apply(&self, choice: Choice) {
        self.world.lock().trace.push(choice);
        let (workspace, fallback) = self.workspaces.lock().live.clone().unwrap();
        match choice {
            Choice::Execute(index) => {
                let analyse = self.world.lock().runs.remove(index).0;
                let project_key = Workspaces::project_key(&workspace, fallback, &analyse.uri);
                let found = analyse.execute(&*workspace, project_key);
                let mut workspaces = self.workspaces.lock();
                workspaces.results.push((found, false));
                let result = workspaces.results.len() - 1;
                self.world.lock().runs.push((analyse, Some(result)));
            }
            Choice::Retry(index) => {
                let retry = {
                    let mut world = self.world.lock();
                    world.start_retry(index, &mut self.workspaces.lock())
                };
                retry.run();
            }
            Choice::Read(index) => {
                let request = {
                    let mut world = self.world.lock();
                    let request = world.requests[index].take().unwrap();
                    world.start_read(&request).then_some(request)
                };
                if let Some(request) = request {
                    let uri = self.workspaces.lock().uris[request.doc].clone();
                    let without = Workspaces::read_with(&workspace, fallback, &uri, &request);
                    self.world.lock().answered(&request, without);
                }
            }
            Choice::Act(Act::Execute { doc, execution }) => {
                let started = {
                    let world = self.world.lock();
                    world.start_execute(doc, execution, &self.workspaces.lock())
                };
                if let Some((uri, sql)) = started {
                    Workspaces::execute_with(&workspace, fallback, &uri, sql);
                }
            }
            choice => {
                let mut world = self.world.lock();
                world.choose(choice, &mut self.workspaces.lock());
            }
        }
        self.workspaces.lock().faults().check_core(&workspace);
    }

    /// Repairs the databases, saves every open document, and does the server's choices until
    /// nothing is left to do, before and after the longest backoff passes. Then checks I5 and
    /// W5.
    fn settle(&self) {
        {
            let mut world = self.world.lock();
            let mut workspaces = self.workspaces.lock();
            self.interleaving.store(false, Ordering::Relaxed);
            let faults = workspaces.faults();
            for database in DATABASES {
                faults.live.set_fault(database, Fault::None);
            }
            for doc in 0..world.client.len() {
                if world.client[doc].is_open {
                    world.send(Message::Save { doc });
                }
            }
        }
        self.run_until_quiescent();
        {
            let mut world = self.world.lock();
            let at = world.now + BACKOFF.max;
            world.advance_to(at, &self.workspaces.lock());
        }
        self.run_until_quiescent();
        let mut world = self.world.lock();
        let mut workspaces = self.workspaces.lock();
        let converged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            world.check_converged(&mut workspaces);
        }));
        if let Err(panic) = converged {
            // Tells a document that the session left stale from one that the workspace has
            // other diagnostics for.
            for doc in 0..world.client.len() {
                if world.client[doc].is_open {
                    let found = workspaces.analyse_live(doc);
                    eprintln!("the live workspace finds for document {doc} now: {found:?}");
                }
            }
            std::panic::resume_unwind(panic);
        }
        workspaces.live.as_ref().unwrap().0.check_quiescent_core();
        // Every open document was saved, and shows what its database has now.
        let live = &workspaces.live.as_ref().unwrap().0;
        live.forget_migrations(&world.interest);
        self.interleaving.store(true, Ordering::Relaxed);
    }

    fn run_until_quiescent(&self) {
        for _ in 0..SETTLE_STEPS_MAX {
            let choice = {
                let choices = self.world.lock().server_choices();
                if choices.is_empty() {
                    return;
                }
                choices[self.picker.lock().pick(choices.len())]
            };
            self.apply(choice);
        }
        panic!("the server didn't settle within {SETTLE_STEPS_MAX} choices");
    }

    /// Walks `steps` choices, settling every `settle_every` of them and at the end.
    pub(super) fn run(&self, steps: usize, settle_every: usize) {
        for step in 0..steps {
            if self.picker.lock().exhausted() {
                break;
            }
            let choice = {
                let world = self.world.lock();
                let workspaces = self.workspaces.lock();
                world.walk_choice(&workspaces, &mut self.picker.lock())
            };
            self.apply(choice);
            if (step + 1) % settle_every == 0 {
                self.settle();
            }
        }
        self.settle();
    }

    /// The documents and the choices of the walk of a fuzz input, see [`Walk::run_input`], with
    /// one settle at the end. The fuzzer's coverage comes from the orders of short walks, and the
    /// seeds' sweeps walk long ones: with 256 choices on 4 documents, one in each folder, the
    /// target runs about 40 inputs a second, and grew its coverage fastest in the same time of
    /// the sizes measured (64, 128, 256 and 4,096 choices).
    const INPUT_DOCUMENTS: usize = 4;
    const INPUT_STEPS_MAX: usize = 256;

    /// Runs the walk whose choices `bytes` make, for the `lsp_steps` fuzz target. A failure
    /// panics, which the input alone reproduces.
    pub fn run_input(bytes: &[u8]) {
        let picker = Picker::Bytes {
            bytes: bytes.to_vec(),
            at: 0,
        };
        Self::new(Self::INPUT_DOCUMENTS, picker).run(Self::INPUT_STEPS_MAX, usize::MAX);
    }

    /// Runs the walk of `seed`, and reports the seed and the last choices if it fails.
    pub(super) fn run_seed(seed: u64, documents: usize, steps: usize, settle_every: usize) {
        let walk = Self::new(documents, Picker::Seeded(SplitMix64(seed)));
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            walk.run(steps, settle_every);
        }));
        if let Err(panic) = ran {
            if let Some(mut workspaces) = walk.workspaces.try_lock() {
                eprintln!("{}", workspaces.faults().describe());
            }
            if let Some(world) = walk.world.try_lock() {
                for line in &world.log {
                    eprintln!("{line}");
                }
                let trace: Vec<_> = world
                    .trace
                    .iter()
                    .filter(|choice| {
                        std::env::var_os("PGLS_FAULT_TRACE").is_some()
                            || matches!(choice, Choice::Act(_))
                    })
                    .collect();
                let start = trace.len().saturating_sub(40);
                eprintln!(
                    "the last {} of {} choices: {:?}",
                    trace.len() - start,
                    trace.len(),
                    &trace[start..]
                );
            }
            eprintln!(
                "seed {seed} failed, run it with PGLS_FAULT_SEEDS={seed}..{}",
                seed + 1
            );
            std::panic::resume_unwind(panic);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use sqlx::PgPool;

    use super::*;

    /// The seeds that the test runs, without `PGLS_FAULT_SEEDS` (`start..end`).
    const SEEDS_DEFAULT: std::ops::Range<u64> = 0..16;

    /// The documents, the choices and the choices between settles of a walk.
    const DOCUMENTS: usize = 8;
    const STEPS: usize = 1_000;
    const SETTLE_EVERY: usize = 250;

    #[test]
    fn seeded_walks_with_faults() {
        let seeds = std::env::var("PGLS_FAULT_SEEDS")
            .ok()
            .and_then(|seeds| {
                let (start, end) = seeds.split_once("..")?;
                Some(start.parse().ok()?..end.parse().ok()?)
            })
            .unwrap_or(SEEDS_DEFAULT);
        for seed in seeds {
            Walk::run_seed(seed, DOCUMENTS, STEPS, SETTLE_EVERY);
        }
    }

    /// Does the server's choices except the timer, until only that is left.
    fn run_until_timer(walk: &Walk) {
        for _ in 0..SETTLE_STEPS_MAX {
            let choices = walk.world.lock().server_choices();
            let Some(choice) = choices
                .into_iter()
                .find(|choice| !matches!(choice, Choice::AdvanceTo))
            else {
                return;
            };
            walk.apply(choice);
        }
        panic!("the server didn't settle within {SETTLE_STEPS_MAX} choices");
    }

    /// A statement executed in one document changes the schema: the other documents of its database
    /// are checked again without a message of the client, those of another database aren't.
    #[test]
    fn an_executed_statement_checks_the_documents_of_its_database_again() {
        let picker = Picker::Bytes {
            bytes: Vec::new(),
            at: 0,
        };
        // Documents 0 and 1 are in the first project, document 2 is in the second one, which has
        // another database.
        let walk = Walk::new(3, picker);
        walk.interleaving.store(false, Ordering::Relaxed);
        let statement = |sql: &str| {
            let index = Faults::statements().iter().position(|s| s.trim() == sql);
            index.unwrap() as u8
        };
        let create = statement("create table t (id int primary key, name text);");
        let insert = statement("insert into t values ('x', 'y');");
        for (doc, statement) in [create, insert, insert].into_iter().enumerate() {
            walk.apply(Choice::Act(Act::Open {
                doc,
                statements: [statement; OPEN_STATEMENTS_MAX],
                count: 1,
            }));
        }
        run_until_timer(&walk);
        let before = walk.world.lock().completed.clone();

        walk.apply(Choice::Act(Act::Execute {
            doc: 0,
            execution: 0,
        }));
        run_until_timer(&walk);
        let after = walk.world.lock().completed.clone();
        assert_eq!(after, [before[0] + 1, before[1] + 1, before[2]]);
        // The new diagnostics are those of a fresh workspace with the table.
        walk.settle();
    }

    /// A migration outside of the editor: a save of one document checks every document of the database
    /// again, once. Those of another database aren't.
    #[test]
    fn a_save_notices_a_migration() {
        let picker = Picker::Bytes {
            bytes: Vec::new(),
            at: 0,
        };
        let walk = Walk::new(3, picker);
        walk.interleaving.store(false, Ordering::Relaxed);
        let insert = Faults::statements()
            .iter()
            .position(|sql| sql.trim() == "insert into t values ('x', 'y');")
            .unwrap() as u8;
        for doc in 0..3 {
            walk.apply(Choice::Act(Act::Open {
                doc,
                statements: [insert; OPEN_STATEMENTS_MAX],
                count: 1,
            }));
        }
        run_until_timer(&walk);
        let before = walk.world.lock().completed.clone();

        walk.apply(Choice::Act(Act::Migrate {
            database: 0,
            schema: 1,
        }));
        run_until_timer(&walk);
        assert_eq!(walk.world.lock().completed, before, "nobody looks");
        walk.apply(Choice::Act(Act::Save(1)));
        for _ in 0..3 {
            run_until_timer(&walk);
            if walk.world.lock().next_deadline().is_some() {
                walk.apply(Choice::AdvanceTo);
            }
        }
        let after = walk.world.lock().completed.clone();
        assert_eq!(after, [before[0] + 1, before[1] + 1, before[2]]);
        assert!(walk.world.lock().is_quiescent(), "an idle editor looks");
        walk.settle();
    }

    /// The databases of two folders of a project are down, and only one comes back: the document
    /// of that folder is checked again when the backoff ends, although the other database is
    /// still down.
    #[test]
    fn a_document_is_checked_again_while_another_database_is_down() {
        let picker = Picker::Bytes {
            bytes: Vec::new(),
            at: 0,
        };
        // Document 0 is in the folder of the first project, document 1 in its nested folder.
        let walk = Walk::new(2, picker);
        walk.interleaving.store(false, Ordering::Relaxed);
        let fault = |database, fault| walk.apply(Choice::Act(Act::Fault { database, fault }));
        let run = || run_until_timer(&walk);
        let completed = || walk.world.lock().completed.clone();

        // The root settings use the first database, the nested folder's the second.
        walk.apply(Choice::Act(Act::Nest(Some(1))));
        fault(0, Fault::Refused);
        fault(1, Fault::Refused);
        for doc in 0..2 {
            walk.apply(Choice::Act(Act::Open {
                doc,
                statements: [0; OPEN_STATEMENTS_MAX],
                count: 1,
            }));
        }
        run();
        // Early, and once the load failed.
        assert_eq!(completed(), [2, 2]);

        fault(0, Fault::None);
        // The retries of both databases after the first backoff.
        walk.apply(Choice::AdvanceTo);
        run();
        assert_eq!(walk.world.lock().now, BACKOFF.refused);
        assert_eq!(completed(), [3, 2]);

        // The other document is checked again too once its database is back.
        fault(1, Fault::None);
        walk.settle();
        assert_eq!(completed(), [3, 3]);
    }

    /// Records what the simulated databases answer from the test database. Run it after changing
    /// the statements, the schemas or the catalog's queries:
    /// `cargo test -p pgls_lsp --lib record_the_simulated_database -- --ignored`.
    #[pgls_test_utils::db_test]
    #[ignore]
    async fn record_the_simulated_database(test_db: PgPool) {
        let executions = EXECUTIONS
            .iter()
            .map(|(from, statement, to)| (*from, statement.to_string(), *to))
            .collect();
        let recording = Recording::record(&test_db, &SCHEMAS, executions).await;
        let json = serde_json::to_string(&recording).expect("serialize the recording");
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/testing/scheduler/faults.json.gz"
        );
        let mut gz = flate2::write::GzEncoder::new(
            std::fs::File::create(path).expect("create the recording"),
            flate2::Compression::best(),
        );
        gz.write_all(json.as_bytes()).expect("write the recording");
        gz.finish().expect("write the recording");
    }
}
