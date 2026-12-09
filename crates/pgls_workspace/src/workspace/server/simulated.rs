//! A database for the deterministic simulations of the language server, which a
//! [`super::WorkspaceServer::simulated`] talks to instead of Postgres. It answers the shell's
//! catalog loads, database checks and executed statements with what the test database answered
//! once ([`Recording::record`]), so that only the orders, the faults and the time are the
//! simulation's choice. It answers at once, on the thread that asks, and starts no thread.
//!
//! Before it answers, it calls the simulation's hook ([`SimulatedDatabase::set_hook`]) with the
//! [`Io`], so that the simulation can do what happens while the operation is in flight: edit the
//! documents, change the settings or the schema, break or repair the database, and let time pass.
//! A catalog load answers with the schema the database had when it started, and fails with the
//! fault the database has when it returns. The hook isn't called for the operations that the hook
//! itself starts, so the operations in flight are at most two deep.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use pgls_catalog::Snapshot;
use pgls_diagnostics::serde::Diagnostic as SDiagnostic;
use pgls_text_size::TextRange;
use serde::{Deserialize, Serialize};

use super::document_cache::StatementDatabaseResult;
use super::{BackoffDurations, Clock, StatementId};
use crate::WorkspaceError;
use crate::diagnostics::DatabaseConnectionError;
use crate::features::code_actions::{ExecuteStatementError, ExecuteStatementResult};
use crate::settings::DatabaseSettings;

/// What a database of the simulation answers: the catalog and the results of the checks of each
/// schema it can have, and which executed statements change one schema into another.
#[derive(Serialize, Deserialize)]
pub struct Recording {
    /// The catalog of each schema.
    catalogs: Vec<Arc<Snapshot>>,
    /// The results of the checks (typecheck and plpgsql_check) of each statement, by schema.
    checks: Vec<HashMap<String, RecordedCheck>>,
    /// The executed statements that change a schema, `(from, statement, to)`.
    executions: Vec<(usize, String, usize)>,
    /// The index of each catalog, built once for all the workspaces of the simulations, see
    /// [`SimulatedDatabase::catalog_base`].
    #[serde(skip)]
    bases: Mutex<Vec<Arc<pgls_catalog::CatalogBase>>>,
}

/// The checks' result of one statement, with spans relative to its start.
#[derive(Clone, Serialize, Deserialize)]
struct RecordedCheck {
    diagnostics: Vec<SDiagnostic>,
    plpgsql_checked: bool,
}

/// What breaks a database of the simulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fault {
    #[default]
    None,
    /// The connection is refused.
    Refused,
    /// A catalog table may not be read, so the catalog's queries fail with 42501 on a working
    /// connection.
    Denied,
    /// The connections are killed: the next operation fails like a refused connection, and the
    /// ones after it work.
    Terminated,
}

/// An operation of the shell on the database named in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Io {
    LoadCatalog(String),
    Check(String),
    Execute(String),
}

/// The schema and the fault of a database of the simulation.
#[derive(Clone, Copy, Debug, Default)]
struct Database {
    schema: usize,
    fault: Fault,
}

/// What the simulation does while an operation is in flight, see [`SimulatedDatabase::set_hook`].
type Hook = Box<dyn FnMut(&Io) + Send>;

/// See the module documentation. The databases are told apart by their name; they all start with
/// the first schema of the recording.
///
/// It checks the half of W2 of the explorer of the core (`explore.rs`) that it sees: at most one
/// load of a database's catalog is in flight. Whether a load may start during a backoff depends
/// on the invalidations, schema changes and settings since the failure, which the explorer checks
/// against the core's status before the load.
pub struct SimulatedDatabase {
    recording: Arc<Recording>,
    /// The backoffs and the clock of the workspace, see [`super::WorkspaceServer::simulated`].
    backoff: BackoffDurations,
    clock: Clock,
    databases: Mutex<HashMap<String, Database>>,
    hook: Mutex<Option<Hook>>,
    /// The databases whose catalog loads (W2).
    loading: Mutex<Vec<String>>,
}

impl SimulatedDatabase {
    /// Databases that answer with `recording`, for a workspace with `backoff` on `clock`.
    pub fn new(recording: Arc<Recording>, backoff: BackoffDurations, clock: Clock) -> Self {
        Self {
            recording,
            backoff,
            clock,
            databases: Mutex::default(),
            hook: Mutex::default(),
            loading: Mutex::default(),
        }
    }

    pub(super) fn backoff(&self) -> BackoffDurations {
        self.backoff
    }

    pub(super) fn clock(&self) -> &Clock {
        &self.clock
    }

    /// Calls `hook` before every operation answers, except for the operations it starts itself.
    pub fn set_hook(&self, hook: impl FnMut(&Io) + Send + 'static) {
        *self.hook.lock() = Some(Box::new(hook));
    }

    /// Breaks or repairs `database`.
    pub fn set_fault(&self, database: &str, fault: Fault) {
        let mut databases = self.databases.lock();
        let entry = databases.entry(database.to_string()).or_default();
        entry.fault = fault;
    }

    pub fn fault(&self, database: &str) -> Fault {
        self.database(database).fault
    }

    /// The index of the schema `database` has now.
    pub fn schema(&self, database: &str) -> usize {
        self.database(database).schema
    }

    /// The catalog `database` has now, the same `Arc` for each schema.
    pub fn catalog(&self, database: &str) -> Option<Arc<Snapshot>> {
        self.recording.catalogs.get(self.schema(database)).cloned()
    }

    /// Gives `database` the schema `schema`, e.g. to make a fresh workspace see what another
    /// executed.
    pub fn set_schema(&self, database: &str, schema: usize) {
        self.databases
            .lock()
            .entry(database.to_string())
            .or_default()
            .schema = schema;
    }

    fn database(&self, database: &str) -> Database {
        self.databases
            .lock()
            .get(database)
            .copied()
            .unwrap_or_default()
    }

    /// Calls the hook with `io`, unless the hook started it. Then fails with the fault the
    /// database has now; a [`Fault::Denied`] only fails the catalog's queries.
    fn io(&self, io: &Io) -> Result<(), WorkspaceError> {
        // Taken out while it runs, so that the operations it starts don't call it again.
        let hook = self.hook.lock().take();
        if let Some(mut hook) = hook {
            hook(io);
            let mut slot = self.hook.lock();
            if slot.is_none() {
                *slot = Some(hook);
            }
        }
        let (Io::LoadCatalog(name) | Io::Check(name) | Io::Execute(name)) = io;
        let mut databases = self.databases.lock();
        let database = databases.entry(name.clone()).or_default();
        let error = |message: &str, code: Option<&str>, connection_failure| {
            Err(WorkspaceError::DatabaseConnectionError(
                DatabaseConnectionError {
                    message: message.to_string(),
                    code: code.map(str::to_string),
                    connection_failure,
                },
            ))
        };
        match database.fault {
            Fault::None => Ok(()),
            Fault::Refused => error("connection refused", None, true),
            Fault::Terminated => {
                database.fault = Fault::None;
                error(
                    "terminating connection due to administrator command",
                    Some("57P01"),
                    true,
                )
            }
            Fault::Denied if matches!(io, Io::LoadCatalog(_)) => {
                error("permission denied for table pg_proc", Some("42501"), false)
            }
            Fault::Denied => Ok(()),
        }
    }

    /// The index of `snapshot` if it is a catalog of the recording, built once. A workspace
    /// builds the index of a catalog on its first use, which took most of a short walk: the
    /// simulations start a live and a scratch workspace for every walk.
    pub(super) fn catalog_base(
        &self,
        snapshot: &Arc<Snapshot>,
    ) -> Option<Arc<pgls_catalog::CatalogBase>> {
        if !self
            .recording
            .catalogs
            .iter()
            .any(|catalog| Arc::ptr_eq(catalog, snapshot))
        {
            return None;
        }
        let mut bases = self.recording.bases.lock();
        if let Some(base) = bases.iter().find(|base| base.is_built_from(snapshot)) {
            return Some(Arc::clone(base));
        }
        let base = Arc::new(pgls_catalog::CatalogBase::new(Arc::clone(snapshot)));
        bases.push(Arc::clone(&base));
        Some(base)
    }

    /// Loads the catalog of the database of `settings`: the one of the schema it had when the
    /// load started.
    pub(super) fn load_catalog(
        &self,
        settings: &DatabaseSettings,
    ) -> Result<Arc<Snapshot>, WorkspaceError> {
        let name = &settings.database;
        {
            let mut loading = self.loading.lock();
            assert!(
                !loading.contains(name),
                "W2: a second load of the catalog of {name} in flight"
            );
            loading.push(name.clone());
        }
        let catalog = self.catalog(name);
        let loaded = self.io(&Io::LoadCatalog(name.clone()));
        self.loading.lock().retain(|loading| loading != name);
        loaded?;
        catalog.ok_or_else(|| WorkspaceError::runtime("The recording has no catalog."))
    }

    /// Checks `statements` against the database of `settings`, with the results recorded for
    /// their texts in the schema it has when the checks return. A text without a recorded result,
    /// e.g. one that an edit within a statement made, finds nothing.
    pub(super) fn check(
        &self,
        settings: &DatabaseSettings,
        statements: Vec<(StatementId, TextRange)>,
    ) -> Result<Vec<(StatementId, TextRange, StatementDatabaseResult)>, WorkspaceError> {
        self.io(&Io::Check(settings.database.clone()))?;
        let checks = self.recording.checks.get(self.schema(&settings.database));
        Ok(statements
            .into_iter()
            .map(|(id, range)| {
                let result = checks
                    .and_then(|checks| checks.get(id.content()))
                    .map(|check| StatementDatabaseResult {
                        diagnostics: check.diagnostics.clone(),
                        plpgsql_checked: check.plpgsql_checked,
                    })
                    .unwrap_or_default();
                (id, range, result)
            })
            .collect())
    }

    /// Executes `sql` on the database of `settings`. A statement that the recording knows changes
    /// the schema; one it doesn't know fails without changing anything, since its effect isn't
    /// recorded.
    pub(super) fn execute(
        &self,
        settings: &DatabaseSettings,
        sql: &str,
    ) -> Result<ExecuteStatementResult, WorkspaceError> {
        self.io(&Io::Execute(settings.database.clone()))?;
        let schema = self.schema(&settings.database);
        let changed = self
            .recording
            .executions
            .iter()
            .find(|(from, statement, _)| *from == schema && statement.trim() == sql.trim());
        let Some((_, _, to)) = changed else {
            return Ok(ExecuteStatementResult {
                message: "The simulation doesn't execute this statement.".to_string(),
                error: Some(ExecuteStatementError {
                    message: "not recorded".to_string(),
                    code: "XX000".to_string(),
                    detail: None,
                    hint: None,
                    position: None,
                }),
                ..Default::default()
            });
        };
        self.set_schema(&settings.database, *to);
        Ok(ExecuteStatementResult {
            message: "Executed.".to_string(),
            ..Default::default()
        })
    }
}

impl Recording {
    /// Records what the test database of `pool` answers. Each schema of `schemas` is made by
    /// running its statements after those of the schemas before it, and gets its catalog and the
    /// results of the checks of the top-level statements of each text of `statements`, as a pull
    /// of the text's diagnostics with the checks finds them. `executions` are the statements that
    /// change one schema into another, `(from, statement, to)`, which the simulation's databases
    /// apply when they execute one.
    #[allow(
        clippy::expect_used,
        reason = "a recording should fail loudly on what it didn't expect"
    )]
    pub async fn record(
        pool: &sqlx::PgPool,
        schemas: &[&[&str]],
        statements: &[&str],
        executions: Vec<(usize, String, usize)>,
    ) -> Self {
        use sqlx::Executor;

        use crate::Workspace;
        use crate::features::diagnostics::{DatabaseChecks, PullFileDiagnosticsParams};
        use crate::workspace::{
            CloseFileParams, InvalidateSchemaCacheParams, OpenFileParams,
            RegisterProjectFolderParams, SchemaCacheScope, UpdateSettingsParams,
        };
        use pgls_analyse::RuleCategories;
        use pgls_configuration::PartialConfiguration;
        use pgls_configuration::database::PartialDatabaseConfiguration;
        use pgls_fs::PgLSPath;

        let database = pool
            .connect_options()
            .get_database()
            .expect("a database")
            .to_string();
        let workspace = super::WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .expect("a project");
        let mut configuration = PartialConfiguration::init();
        // The connection options of the test database, as the other database tests have them.
        configuration.db = Some(PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            database: Some(database),
            ..Default::default()
        });

        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration,
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            })
            .expect("valid settings");

        let path = PgLSPath::new("recording.sql");
        let mut recording = Recording {
            catalogs: Vec::new(),
            checks: Vec::new(),
            executions,
            bases: Mutex::default(),
        };
        for schema in schemas {
            for statement in *schema {
                pool.execute(sqlx::AssertSqlSafe(*statement))
                    .await
                    .expect("make the recorded schema");
            }
            workspace
                .invalidate_schema_cache(InvalidateSchemaCacheParams {
                    scope: SchemaCacheScope::All,
                })
                .expect("invalidate the catalog");
            let catalog = Snapshot::load(pool).await.expect("load the catalog");
            recording.catalogs.push(Arc::new(catalog));

            let mut checks = HashMap::new();
            for text in statements {
                workspace
                    .open_file(OpenFileParams {
                        project_key,
                        path: path.clone(),
                        content: text.to_string(),
                        version: 1,
                    })
                    .expect("open the recorded text");
                workspace
                    .pull_file_diagnostics(PullFileDiagnosticsParams {
                        project_key,
                        path: path.clone(),
                        categories: RuleCategories::all(),
                        max_diagnostics: u32::MAX,
                        only: vec![],
                        skip: vec![],
                        database_checks: DatabaseChecks::Run,
                    })
                    .expect("check the recorded text");
                let doc = workspace.document(&path).expect("the recorded text");
                for (statement, _) in doc.top_level_statements() {
                    let id = StatementId::new(statement);
                    if let Some(result) = doc.database_results().first_result(&id) {
                        let check = RecordedCheck {
                            diagnostics: result.diagnostics.clone(),
                            plpgsql_checked: result.plpgsql_checked,
                        };
                        checks.insert(statement.to_string(), check);
                    }
                }
                workspace
                    .close_file(CloseFileParams {
                        project_key,
                        path: path.clone(),
                    })
                    .expect("close the recorded text");
            }
            recording.checks.push(checks);
        }
        recording
    }
}

/// What the checks of the core's invariants after the steps of a simulation remember, see
/// [`super::WorkspaceServer::check_core`].
#[derive(Default)]
pub struct CoreChecks {
    /// The newest settings version each document had (W1).
    settings_versions: HashMap<pgls_fs::PgLSPath, u64>,
}

impl super::WorkspaceServer {
    /// Checks the invariants of its core that hold after every step of a simulation: no document
    /// gets older settings than it had (W1), and the catalog the core keeps of each connection is
    /// the one its simulated database has now (W3). The simulated database changes its schema
    /// only when the workspace executes a statement, which steps the schema change right after.
    pub fn check_core(&self, checks: &mut CoreChecks) {
        let Some(simulated) = &self.database.simulated else {
            return;
        };
        let state = self.state.lock();
        state.check_settings_only_get_newer(&mut checks.settings_versions);
        state.check_catalogs(|key, catalog| {
            simulated
                .catalog(&key.database)
                .is_some_and(|current| Arc::ptr_eq(&current, catalog))
        });
    }

    /// Checks what holds once no request has anything left to do (W5). A simulated workspace
    /// holds no pools.
    pub fn check_quiescent_core(&self) {
        self.state.lock().check_quiescent(&[]);
    }
}
