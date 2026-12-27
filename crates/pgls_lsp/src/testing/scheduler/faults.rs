//! The seeded simulation with faults: a long random walk of the [`World`] whose live workspace is
//! a real [`WorkspaceServer`] that talks to simulated databases ([`SimulatedDatabase`]) on a
//! simulated clock. The databases answer with what the test database answered once
//! ([`RECORDING`]); only the orders, the faults and the time are the walk's choice. A
//! [`Picker`] makes every choice, from a seed or from the bytes of a fuzz input, so that the
//! seed or the bytes alone reproduce a failure.
//!
//! Beyond the client of the scheduler's random mode, on more documents, the walk changes the
//! settings of two projects and of a nested folder, removes and adds one project, points them at
//! two databases, breaks and repairs those, executes statements that change their schema,
//! changes their schema without the server, replaces a server by one with the same transaction
//! numbers, spreads the connections over a server and a replica of it that lags, invalidates the catalogs, sets and clears the catalog from JSON, and lets time pass across the
//! backoffs and idle deadlines. While the shell waits for a database, the walk does up to
//! [`INTERLEAVED_MAX`] other choices (see [`SimulatedDatabase::set_hook`]): a run, a request or
//! the session's steps in the middle of a catalog load or a statement.
//!
//! Checked after every step: the scheduler's checks of the session (I1, I2, I9, I10, a document
//! has the same generation in the session and the workspace, and I9 on the live workspace for a
//! request's read) and the invariants of the
//! workspace's core that hold whatever the shell does (W1, W3, see
//! [`WorkspaceServer::check_core`]), and that at most one catalog load of a database is in flight
//! (W2, by the simulated database). A completion is the one of a server that waits for the catalog.
//! Before every settle, one database doesn't answer for as long as the server has anything else to
//! do, and what the client shows of the documents of the other is what a fresh workspace finds.
//! At every settle, which repairs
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
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::typecheck::PartialTypecheckConfiguration;
use pgls_configuration::{PartialConfiguration, PartialLinterConfiguration};
use pgls_fs::PgLSPath;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::Workspace;
use pgls_workspace::WorkspaceError;
use pgls_workspace::catalog_wait;
use pgls_workspace::features::code_actions::ExecuteStatementParams;
use pgls_workspace::features::completions::GetCompletionsParams;
use pgls_workspace::features::diagnostics::{CheckDatabaseConnectionParams, CheckSchemaParams};
use pgls_workspace::features::inlay_hints::PullInlayHintsParams;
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

use super::{Choice, Event, Message, Request, Server, SplitMix64, Workspaces, World};
use crate::session::document_path;
use crate::session_state::{Found, Write};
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
};

/// The most statements a document opens with.
const OPEN_STATEMENTS_MAX: usize = 4;

/// The most characters an edit replaces.
const EDIT_LENGTH_MAX: usize = 8;

/// The most choices the walk does while the shell waits for a database. The hook isn't called
/// for the operations they start, so they don't nest further.
const INTERLEAVED_MAX: usize = 3;

/// How often [`Walk::migrate_and_save_one`] closes a document, or changes the databases or the
/// settings again.
const QUIET_ACTS_MAX: usize = 4;

/// The most choices of a settle until nothing is left to do. A settle starts at most a run and
/// a publish per document and two probes per refresh, so a few hundred suffice.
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
    /// Executes a statement of [`EXECUTIONS`] of a document, if it has it.
    Execute {
        doc: usize,
        execution: usize,
    },
    Invalidate(SnapshotScope),
    /// Sets or clears the catalog from JSON.
    SchemaJson(bool),
    /// Another client of a database changes its schema, which the server only notices when it
    /// looks: at the saves of the next settle at the latest.
    Migrate {
        database: usize,
        schema: usize,
    },
    /// The server of a database is replaced by one with another schema and the same transaction
    /// numbers, which is noticed like an [`Act::Migrate`].
    Replace {
        database: usize,
        schema: usize,
    },
    /// The connections to a database are spread over its server and a replica from now on, which has the
    /// schema of this moment until a settle.
    Lag(usize),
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
        match self.pick(23) {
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
                    Fault::Denied,
                    Fault::Terminated,
                ][self.pick(4)],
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
            20 => Act::Replace {
                database: self.pick(DATABASES.len()),
                schema: self.pick(SCHEMAS.len()),
            },
            21 => Act::Lag(self.pick(DATABASES.len())),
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
    /// The settings of the nested folder, if it has its own.
    nested: Option<Settings>,
    /// Whether the second project is registered.
    second: bool,
    /// Incremented whenever the settings change, for the cache of fresh analyses.
    version: u64,
    checks: CoreChecks,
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

    /// The database of document `doc`, an index of [`DATABASES`].
    pub(super) fn database_of(&self, doc: usize) -> Option<usize> {
        match DOCUMENT_FOLDERS[doc % DOCUMENT_FOLDERS.len()] {
            "a" => self.settings[0].database,
            NESTED => self.nested.unwrap_or(self.settings[0]).database,
            "b" if self.second => self.settings[1].database,
            _ => None,
        }
    }

    /// What the walk set up, for the report of a failure.
    fn describe(&self) -> String {
        let schemas = DATABASES.map(|database| self.live.schema(database));
        format!(
            "settings {:?}, second project {}, schemas {schemas:?}",
            self.settings, self.second
        )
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
                nested: None,
                second: true,
                version: 0,
                checks: CoreChecks::default(),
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
        let faults = self.faults();
        faults.nested = settings;
        faults.version += 1;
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

    /// The probe of the database of `uri`, as the session's: whether it is reachable, and when
    /// the workspace tries it again.
    pub(super) fn probe_with(
        live: &WorkspaceServer,
        fallback: ProjectKey,
        probe: usize,
        uri: &Uri,
    ) -> Event {
        let project_key = Self::project_key(live, fallback, uri);
        let path = Some(PgLSPath::new(document_path(uri)));
        Event::probed(
            probe,
            live.check_database_connection(CheckDatabaseConnectionParams {
                project_key,
                path,
                paths: None,
            }),
        )
    }

    /// Looks at the schema of the database of `uri`, as the session does.
    fn check_schema_with(
        live: &WorkspaceServer,
        fallback: ProjectKey,
        uri: &Uri,
        check: u64,
    ) -> Event {
        let params = CheckSchemaParams {
            project_key: Self::project_key(live, fallback, uri),
            path: PgLSPath::new(document_path(uri)),
        };
        Event::schema_checked(check, live.check_schema(params).unwrap())
    }

    pub(super) fn check_schema(&self, uri: &Uri, check: u64) -> Event {
        let (live, key) = self.live.as_ref().unwrap();
        Self::check_schema_with(live, *key, uri, check)
    }

    /// Reads the inlay hints of the whole document of `request`, pinned to its snapshot's
    /// generation, as the handler does. `Some` if it answered without the database: whether its
    /// catalog was still loading.
    fn read_with(
        live: &WorkspaceServer,
        fallback: ProjectKey,
        uri: &Uri,
        request: &Request,
    ) -> Option<bool> {
        let generation = request.snapshot.as_ref().and_then(|doc| doc.generation);
        let text_len = TextSize::of(&*request.text);
        let project_key = Self::project_key(live, fallback, uri);
        let path = PgLSPath::new(document_path(uri));
        let params = PullInlayHintsParams {
            project_key,
            path: path.clone(),
            range: TextRange::new(TextSize::from(0), text_len),
            generation,
        };
        let result = catalog_wait::without_waiting(|| live.pull_inlay_hints(params));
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
        match result {
            Err(WorkspaceError::DatabaseConnectionError(error)) => Some(error.is_loading()),
            // With the catalog from before a schema change, the client requests them again too.
            Ok(result) if result.provisional => Some(true),
            _ => None,
        }
    }

    /// The completions at the end of the document of `request`, as the handler asks for them: they are
    /// those that a request gets that waits for the catalog, also if nothing loaded it before,
    /// like after the workspace idled or while the backoff of a database that is back lasted.
    fn complete_with(live: &WorkspaceServer, fallback: ProjectKey, uri: &Uri, request: &Request) {
        let project_key = Self::project_key(live, fallback, uri);
        let path = PgLSPath::new(document_path(uri));
        let ask = || {
            live.get_completions(GetCompletionsParams {
                project_key,
                path: path.clone(),
                position: TextSize::of(&*request.text),
                generation: request.snapshot.as_ref().and_then(|doc| doc.generation),
            })
        };
        let mut answered = catalog_wait::unless_outdated(ask);
        // From before a schema change: the handler loads the new catalog, for the next request.
        if answered.as_ref().is_ok_and(|result| result.provisional) {
            let _ = Self::probe_with(live, fallback, 0, uri);
            answered = catalog_wait::unless_outdated(ask);
        }
        let waited = ask();
        match (answered, waited) {
            (Ok(answered), Ok(waited)) => assert_eq!(
                serde_json::to_value(&answered).unwrap(),
                serde_json::to_value(&waited).unwrap(),
                "a completion is worse than one that waits for the catalog"
            ),
            (Ok(answered), Err(_)) => {
                assert!(
                    !answered.provisional,
                    "a completion hides that the load failed"
                );
            }
            (Err(_), _) => {}
        }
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
            load_ahead: false,
        };
        let _ = Self::probe_with(live, *key, 0, &analyse.uri);
        let found = analyse.execute(&**live, project_key);
        found
            .diagnostics
            .unwrap_or_default()
            .iter()
            .map(|diagnostic| diagnostic.description_text().to_string())
            .collect()
    }

    /// Checks that the provisional diagnostics `found` for `text`, the live workspace's of
    /// document `doc`, are among those that a workspace with the catalog finds, so that no error
    /// is shown that disappears when the catalog arrives. A run without the catalog does no I/O, so
    /// the settings and the schemas are still those that it had.
    fn check_provisional(&mut self, doc: usize, text: Option<&str>, found: &Found) {
        let (Some(text), Some(found)) = (text, &found.diagnostics) else {
            return;
        };
        self.fresh(doc, text, true);
        let (scratch, fallback) = &self.scratch;
        let uri = self.uris[doc].clone();
        // The fresh diagnostics may have come from the cache.
        Self::write(
            scratch,
            *fallback,
            Write::Open {
                uri: uri.clone(),
                version: 0,
                text: text.to_string(),
            },
        );
        let _ = Self::probe_with(scratch, *fallback, 0, &uri);
        let project_key = Self::project_key(scratch, *fallback, &uri);
        let analyse = crate::session_state::Analyse {
            slot: 0,
            run: 0,
            uri,
            load_ahead: false,
        };
        let complete = analyse.execute(&**scratch, project_key);
        assert!(!complete.provisional && complete.diagnostics.is_some());
        let mut complete: Vec<String> = complete
            .diagnostics
            .iter()
            .flatten()
            .map(|diagnostic| serde_json::to_string(diagnostic).unwrap())
            .collect();
        for diagnostic in found {
            let diagnostic = serde_json::to_string(diagnostic).unwrap();
            let at = complete.iter().position(|complete| *complete == diagnostic);
            let at = at.unwrap_or_else(|| {
                panic!("the catalog retracts a provisional diagnostic of {text:?}: {diagnostic}")
            });
            complete.swap_remove(at);
        }
    }

    pub(super) fn probe(&self, probe: usize, uri: &Uri) -> Event {
        let (live, key) = self.live.as_ref().unwrap();
        Self::probe_with(live, *key, probe, uri)
    }

    pub(super) fn read(&self, request: &Request) -> Option<bool> {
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

    /// Steps the answer of the probe of `uri`, an [`Event::Probed`]. #1692: the probe checks
    /// again only the documents of its database, and only those of which something was checked
    /// without it since they were last checked again. It leaves none of these waiting.
    pub(super) fn probed_with(&mut self, uri: &Uri, probed: Event, workspaces: &mut Workspaces) {
        let doc = workspaces.doc(uri);
        let Event::Probed {
            probe, reachable, ..
        } = probed
        else {
            unreachable!("not the answer of a probe");
        };
        let answered: Vec<bool> = workspaces
            .uris
            .iter()
            .map(|uri| self.core.is_answer_of(probe, uri))
            .collect();
        if answered[doc] {
            self.probed = reachable;
            self.unrefreshed[doc] |= !reachable;
        }
        let provisional = self.provisional.clone();
        for checked in self.step(probed, workspaces) {
            let expected = if reachable {
                &self.unrefreshed
            } else {
                &provisional
            };
            assert!(
                answered[checked] && expected[checked],
                "#1692: the probe of document {doc} checked document {checked} again"
            );
            self.unrefreshed[checked] = !reachable;
        }
        for (doc, _) in answered
            .iter()
            .enumerate()
            .filter(|(_, answered)| **answered)
        {
            // Provisional diagnostics are completed once, also if the database can't be reached.
            self.provisional[doc] = false;
            assert!(
                !(reachable && self.answered_without[doc]),
                "#1371: the database of document {doc} is back, but a request without it isn't \
                 checked again"
            );
        }
    }

    /// Steps the answer of a look at the schema. If the workspace dropped the catalog, the documents
    /// that show it are checked again after a probe.
    pub(super) fn schema_checked(&mut self, checked: Event, workspaces: &mut Workspaces) {
        if let Event::SchemaChecked { catalog: None, .. } = checked {
            for (uri, _) in self.core.catalogs() {
                self.unrefreshed[workspaces.doc(uri)] = true;
            }
        }
        self.step(checked, workspaces);
    }

    /// Whether `request` reads the workspace, which checks what it reads (I9, I10).
    pub(super) fn start_read(&self, request: &Request) -> bool {
        request.read(self.workspace[request.doc].as_ref()).is_some()
    }

    /// A request answered, without the database if `without_database`, see
    /// [`Workspaces::read_with`].
    pub(super) fn read_with(&mut self, request: &Request, without_database: Option<bool>) {
        if let Some(loading) = without_database {
            let doc = request.doc;
            self.send(Message::AnsweredWithoutDatabase { doc, loading });
        }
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
                    self.send(Message::Refresh);
                }
            }
            Act::Invalidate(scope) => {
                let (live, _) = workspaces.live.as_ref().unwrap();
                live.invalidate_snapshot(InvalidateSnapshotParams { scope })
                    .unwrap();
                self.send(Message::Refresh);
            }
            Act::SchemaJson(set) => workspaces.schema_json(set),
            Act::Migrate { database, schema } => {
                let database = DATABASES[database % DATABASES.len()];
                let live = &workspaces.faults().live;
                live.migrate(database, schema % SCHEMAS.len());
            }
            Act::Replace { database, schema } => {
                let database = DATABASES[database % DATABASES.len()];
                let live = &workspaces.faults().live;
                live.replace(database, schema % SCHEMAS.len());
            }
            Act::Lag(database) => {
                let database = DATABASES[database % DATABASES.len()];
                workspaces.faults().live.lag(database);
            }
            Act::Edit { .. } | Act::Save(_) | Act::Close(_) | Act::Request(_) => {}
        }
    }

    /// The replicas of the `databases` that have one catch up.
    fn catch_up(databases: impl Iterator<Item = &'static str>, workspaces: &mut Workspaces) {
        for database in databases {
            workspaces.faults().live.catch_up(database);
        }
    }

    /// The client saves every open document.
    fn save_all(&mut self) {
        for doc in 0..self.client.len() {
            if self.is_open(doc) {
                self.send(Message::Save { doc });
            }
        }
    }

    /// The document and the statement of an [`Act::Execute`], if the document is open. The
    /// workspace finds the statement if the document has it.
    fn start_execute(
        &self,
        doc: usize,
        execution: usize,
        workspaces: &Workspaces,
    ) -> Option<(Uri, &'static str)> {
        if !self.is_open(doc) {
            return None;
        }
        let (_, sql, _) = EXECUTIONS[execution % EXECUTIONS.len()];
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
        let database = Arc::clone(&workspaces.faults.as_ref().unwrap().live);
        let walk = Arc::new(Self {
            world: Mutex::new(World::new(documents)),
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
                // With the catalog from before a schema change, they are what the client shows.
                if found.provisional && found.without_database {
                    let world = self.world.lock();
                    let doc = workspaces.doc(&analyse.uri);
                    let text = world.workspace[doc].as_ref().map(|(_, text)| text.clone());
                    workspaces.check_provisional(doc, text.as_deref(), &found);
                }
                workspaces.results.push(found);
                let result = workspaces.results.len() - 1;
                self.world.lock().runs.push((analyse, Some(result)));
            }
            Choice::Probed(index) => {
                let (probe, uri, _) = self.world.lock().probes.remove(index);
                let probed = Workspaces::probe_with(&workspace, fallback, probe, &uri);
                let mut world = self.world.lock();
                world.probed_with(&uri, probed, &mut self.workspaces.lock());
            }
            Choice::SchemaChecked(index) => {
                let (check, uri, _) = self.world.lock().checking.remove(index);
                let checked = Workspaces::check_schema_with(&workspace, fallback, &uri, check);
                let mut world = self.world.lock();
                world.schema_checked(checked, &mut self.workspaces.lock());
            }
            Choice::Read(index) => {
                let request = {
                    let mut world = self.world.lock();
                    let request = world.requests[index].take().unwrap();
                    world.start_read(&request).then_some(request)
                };
                if let Some(request) = request {
                    let uri = self.workspaces.lock().uris[request.doc].clone();
                    // Before the read, which loads nothing. Nothing else happens meanwhile, so
                    // that the two completions see the same.
                    let interleaving = self.interleaving.swap(false, Ordering::Relaxed);
                    if self.picker.lock().pick(2) == 0 {
                        Workspaces::complete_with(&workspace, fallback, &uri, &request);
                    }
                    self.interleaving.store(interleaving, Ordering::Relaxed);
                    let without = Workspaces::read_with(&workspace, fallback, &uri, &request);
                    self.world.lock().read_with(&request, without);
                }
            }
            Choice::Act(Act::Execute { doc, execution }) => {
                let started = {
                    let world = self.world.lock();
                    world.start_execute(doc, execution, &self.workspaces.lock())
                };
                if let Some((uri, sql)) = started {
                    Workspaces::execute_with(&workspace, fallback, &uri, sql);
                    self.world.lock().send(Message::Refresh);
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
    ///
    /// Every other time, [`Self::migrate_and_save_one`] follows: migrations that only one document of
    /// each database tells the server about.
    fn settle(&self) {
        {
            let mut world = self.world.lock();
            let mut workspaces = self.workspaces.lock();
            self.interleaving.store(false, Ordering::Relaxed);
            let faults = workspaces.faults();
            for database in DATABASES {
                faults.live.set_fault(database, Fault::None);
            }
            World::catch_up(DATABASES.into_iter(), &mut workspaces);
            world.save_all();
        }
        self.run_until_quiescent(None);
        {
            let mut world = self.world.lock();
            let at = world.now + BACKOFF.max;
            world.advance_to(at, &self.workspaces.lock());
        }
        self.run_until_quiescent(None);
        self.check_settled();
        if self.picker.lock().pick(2) == 1 {
            self.migrate_and_save_one();
            self.check_settled();
        }
        self.interleaving.store(true, Ordering::Relaxed);
    }

    /// Changes both databases without the server, one time in four after the workspace dropped
    /// their catalogs, and saves one document of each. Saving all of them would repair each document on
    /// its own. Until nothing is left to do, up to [`QUIET_ACTS_MAX`] times, a document is closed, the
    /// databases change again and one document of each is saved, or a project gets other settings:
    /// between any two steps, so also during a look or the pause after one, or while the documents are
    /// still checked with the schema before. One time in three, the databases refuse connections from
    /// the first save on and come back later, without anyone doing anything then. One time in three,
    /// replicas that share the connections lag behind the first change, and catch up later. One
    /// document of each database is saved then: the server can't tell that a replica lagged.
    fn migrate_and_save_one(&self) {
        if self.picker.lock().pick(4) == 0 {
            let mut world = self.world.lock();
            let at = world.now + WAITS[WAITS.len() - 1];
            world.advance_to(at, &self.workspaces.lock());
        }
        let mut lags = self.picker.lock().pick(3) == 0;
        if lags {
            for database in 0..DATABASES.len() {
                self.apply(Choice::Act(Act::Lag(database)));
            }
        }
        self.migrate();
        let fault = |fault| {
            for database in DATABASES {
                self.workspaces
                    .lock()
                    .faults()
                    .live
                    .set_fault(database, fault);
            }
        };
        let mut down = self.picker.lock().pick(3) == 0;
        if down {
            fault(Fault::Refused);
        }
        let mut acts = 0;
        for _ in 0..SETTLE_STEPS_MAX {
            let choices = self.world.lock().server_choices();
            if down && (choices.is_empty() || self.picker.lock().pick(8) == 0) {
                down = false;
                fault(Fault::None);
                continue;
            }
            if lags && (choices.is_empty() || self.picker.lock().pick(32) == 0) {
                lags = false;
                World::catch_up(DATABASES.into_iter(), &mut self.workspaces.lock());
                self.save_one_of_each();
                continue;
            }
            if choices.is_empty() {
                return;
            }
            if acts < QUIET_ACTS_MAX && self.picker.lock().pick(4) == 0 {
                acts += 1;
                if self.picker.lock().pick(4) == 0 {
                    let settings = self.picker.lock().pick(Settings::ALL.len());
                    let act = match self.picker.lock().pick(PROJECTS.len() + 1) {
                        project if project < PROJECTS.len() => Act::Configure { project, settings },
                        _ => Act::Nest(Some(settings)),
                    };
                    self.apply(Choice::Act(act));
                    continue;
                }
                let doc = {
                    let world = self.world.lock();
                    let mut picker = self.picker.lock();
                    // The document of a look in flight, to close it before the answer.
                    let looked_at = world.checking.first().map(|(_, uri, _)| uri.clone());
                    match (picker.pick(3), looked_at) {
                        (0, _) => None,
                        (1, Some(uri)) => Some(self.workspaces.lock().doc(&uri)),
                        _ => Some(picker.pick(world.client.len())),
                    }
                };
                match doc {
                    None => self.migrate(),
                    Some(doc) => {
                        let mut world = self.world.lock();
                        if world.is_open(doc) {
                            world.close(doc);
                        }
                    }
                }
                continue;
            }
            let choice = choices[self.picker.lock().pick(choices.len())];
            self.apply(choice);
        }
        panic!("the server didn't settle within {SETTLE_STEPS_MAX} choices");
    }

    /// Changes both databases without the server, one time in three by replacing their servers, and
    /// saves an open document of each.
    fn migrate(&self) {
        let mut workspaces = self.workspaces.lock();
        let live = &workspaces.faults().live;
        let replace = self.picker.lock().pick(3) == 0;
        for database in DATABASES {
            let schema = (live.schema(database) + 1) % SCHEMAS.len();
            if replace {
                live.replace(database, schema);
            } else {
                live.migrate(database, schema);
            }
        }
        drop(workspaces);
        self.save_one_of_each();
    }

    /// Saves an open document of each database.
    fn save_one_of_each(&self) {
        let mut world = self.world.lock();
        let mut workspaces = self.workspaces.lock();
        for database in 0..DATABASES.len() {
            let faults = workspaces.faults();
            let uses = |doc: &usize| faults.database_of(*doc) == Some(database);
            let open: Vec<usize> = (0..world.client.len())
                .filter(|doc| world.is_open(*doc) && uses(doc))
                .collect();
            if !open.is_empty() {
                let doc = open[self.picker.lock().pick(open.len())];
                world.send(Message::Save { doc });
            }
        }
    }

    /// Checks I5 and W5, once nothing is left to do, and that every open document shows the
    /// catalog that its database has now, also if its diagnostics don't depend on it.
    fn check_settled(&self) {
        let mut world = self.world.lock();
        let mut workspaces = self.workspaces.lock();
        let live = Arc::clone(&workspaces.faults().live);
        let current = DATABASES.map(|database| live.catalog(database).map(|now| now.revision));
        for (uri, catalog) in world.core.catalogs() {
            if catalog.is_some() && !current.contains(&catalog) {
                eprintln!("the last steps: {:#?}", world.log);
                panic!(
                    "document {} shows catalog {catalog:?}, but the databases have {current:?}",
                    workspaces.doc(uri)
                );
            }
        }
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
    }

    /// One database doesn't answer: its probes stay in flight, and its documents' requests wait.
    /// Repairs the other one, saves every open document and does the server's other choices until
    /// nothing is left to do. Then the documents of every other database show what a fresh workspace
    /// finds.
    fn settle_beside_a_database_that_hangs(&self) {
        let hangs = self.picker.lock().pick(DATABASES.len());
        {
            let mut world = self.world.lock();
            let mut workspaces = self.workspaces.lock();
            self.interleaving.store(false, Ordering::Relaxed);
            for (index, database) in DATABASES.into_iter().enumerate() {
                if index != hangs {
                    workspaces.faults().live.set_fault(database, Fault::None);
                    World::catch_up([database].into_iter(), &mut workspaces);
                }
            }
            world.save_all();
        }
        self.run_until_quiescent(Some(hangs));
        let world = self.world.lock();
        let mut workspaces = self.workspaces.lock();
        for (doc, slot) in world.client.iter().enumerate() {
            if slot.is_open && workspaces.faults().database_of(doc) != Some(hangs) {
                let text = slot.open().unwrap().text();
                let expected = workspaces.fresh(doc, &text.0, world.linter);
                slot.check_settled(doc, Some(expected));
            }
        }
        self.interleaving.store(true, Ordering::Relaxed);
    }

    /// Does the server's choices until nothing is left to do, except what waits for the database
    /// `hangs`.
    fn run_until_quiescent(&self, hangs: Option<usize>) {
        for _ in 0..SETTLE_STEPS_MAX {
            let choice = {
                let world = self.world.lock();
                let mut workspaces = self.workspaces.lock();
                let mut choices = world.server_choices();
                choices.retain(|choice| {
                    let database = match choice {
                        Choice::Probed(index) => world.probes[*index].2,
                        Choice::SchemaChecked(index) => world.checking[*index].2,
                        Choice::Read(index) => {
                            let doc = world.requests[*index].as_ref().unwrap().doc;
                            workspaces.faults().database_of(doc)
                        }
                        _ => return true,
                    };
                    hangs.is_none() || database != hangs
                });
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
                self.settle_beside_a_database_that_hangs();
                self.settle();
            }
        }
        self.settle_beside_a_database_that_hangs();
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

    /// The databases of two folders of a project are down, and only one comes back: the document
    /// of that folder is checked again when the backoff ends, although the other database is
    /// still down. A probe of every database of the project found the document's unreachable
    /// for as long as any was.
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
        // Does the server's choices except the timer, until only that is left.
        let run = || {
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
        };
        let ran_without = || walk.world.lock().ran_without.clone();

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
        assert_eq!(ran_without(), [true, true]);

        fault(0, Fault::None);
        // The probes of both documents after the first backoff.
        walk.apply(Choice::AdvanceTo);
        run();
        assert_eq!(walk.world.lock().now, BACKOFF.initial);
        assert_eq!(ran_without(), [false, true]);

        // The other document is checked again too once its database is back.
        fault(1, Fault::None);
        walk.settle();
        assert_eq!(ran_without(), [false, false]);
    }

    /// A look that fails says when the next one can start, also one that panics, and that one then
    /// finds the change.
    #[test]
    fn a_look_that_fails_is_repeated() {
        type Break = fn(&SimulatedDatabase);
        let refuse: Break = |live| live.set_fault(DATABASES[0], Fault::Refused);
        let panic: Break = |live| live.set_hook(|_| panic!("a look that panics"));
        for (breaks, panics) in [(refuse, false), (panic, true)] {
            let mut workspaces = Workspaces::with_faults(1);
            let (workspace, fallback) = workspaces.live.clone().unwrap();
            let uri = workspaces.uris[0].clone();
            let look = || match Workspaces::check_schema_with(&workspace, fallback, &uri, 0) {
                Event::SchemaChecked {
                    catalog,
                    retry_after,
                    ..
                } => (catalog.expect("a loaded catalog"), retry_after),
                _ => unreachable!("not the answer of a look"),
            };
            Workspaces::probe_with(&workspace, fallback, 0, &uri);
            let (before, retry_after) = look();
            assert_eq!(retry_after, None);

            let faults = workspaces.faults();
            faults.live.migrate(DATABASES[0], 1);
            breaks(&faults.live);
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(look));
            assert_eq!(failed.is_err(), panics);
            if let Ok(failed) = failed {
                assert_eq!(failed, (before, Some(BACKOFF.initial)));
            }

            faults.live.set_fault(DATABASES[0], Fault::None);
            faults.live.set_hook(|_| {});
            assert_eq!(look(), (before, Some(BACKOFF.initial)));
            faults.clock.advance(BACKOFF.initial);
            let (after, retry_after) = look();
            assert_ne!(after, before);
            assert_eq!(retry_after, None);
        }
    }

    /// A migration while the connections are spread over the server and a replica that lags: whichever
    /// of them a look and its load are on, the first look after the replica caught up and the pause
    /// ended has the schema of the server.
    #[test]
    fn a_replica_that_lagged_leaves_no_old_schema() {
        let mut workspaces = Workspaces::with_faults(1);
        let (workspace, fallback) = workspaces.live.clone().unwrap();
        let uri = workspaces.uris[0].clone();
        let database = DATABASES[0];
        let look = || match Workspaces::check_schema_with(&workspace, fallback, &uri, 0) {
            Event::SchemaChecked { catalog, .. } => catalog,
            _ => unreachable!("not the answer of a look"),
        };
        let faults = workspaces.faults();
        let mut outdated = 0;
        for round in 0..100 {
            // Loads the schema, and keeps it in use.
            Workspaces::probe_with(&workspace, fallback, 0, &uri);
            faults.live.lag(database);
            faults.live.migrate(database, (round + 1) % SCHEMAS.len());
            let during = look();
            faults.live.catch_up(database);
            faults.clock.advance(BACKOFF.max);
            let current = faults.live.catalog(database).map(|now| now.revision);
            assert_eq!(look(), current, "in round {round}");
            faults.clock.advance(BACKOFF.max);
            outdated += usize::from(during != current);
        }
        assert!((10..90).contains(&outdated), "{outdated}");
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
