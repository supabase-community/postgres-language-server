//! A database for the deterministic simulations of the language server, which a
//! [`super::WorkspaceServer::simulated`] talks to instead of Postgres. It answers the shell's
//! catalog loads and executed statements with what the test database answered
//! once ([`Recording::record`]), so that only the orders, the faults and the time are the
//! simulation's choice. It answers at once, on the thread that asks, and starts no thread.
//!
//! Before it answers, it calls the simulation's hook ([`SimulatedDatabase::set_hook`]) with the
//! [`Io`], so that the simulation can do what happens while the operation is in flight: edit the
//! documents, change the settings or the schema, break or repair the database, and let time pass.
//! A catalog load answers with the schema the database had when it started, a look with whether the
//! [`CatalogMark`] of that moment is another one than that of the loaded catalog, and both fail with the
//! fault the database has when it returns. The hook isn't called for the operations that the hook
//! itself starts, so the operations in flight are at most two deep.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use pgls_catalog::{CatalogComparison, CatalogMark, Snapshot};
use serde::{Deserialize, Serialize};

use super::catalogs::{CatalogChange, LoadedCatalog};
use super::{BackoffDurations, Clock};
use crate::WorkspaceError;
use crate::diagnostics::DatabaseConnectionError;
use crate::features::code_actions::{ExecuteStatementError, ExecuteStatementResult};
use crate::settings::DatabaseSettings;

/// What a database of the simulation answers: the catalog of each schema it can have, and which
/// executed statements change one schema into another.
#[derive(Serialize, Deserialize)]
pub struct Recording {
    /// The catalog of each schema.
    catalogs: Vec<Arc<Snapshot>>,
    /// The executed statements that change a schema, `(from, statement, to)`.
    executions: Vec<(usize, String, usize)>,
    /// The index of each catalog, built once for all the workspaces of the simulations, see
    /// [`SimulatedDatabase::catalog_base`].
    #[serde(skip)]
    bases: Mutex<Vec<Arc<pgls_catalog::CatalogBase>>>,
    /// The catalogs of each database, by its name, schema and [`Database::changes`]: like those that a
    /// workspace loads, they have different revisions, also if a database has the schema of another
    /// one or gets one again that it had before.
    #[serde(skip)]
    loaded: Mutex<HashMap<(String, usize, usize), Arc<Snapshot>>>,
}

/// After how many changes of its schema a database has the same revision again. More changes than
/// that between two settles are rare, and each catalog is copied and indexed once.
const REVISIONS: usize = 8;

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
    /// Looks whether the schema changed, and loads it if so.
    CheckCatalog(String),
    Execute(String),
}

/// The schema and the fault of a database of the simulation.
#[derive(Clone, Copy, Debug, Default)]
struct Database {
    schema: usize,
    /// How often the schema changed, modulo [`REVISIONS`].
    changes: usize,
    /// How often the server was replaced by another one, see [`SimulatedDatabase::replace`].
    server: usize,
    /// How many transactions changed the schema on this server, and those before it.
    transactions: usize,
    fault: Fault,
    /// Whether something else than the workspace changed the schema, and no load or look has seen
    /// it since.
    migrated: bool,
    replicas: Replicas,
    /// How many looks and loads there were while there was a replica, to spread them.
    spread: u32,
}

/// Whether the connections to a [`Database`] are spread over the server and a replica of it.
#[derive(Clone, Copy, Debug, Default)]
enum Replicas {
    #[default]
    None,
    /// The replica has what the server has.
    Current,
    /// The replica still has the state of the server when it began to lag.
    Lagging {
        schema: usize,
        changes: usize,
        transactions: usize,
    },
}

/// What the connections of a look and a load of a [`Database`] see.
struct Seen {
    /// The state that the look finds.
    look: Database,
    /// The states that the queries of the load read, one for each server. A load from both has the
    /// catalog of the last one.
    load: Vec<Database>,
}

impl Database {
    /// The database as its replica has it, if there is one.
    fn on_replica(self) -> Option<Self> {
        // Another server, which no replacement gets.
        let server = usize::MAX - self.server;
        match self.replicas {
            Replicas::None => None,
            Replicas::Current => Some(Self { server, ..self }),
            Replicas::Lagging {
                schema,
                changes,
                transactions,
            } => Some(Self {
                schema,
                changes,
                transactions,
                server,
                ..self
            }),
        }
    }

    /// Whether a replica has another schema than the server.
    fn lags(self) -> bool {
        self.on_replica()
            .is_some_and(|replica| replica.transactions != self.transactions)
    }

    /// The servers that the next look and its load are on.
    fn spread(&mut self) -> Seen {
        let primary = *self;
        let Some(replica) = primary.on_replica() else {
            return Seen {
                look: primary,
                load: vec![primary],
            };
        };
        // In no order that the steps of a walk could follow.
        self.spread = self.spread.wrapping_add(0x9E37_79B9);
        let random = self.spread.wrapping_mul(0x85EB_CA6B) >> 16;
        Seen {
            look: if random.is_multiple_of(2) {
                primary
            } else {
                replica
            },
            load: match random / 2 % 4 {
                0 => vec![primary],
                1 => vec![replica],
                2 => vec![replica, primary],
                _ => vec![primary, replica],
            },
        }
    }

    fn mark(self) -> CatalogMark {
        CatalogMark::simulated(self.server, self.transactions, self.transactions)
    }
}

/// What is left of `mark` after a load whose queries read the states `seen`.
fn mark_of_load(mark: CatalogMark, seen: &[Database]) -> CatalogMark {
    let points: Vec<_> = seen.iter().map(|database| database.mark()).collect();
    mark.if_on_one_server(&points)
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
        self.catalog_of(database, self.database(database))
    }

    /// The catalog of `database` in the state `then`.
    fn catalog_of(&self, database: &str, then: Database) -> Option<Arc<Snapshot>> {
        let Database {
            schema, changes, ..
        } = then;
        let recorded = self.recording.catalogs.get(schema)?;
        let mut loaded = self.recording.loaded.lock();
        let revision = loaded.len() as u64 + 1;
        let catalog = loaded
            .entry((database.to_string(), schema, changes))
            .or_insert_with(|| {
                let mut catalog = Snapshot::clone(recorded);
                catalog.revision = revision;
                Arc::new(catalog)
            });
        Some(Arc::clone(catalog))
    }

    /// Gives `database` the schema `schema`, e.g. to make a fresh workspace see what another
    /// executed.
    pub fn set_schema(&self, database: &str, schema: usize) {
        let mut databases = self.databases.lock();
        let database = databases.entry(database.to_string()).or_default();
        if database.schema != schema {
            database.schema = schema;
            database.changes = (database.changes + 1) % REVISIONS;
            database.transactions += 1;
        }
    }

    /// Replaces the server of `database` by one with the schema `schema` whose transactions have the
    /// same numbers, like a container that is created again with an edited init script. The workspace
    /// has to find it out itself.
    pub fn replace(&self, database: &str, schema: usize) {
        let mut databases = self.databases.lock();
        let database = databases.entry(database.to_string()).or_default();
        database.schema = schema;
        database.changes = (database.changes + 1) % REVISIONS;
        database.server += 1;
        database.migrated = true;
        database.replicas = Replicas::None;
    }

    /// Gives `database` the schema `schema` as a migration outside of the workspace does, which the
    /// workspace has to find out itself.
    pub fn migrate(&self, database: &str, schema: usize) {
        self.set_schema(database, schema);
        if let Some(database) = self.databases.lock().get_mut(database) {
            database.migrated = true;
        }
    }

    /// From now on, the connections to `database` are spread over the server and a replica, which
    /// keeps the schema of this moment until it [catches up](Self::catch_up).
    pub fn lag(&self, database: &str) {
        let mut databases = self.databases.lock();
        let database = databases.entry(database.to_string()).or_default();
        database.migrated |= database.lags();
        database.replicas = Replicas::Lagging {
            schema: database.schema,
            changes: database.changes,
            transactions: database.transactions,
        };
    }

    /// The replica of `database` catches up, if there is one, and doesn't lag from now on. The
    /// connections stay spread.
    pub fn catch_up(&self, database: &str) {
        let mut databases = self.databases.lock();
        let database = databases.entry(database.to_string()).or_default();
        // Only a look finds out whether the workspace has the schema that the replica had.
        database.migrated |= database.lags();
        if matches!(database.replicas, Replicas::Lagging { .. }) {
            database.replicas = Replicas::Current;
        }
    }

    /// The servers of the next look or load of `database`.
    fn spread(&self, database: &str) -> Seen {
        let mut databases = self.databases.lock();
        let database = databases.entry(database.to_string()).or_default();
        database.spread()
    }

    /// Whether the workspace may have another schema than `database`, until it looks.
    fn may_be_outdated(&self, database: &str) -> bool {
        let database = self.database(database);
        database.migrated || database.lags()
    }

    /// The workspace saw `database` as it was at `then`.
    fn seen(&self, database: &str, then: Database) {
        if let Some(database) = self.databases.lock().get_mut(database)
            && (database.schema, database.changes) == (then.schema, then.changes)
        {
            database.migrated = false;
        }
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
        let (Io::LoadCatalog(name) | Io::CheckCatalog(name) | Io::Execute(name)) = io;
        let mut databases = self.databases.lock();
        let database = databases.entry(name.clone()).or_default();
        let error = |message: &str, code: Option<&str>, connection_failure| {
            Err(WorkspaceError::DatabaseConnectionError(
                DatabaseConnectionError {
                    message: message.to_string(),
                    code: code.map(str::to_string),
                    connection_failure,
                    loading: false,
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
            Fault::Denied if !matches!(io, Io::Execute(_)) => {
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
        if !(self.recording.loaded.lock().values()).any(|catalog| Arc::ptr_eq(catalog, snapshot)) {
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
    ) -> Result<LoadedCatalog, WorkspaceError> {
        let name = &settings.database;
        {
            let mut loading = self.loading.lock();
            assert!(
                !loading.contains(name),
                "W2: a second load of the catalog of {name} in flight"
            );
            loading.push(name.clone());
        }
        let seen = self.spread(name).load;
        let then = seen.last().copied().unwrap_or_default();
        let catalog = self.catalog_of(name, then);
        let loaded = self.io(&Io::LoadCatalog(name.clone()));
        self.loading.lock().retain(|loading| loading != name);
        loaded?;
        self.seen(name, then);
        let catalog =
            catalog.ok_or_else(|| WorkspaceError::runtime("The recording has no catalog."))?;
        Ok(LoadedCatalog {
            catalog,
            mark: Some(mark_of_load(then.mark(), &seen)),
        })
    }

    /// Compares `loaded` with the catalog of the schema that the database of `settings` had when
    /// the look started.
    pub(super) fn check_catalog(
        &self,
        settings: &DatabaseSettings,
        loaded: &LoadedCatalog,
    ) -> CatalogChange {
        let name = &settings.database;
        let seen = self.spread(name);
        let then = seen.load.last().copied().unwrap_or_default();
        let catalog = self.catalog_of(name, then);
        let checked = self.io(&Io::CheckCatalog(name.clone()));
        let (Ok(()), Some(catalog), Some(mark)) = (checked, catalog, &loaded.mark) else {
            return CatalogChange::Unknown;
        };
        match mark.compare_with(seen.look.mark()) {
            CatalogComparison::Same(mark) => {
                self.seen(name, seen.look);
                CatalogChange::None(mark)
            }
            CatalogComparison::Changed(mark) => {
                self.seen(name, then);
                CatalogChange::Reloaded(LoadedCatalog {
                    catalog,
                    mark: Some(mark_of_load(mark, &seen.load)),
                })
            }
        }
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
    /// running its statements after those of the schemas before it, and gets its catalog.
    /// `executions` are the statements that change one schema into another,
    /// `(from, statement, to)`, which the simulation's databases apply when they execute one.
    #[allow(
        clippy::expect_used,
        reason = "a recording should fail loudly on what it didn't expect"
    )]
    pub async fn record(
        pool: &sqlx::PgPool,
        schemas: &[&[&str]],
        executions: Vec<(usize, String, usize)>,
    ) -> Self {
        use sqlx::Executor;

        let mut recording = Recording {
            catalogs: Vec::new(),
            executions,
            bases: Mutex::default(),
            loaded: Mutex::default(),
        };
        for schema in schemas {
            for statement in *schema {
                pool.execute(sqlx::AssertSqlSafe(*statement))
                    .await
                    .expect("make the recorded schema");
            }
            let catalog = Snapshot::load(pool).await.expect("load the catalog");
            recording.catalogs.push(Arc::new(catalog));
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
    /// the one its simulated database has now (W3), unless something else than the workspace changed
    /// the schema. A statement that the workspace executes steps the schema change right after.
    pub fn check_core(&self, checks: &mut CoreChecks) {
        let Some(simulated) = &self.database.simulated else {
            return;
        };
        let state = self.state.lock();
        state.check_settings_only_get_newer(&mut checks.settings_versions);
        state.check_catalogs(|key, catalog| {
            simulated.may_be_outdated(&key.database)
                || simulated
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
