use std::sync::Arc;

#[cfg(feature = "db")]
use parking_lot::Mutex;
use parking_lot::RwLock;
use pgls_catalog::Snapshot;

use crate::WorkspaceError;

#[cfg(feature = "db")]
use sqlx::{PgPool, postgres::PgConnectOptions};
#[cfg(feature = "db")]
use std::collections::HashMap;

#[cfg(feature = "db")]
use super::{
    backoff::{Backoff, BackoffDurations},
    connection_key::ConnectionKey,
    last_used::LastUsed,
};
#[cfg(feature = "db")]
use crate::diagnostics::DatabaseConnectionError;
#[cfg(feature = "db")]
use std::time::Duration;

/// How long the snapshot of a connection may stay unused before it is dropped. A snapshot of a
/// large database takes megabytes (see the snapshot memory test), and one that nobody looks at
/// for that long can be loaded again, which takes well under a second for a local database.
#[cfg(feature = "db")]
const SNAPSHOT_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How often [`SnapshotManager::load`] looks for idle snapshots at most.
#[cfg(feature = "db")]
const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// The snapshot of a connection, once it loaded.
#[cfg(feature = "db")]
#[derive(Default)]
struct SnapshotSlot {
    state: Mutex<SlotState>,
    last_used: LastUsed,
}

#[cfg(feature = "db")]
#[derive(Default)]
struct SlotState {
    snapshot: Option<Arc<Snapshot>>,
    /// The last failure to load the snapshot on a working connection, e.g. because a catalog
    /// table may not be read.
    failure: Option<LoadFailure>,
}

/// A snapshot query that failed on a working connection. Unlike a connection failure, which the
/// connection manager backs off, it would fail the same way on the next request, so the snapshot
/// isn't loaded again with the same connection options until the backoff ends.
#[cfg(feature = "db")]
struct LoadFailure {
    error: DatabaseConnectionError,
    backoff: Backoff,
    /// The options of the pool that the snapshot failed to load with. The connection manager
    /// creates a pool with new options when the settings change in a way that [ConnectionKey]
    /// doesn't cover, e.g. the password or the startup options, which may fix the failure.
    connect_options: Arc<PgConnectOptions>,
}

#[cfg(feature = "db")]
impl LoadFailure {
    /// Whether it happened with the options of `pool`, so loading with it again would fail the
    /// same way.
    fn applies_to(&self, pool: &PgPool) -> bool {
        Arc::ptr_eq(&self.connect_options, &pool.connect_options())
    }
}

/// Manages database snapshot storage and retrieval.
///
/// In db mode: supports loading from database connections and/or JSON.
/// In no-db mode: only supports loading from JSON.
///
/// Common API (both modes):
/// - `set()` - Set schema from JSON string
/// - `get()` - Get the current schema
/// - `clear()` - Clear the current schema
///
/// DB-only API:
/// - `load()` - Load schema from database connection
/// - `clear_all_connections()` - Clear the schemas of all connections
pub(super) struct SnapshotManager {
    /// Connection-based snapshots (db mode only). Each connection has its own lock, held while
    /// its snapshot loads, so that a slow or unreachable database doesn't block the others.
    #[cfg(feature = "db")]
    db_schemas: RwLock<HashMap<ConnectionKey, Arc<SnapshotSlot>>>,

    /// When the snapshots were last checked for idle ones. The workspace starts at zero, so the
    /// first sweep is one interval after it.
    #[cfg(feature = "db")]
    last_idle_sweep: LastUsed,

    /// How long a snapshot that failed to load isn't loaded again.
    #[cfg(feature = "db")]
    backoff: BackoffDurations,

    /// JSON-loaded schema (available in both modes)
    schema: RwLock<Option<Arc<Snapshot>>>,
}

impl SnapshotManager {
    pub(crate) fn new(#[cfg(feature = "db")] backoff: BackoffDurations) -> Self {
        Self {
            #[cfg(feature = "db")]
            db_schemas: RwLock::new(HashMap::new()),
            #[cfg(feature = "db")]
            last_idle_sweep: LastUsed::default(),
            #[cfg(feature = "db")]
            backoff,
            schema: RwLock::new(None),
        }
    }

    // ==================== Common API (both modes) ====================

    /// Set schema from JSON string.
    pub(super) fn set(&self, json: &str) -> Result<(), WorkspaceError> {
        let schema: Snapshot = serde_json::from_str(json)
            .map_err(|e| WorkspaceError::runtime(&format!("Invalid schema JSON: {e}")))?;
        *self.schema.write() = Some(Arc::new(schema));
        Ok(())
    }

    /// Get the current schema if available.
    pub(super) fn get(&self) -> Option<Arc<Snapshot>> {
        self.schema.read().clone()
    }

    /// Clear the current schema.
    pub(super) fn clear(&self) {
        *self.schema.write() = None;
    }

    // ==================== DB-only API ====================

    /// Load schema from a database connection, for a request that came in at `now`.
    /// Returns cached schema if available, otherwise loads it with `fetch`, which queries the
    /// database and returns when the queries returned: a failure is backed off from then.
    #[cfg(feature = "db")]
    pub(super) fn load(
        &self,
        pool: &PgPool,
        now: Duration,
        fetch: impl FnOnce() -> (Result<Snapshot, WorkspaceError>, Duration),
    ) -> Result<Arc<Snapshot>, WorkspaceError> {
        let key: ConnectionKey = pool.into();

        // The map is only locked to find the connection's slot, never during network I/O.
        let existing = self.db_schemas.read().get(&key).cloned();
        let slot = match existing {
            Some(slot) => slot,
            None => Arc::clone(self.db_schemas.write().entry(key).or_default()),
        };

        slot.last_used.touch(now);
        self.drop_idle_snapshots(now);

        // Callers for the same connection wait for one load instead of starting their own.
        let mut state = slot.state.lock();
        if let Some(cache) = state.snapshot.as_ref() {
            return Ok(Arc::clone(cache));
        }
        // A failure with other connection options doesn't say anything about these.
        if state
            .failure
            .as_ref()
            .is_some_and(|failure| !failure.applies_to(pool))
        {
            state.failure = None;
        }
        if let Some(failure) = state.failure.as_ref()
            && failure.backoff.is_active(now)
        {
            tracing::debug!(
                "Skipping the schema snapshot during backoff until {:?} after the start: {}",
                failure.backoff.next_retry_at(),
                failure.error.message
            );
            return Err(WorkspaceError::DatabaseConnectionError(
                failure.error.clone(),
            ));
        }

        // Load the snapshot from the database. A failure leaves the slot empty, to retry after a
        // connection failure right away and after a failing query once its backoff ends.
        let (loaded, returned_at) = fetch();
        let loaded = match loaded {
            Ok(snapshot) => Arc::new(snapshot),
            Err(err) => {
                // A connection failure is backed off by the connection manager.
                if let WorkspaceError::DatabaseConnectionError(error) = &err
                    && !error.connection_failure
                {
                    let backoff = Backoff::after_failure(
                        state.failure.as_ref().map(|failure| &failure.backoff),
                        self.backoff,
                        returned_at,
                    );
                    tracing::warn!(
                        "Failed to load the schema snapshot. Retrying after {:?}: {}",
                        backoff.delay(),
                        error.message
                    );
                    state.failure = Some(LoadFailure {
                        error: error.clone(),
                        backoff,
                        connect_options: pool.connect_options(),
                    });
                }
                return Err(err);
            }
        };
        state.snapshot = Some(Arc::clone(&loaded));
        state.failure = None;
        Ok(loaded)
    }

    /// Drops the snapshots of the connections for which `is_used` is false, e.g. because no
    /// configuration points at them any more.
    #[cfg(feature = "db")]
    pub(crate) fn retain(&self, is_used: impl Fn(&ConnectionKey) -> bool) {
        self.db_schemas.write().retain(|key, _| {
            let used = is_used(key);
            if !used {
                tracing::debug!(
                    "Dropping the snapshot of {}:{}/{}, which no configuration uses",
                    key.host,
                    key.port,
                    key.database
                );
            }
            used
        });
    }

    /// The number of connections with a snapshot slot.
    #[cfg(all(test, feature = "db"))]
    pub(crate) fn connection_count(&self) -> usize {
        self.db_schemas.read().len()
    }

    /// Drops the snapshots that weren't used for [`SNAPSHOT_IDLE_TIMEOUT`] at `now`, looking at
    /// most once per [`IDLE_SWEEP_INTERVAL`]. They are loaded again on the next use.
    #[cfg(feature = "db")]
    fn drop_idle_snapshots(&self, now: Duration) {
        if self.last_idle_sweep.idle_for(now) < IDLE_SWEEP_INTERVAL {
            return;
        }
        self.last_idle_sweep.touch(now);
        let is_idle = |slot: &SnapshotSlot| slot.last_used.idle_for(now) > SNAPSHOT_IDLE_TIMEOUT;
        if !self.db_schemas.read().values().any(|slot| is_idle(slot)) {
            return;
        }
        self.db_schemas.write().retain(|key, slot| {
            let idle = is_idle(slot);
            if idle {
                tracing::debug!(
                    "Dropping the snapshot of {}:{}/{}, unused for {:?}",
                    key.host,
                    key.port,
                    key.database,
                    slot.last_used.idle_for(now)
                );
            }
            !idle
        });
    }

    /// Clear the snapshot for a specific connection.
    #[cfg(feature = "db")]
    pub(super) fn clear_connection(&self, pool: &PgPool) {
        let key: ConnectionKey = pool.into();
        let mut schemas = self.db_schemas.write();
        schemas.remove(&key);
    }

    /// Clear all connection-based snapshots.
    #[cfg(feature = "db")]
    pub(super) fn clear_all_connections(&self) {
        let mut schemas = self.db_schemas.write();
        schemas.clear();
    }

    /// Clear everything (both JSON schema and all db connections in db mode).
    pub(super) fn clear_all(&self) {
        self.clear();
        #[cfg(feature = "db")]
        self.clear_all_connections();
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use super::super::runtime::WorkspaceRuntime;
    use super::*;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::time::Instant;

    const START: Duration = Duration::ZERO;

    /// Loads the snapshot of `pool` on `runtime`, as the workspace does, and says that the
    /// queries returned at `returned_at`.
    fn fetch<'a>(
        runtime: &'a WorkspaceRuntime,
        pool: &'a PgPool,
        returned_at: Duration,
    ) -> impl FnOnce() -> (Result<Snapshot, WorkspaceError>, Duration) + 'a {
        move || {
            let pool = pool.clone();
            let loaded = runtime
                .run(async move { Snapshot::load(&pool).await })
                .and_then(|loaded| loaded.map_err(WorkspaceError::from));
            (loaded, returned_at)
        }
    }

    fn key(database: &str) -> ConnectionKey {
        ConnectionKey {
            host: "127.0.0.1".to_string(),
            port: 5432,
            username: "postgres".to_string(),
            database: database.to_string(),
        }
    }

    fn insert(manager: &SnapshotManager, database: &str) {
        let slot = SnapshotSlot::default();
        slot.state.lock().snapshot = Some(Arc::new(Snapshot::default()));
        manager
            .db_schemas
            .write()
            .insert(key(database), Arc::new(slot));
    }

    fn databases(manager: &SnapshotManager) -> Vec<String> {
        let mut databases: Vec<_> = manager
            .db_schemas
            .read()
            .keys()
            .map(|key| key.database.clone())
            .collect();
        databases.sort();
        databases
    }

    #[test]
    fn unused_snapshots_are_dropped() {
        let manager = SnapshotManager::new(BackoffDurations::default());
        insert(&manager, "one");
        insert(&manager, "two");

        manager.retain(|key| key.database == "two");
        assert_eq!(databases(&manager), ["two"]);
    }

    /// A snapshot is dropped once it is unused for longer than [`SNAPSHOT_IDLE_TIMEOUT`], by the
    /// first load at least [`IDLE_SWEEP_INTERVAL`] after the last sweep.
    #[test]
    fn idle_snapshots_are_dropped() {
        let manager = SnapshotManager::new(BackoffDurations::default());
        insert(&manager, "idle");
        insert(&manager, "busy");
        let busy = |now| manager.db_schemas.read()[&key("busy")].last_used.touch(now);

        // The first sweep is an interval after the start; `idle` is used too recently.
        manager.drop_idle_snapshots(START + IDLE_SWEEP_INTERVAL);
        // At the timeout, `idle` isn't idle yet.
        let last_sweep = START + SNAPSHOT_IDLE_TIMEOUT;
        busy(last_sweep);
        manager.drop_idle_snapshots(last_sweep);
        assert_eq!(databases(&manager), ["busy", "idle"]);

        // Once it is idle, it stays until the next sweep is due.
        let not_due = last_sweep + IDLE_SWEEP_INTERVAL - Duration::from_millis(1);
        busy(not_due);
        manager.drop_idle_snapshots(not_due);
        assert_eq!(databases(&manager), ["busy", "idle"]);

        let due = last_sweep + IDLE_SWEEP_INTERVAL;
        busy(due);
        manager.drop_idle_snapshots(due);
        assert_eq!(databases(&manager), ["busy"]);
    }

    /// A snapshot query that fails on a working connection, here because the role may not read
    /// `pg_proc`, isn't run again on every request, but only once its backoff ends.
    #[pgls_test_utils::db_test]
    async fn failing_snapshot_queries_are_backed_off(test_db: sqlx::PgPool) {
        use sqlx::Executor;

        // The pool's connections run as `test_login`, a role of the test migrations that isn't a
        // superuser. The revoke only affects the test's own database.
        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let options = test_db
            .connect_options()
            .as_ref()
            .clone()
            .options([("role", "test_login")]);
        let pool = sqlx::PgPool::connect_lazy_with(options);
        let manager = SnapshotManager::new(BackoffDurations::default());
        let runtime = WorkspaceRuntime::default();
        let load = |now, returned_at| manager.load(&pool, now, fetch(&runtime, &pool, returned_at));

        let permission_denied = |result: Result<Arc<Snapshot>, WorkspaceError>| {
            matches!(
                result,
                Err(WorkspaceError::DatabaseConnectionError(error))
                    if error.message.contains("permission denied") && !error.connection_failure
            )
        };
        // The backoff starts when the queries returned, not when the request came in.
        let failed_at = Duration::from_secs(20);
        assert!(permission_denied(load(START, failed_at)));

        // The next requests until the backoff ends get the same error without querying the
        // database again.
        test_db
            .execute("grant select on pg_catalog.pg_proc to public")
            .await
            .unwrap();
        let retry_at = failed_at + BackoffDurations::default().initial;
        assert!(permission_denied(load(START, START)));
        assert!(permission_denied(load(
            retry_at - Duration::from_millis(1),
            retry_at
        )));

        assert!(load(retry_at, retry_at).is_ok());
        assert!(
            manager.db_schemas.read()[&ConnectionKey::from(&pool)]
                .state
                .lock()
                .failure
                .is_none()
        );
    }

    /// A snapshot that failed to load is loaded again right away with other connection options
    /// for the same database and user, e.g. without a startup `role` that may not read `pg_proc`.
    #[pgls_test_utils::db_test]
    async fn failing_snapshot_queries_are_retried_with_other_options(test_db: sqlx::PgPool) {
        use sqlx::Executor;

        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let restricted = sqlx::PgPool::connect_lazy_with(
            test_db
                .connect_options()
                .as_ref()
                .clone()
                .options([("role", "test_login")]),
        );
        let manager = SnapshotManager::new(BackoffDurations::default());
        let runtime = WorkspaceRuntime::default();
        assert!(matches!(
            manager.load(&restricted, START, fetch(&runtime, &restricted, START)),
            Err(WorkspaceError::DatabaseConnectionError(error)) if !error.connection_failure
        ));

        let unrestricted =
            sqlx::PgPool::connect_lazy_with(test_db.connect_options().as_ref().clone());
        assert_eq!(
            ConnectionKey::from(&restricted),
            ConnectionKey::from(&unrestricted)
        );
        assert!(
            manager
                .load(&unrestricted, START, fetch(&runtime, &unrestricted, START))
                .is_ok()
        );
    }

    /// A pool for `database` on port `port` of localhost that waits at most `timeout` for a
    /// connection. It only connects when it's used.
    fn lazy_pool(
        runtime: &WorkspaceRuntime,
        port: u16,
        database: &str,
        timeout: Duration,
    ) -> Result<PgPool, WorkspaceError> {
        let options = PgConnectOptions::new()
            .host("127.0.0.1")
            .port(port)
            .username("postgres")
            .database(database);
        runtime.run(async move {
            PgPoolOptions::new()
                .acquire_timeout(timeout)
                .connect_lazy_with(options)
        })
    }

    /// While the snapshot of a database that doesn't answer loads, the snapshots of the other
    /// databases are still served.
    #[test]
    fn a_slow_database_does_not_block_the_others() {
        // Never answers, like a database that hangs.
        let hanging = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        hanging.set_nonblocking(true).unwrap();
        let timeout = Duration::from_secs(3);
        let manager = SnapshotManager::new(BackoffDurations::default());
        let runtime = WorkspaceRuntime::default();
        let slow = lazy_pool(
            &runtime,
            hanging.local_addr().unwrap().port(),
            "slow",
            timeout,
        )
        .unwrap();
        insert(&manager, "cached");
        let cached = lazy_pool(&runtime, key("cached").port, "cached", timeout).unwrap();

        std::thread::scope(|scope| {
            let slow_load =
                scope.spawn(|| manager.load(&slow, START, fetch(&runtime, &slow, START)));

            // Wait until the slow load connected, so that it's waiting for the database.
            let start = Instant::now();
            let _connection = loop {
                match hanging.accept() {
                    Ok((connection, _)) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < timeout, "the slow load didn't connect");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("{error}"),
                }
            };

            let start = Instant::now();
            assert!(
                manager
                    .load(&cached, START, fetch(&runtime, &cached, START))
                    .is_ok()
            );
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "the cached snapshot waited for the slow database: {:?}",
                start.elapsed()
            );
            assert!(!slow_load.is_finished());

            assert!(slow_load.join().unwrap().is_err());
        });
    }
}
