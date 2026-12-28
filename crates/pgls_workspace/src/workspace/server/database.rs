use std::collections::HashMap;
use std::io;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use pgls_catalog::{CatalogComparison, CatalogMark, LOAD_CONNECTIONS_MAX, Snapshot};
use sqlx::{Connection, PgPool, Postgres, pool::PoolOptions, postgres::PgConnectOptions};

use crate::{
    WorkspaceError,
    settings::{DEFAULT_DATABASE_PASSWORD, DatabaseSettings, connection_hostaddr},
};

use super::catalogs::{LoadedCatalog, Looked, POOL_IDLE_TIMEOUT};
use super::connection_key::ConnectionKey;
use super::pgpass::{PassfileTarget, password_from_passfile};
use super::refusal::DatabaseAddress;
use super::runtime::WorkspaceRuntime;

/// The most connections of the pool for the language server's own queries: those of a snapshot
/// load, and as many again for what runs meanwhile, i.e. the sizes that hovers look up, database
/// lints and cancels of executed statements. The acquire timeout also bounds the wait for a free
/// connection, so they would fail if a slow load used up the pool. The pool opens connections
/// only as needed.
pub(super) const POOL_CONNECTIONS_MAX: u32 = 2 * LOAD_CONNECTIONS_MAX;

/// How long the database may send nothing while the catalog loads, before a new connection asks it
/// whether it still works on the load. If it doesn't, or doesn't answer within the same time, the
/// load counts as a connection failure: a VPN that drops or a laptop that sleeps leaves connections
/// that neither answer nor fail. It's the time without a row on any connection, not the time of the
/// load, so a slow link may take as long as it needs. Healthy loads were silent for less than half
/// a second, also with 20,000 tables and on a link of 0.8 Mbit/s with round trips of 200 ms.
const CATALOG_SILENCE_MAX: Duration = Duration::from_secs(30);

/// How long a look whether the schema changed may take. It reads a few catalogs, 31 ms with 5,000
/// tables, so this only ends one on a connection that is gone or behind a lock.
const LOOK_DURATION_MAX: Duration = Duration::from_secs(10);

/// The longest wait for the ping that tests an idle connection before its use. A connection that a
/// NAT timeout, a VPN drop or a sleep of the laptop cut off never answers it. Two seconds are far
/// more than a round trip takes, also over a slow link, and leave most of the default connection
/// timeout of ten to open a new connection.
const IDLE_PING_TIMEOUT_MAX: Duration = Duration::from_secs(2);

/// How long the ping of an idle connection may take if acquiring one may take `acquire_timeout`: at
/// most half of it, so that a short one leaves time to open a new connection as well.
fn idle_ping_timeout(acquire_timeout: Duration) -> Duration {
    IDLE_PING_TIMEOUT_MAX.min(acquire_timeout / 2)
}

/// The connection pools of one database.
#[derive(Clone)]
pub(crate) struct DatabasePools {
    /// The pool for the language server's own queries.
    pub(crate) pool: PgPool,
    /// The pool for the statements a user executes, and for the typecheck, which prepares
    /// statements. Its connections never run the language server's other queries, so the
    /// session state that a statement leaves behind can't leak into them. They cache no
    /// prepared statements, and each user of a connection resets its session with `discard all`
    /// before returning it.
    pub(crate) statement_pool: PgPool,
    /// Where both pools connect to. What may open a connection of a pool runs in
    /// [`DatabaseAddress::unless_refused`], so that it doesn't wait for a database that isn't
    /// running.
    pub(crate) address: DatabaseAddress,
}

impl DatabasePools {
    /// Closes both pools: they open no new connections, and their idle connections close once
    /// the last clone, e.g. of a statement execution that is still running, is dropped.
    fn close(&self) {
        // `close` marks a pool as closed before its future is polled; the future would only wait
        // for the connections that are in use.
        drop(self.pool.close());
        drop(self.statement_pool.close());
    }
}

/// The part of the shell that talks to the databases: the connection pools, the runtime that
/// the queries run on, and the credentials. It decides nothing: the core says which connections
/// a request may use and when their pools are dropped (see [`super::state::Effect`]), and this
/// does it.
#[derive(Default)]
pub(super) struct Database {
    pools: RwLock<HashMap<ConnectionKey, DatabasePools>>,

    /// Where the database queries run.
    pub(super) runtime: WorkspaceRuntime,

    /// The database of a simulation that answers instead of Postgres, see
    /// [`super::WorkspaceServer::simulated`]. The operations that it doesn't answer find no pools.
    #[cfg(feature = "testing")]
    pub(super) simulated: Option<Arc<super::simulated::SimulatedDatabase>>,
}

impl Database {
    /// The pools of the database of `settings`, created unless they exist with the same
    /// settings. `None` if the connection string can't be read.
    ///
    /// The pools are created in the context of the runtime, so that sqlx's maintenance task,
    /// which closes idle connections, runs on it rather than on whatever runtime the calling
    /// thread is in.
    pub(super) fn pools(
        &self,
        settings: &DatabaseSettings,
    ) -> Result<Option<DatabasePools>, WorkspaceError> {
        #[cfg(feature = "testing")]
        if self.simulated.is_some() {
            return Ok(None);
        }
        let key = ConnectionKey::from(settings);
        if let Some(cached) = self.pools.read().get(&key) {
            return Ok(Some(cached.clone()));
        }

        let options = match Self::connect_options(settings) {
            Ok(options) => options,
            Err(err) => {
                tracing::error!("Failed to parse database connection URI: {err}");
                return Ok(None);
            }
        };

        let mut pools = self.pools.write();
        // Another request may have created them meanwhile.
        if let Some(cached) = pools.get(&key) {
            return Ok(Some(cached.clone()));
        }

        let timeout = settings.conn_timeout_secs;
        let ping_timeout = idle_ping_timeout(timeout);
        let pool_options = || {
            PoolOptions::<Postgres>::new()
                .acquire_timeout(timeout)
                .acquire_slow_threshold(Duration::from_secs(2))
                .idle_timeout(POOL_IDLE_TIMEOUT)
                // sqlx's own ping has no limit, so on a silent connection it uses up the acquire
                // timeout.
                .test_before_acquire(false)
                .before_acquire(move |connection, _| {
                    Box::pin(async move {
                        // On an error, sqlx drops the connection and opens a new one. On
                        // `Ok(false)`, it would first send a goodbye on the silent connection.
                        tokio::time::timeout(ping_timeout, connection.ping())
                            .await
                            .map_err(|_| sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))??;
                        Ok(true)
                    })
                })
        };
        let _runtime = self.runtime.enter()?;
        let created = DatabasePools {
            address: DatabaseAddress::new(
                &options,
                connection_hostaddr(settings.connection_string.as_deref()),
            ),
            pool: pool_options()
                .max_connections(POOL_CONNECTIONS_MAX)
                // PgBouncer refuses a login with this parameter by default.
                .connect_lazy_with(options.clone().extra_float_digits(None)),
            // Without cached prepared statements, `discard all` can reset the whole session after
            // a statement.
            //
            // sqlx's `extra_float_digits` stays on purpose, so that a PgBouncer with default
            // settings refuses the login. In transaction mode, the timeout, the statement and the
            // reset can each run on another server connection, so the timeout and the cancels
            // would hit the queries of other clients.
            statement_pool: pool_options().connect_lazy_with(options.statement_cache_capacity(0)),
        };
        pools.insert(key, created.clone());
        Ok(Some(created))
    }

    /// Loads the catalog of the database of `pools`, which are those of `settings`, on the
    /// runtime. If the database goes silent for [`CATALOG_SILENCE_MAX`], its pools are dropped: their
    /// idle connections are as dead as those of the load, so the next request opens new ones.
    pub(super) fn load_catalog(
        &self,
        settings: &DatabaseSettings,
        pools: &DatabasePools,
        with_mark: bool,
    ) -> Result<LoadedCatalog, WorkspaceError> {
        self.load_catalog_unless_silent(settings, pools, with_mark, CATALOG_SILENCE_MAX)
    }

    fn load_catalog_unless_silent(
        &self,
        settings: &DatabaseSettings,
        pools: &DatabasePools,
        with_mark: bool,
        silence_max: Duration,
    ) -> Result<LoadedCatalog, WorkspaceError> {
        let DatabasePools { pool, address, .. } = pools.clone();
        let loaded = self.runtime.run(async move {
            address
                .unless_refused(async {
                    if with_mark {
                        return Snapshot::load_marked(&pool, None, silence_max).await;
                    }
                    let snapshot = Snapshot::load_unless_silent(&pool, silence_max).await?;
                    Ok((snapshot, None))
                })
                .await
        })?;
        if let Err(sqlx::Error::Io(error)) = &loaded
            && error.kind() == io::ErrorKind::TimedOut
        {
            tracing::warn!("Dropping the connections of a schema snapshot: {error}");
            self.drop_pools(&ConnectionKey::from(settings), pools);
        }
        loaded
            .map(|(snapshot, mark)| LoadedCatalog {
                snapshot: Arc::new(snapshot),
                mark,
            })
            .map_err(WorkspaceError::from)
    }

    /// Looks whether the schema of the database of `pools` changed since `catalog` was loaded, from the
    /// state `mark`, for at most [`LOOK_DURATION_MAX`], and loads it again if so.
    pub(super) fn look(
        &self,
        pools: &DatabasePools,
        catalog: &Snapshot,
        mark: &CatalogMark,
    ) -> Result<Looked, WorkspaceError> {
        let (DatabasePools { pool, address, .. }, mark) = (pools.clone(), mark.clone());
        let compared = self.runtime.run({
            let pool = pool.clone();
            async move {
                let compare = address.unless_refused(async {
                    let mut connection = pool.acquire().await?;
                    mark.compare(&mut connection).await
                });
                tokio::time::timeout(LOOK_DURATION_MAX, compare)
                    .await
                    .unwrap_or_else(|_| Err(sqlx::Error::Io(io::ErrorKind::TimedOut.into())))
            }
        })??;
        let mark = match compared {
            CatalogComparison::Same(mark) => return Ok(Looked::Unchanged(mark)),
            CatalogComparison::Changed(mark) => mark,
        };
        let (snapshot, mark) = self.runtime.run(async move {
            Snapshot::load_marked(&pool, Some(mark), CATALOG_SILENCE_MAX).await
        })??;
        let snapshot = Arc::new(snapshot);
        Ok(Looked::reloaded(catalog, LoadedCatalog { snapshot, mark }))
    }

    /// Closes `pools`, and drops them unless other pools took their place for `key` meanwhile.
    fn drop_pools(&self, key: &ConnectionKey, pools: &DatabasePools) {
        pools.close();
        let mut cached = self.pools.write();
        if cached
            .get(key)
            .is_some_and(|cached| cached.pool.is_closed())
        {
            cached.remove(key);
        }
    }

    /// Closes and drops the pools of the connection of `key`, including the one for executed
    /// statements. Closing doesn't wait for anything.
    pub(super) fn drop_connection(&self, key: &ConnectionKey) {
        if let Some(cached) = self.pools.write().remove(key) {
            cached.close();
            tracing::debug!(
                "Closed the pools of {}:{}/{}",
                key.host,
                key.port,
                key.database
            );
        }
    }

    /// Drops the pools of the connection of `key` without closing them, so that the next request
    /// creates new ones. Their idle connections close once the last clone is dropped, e.g. of a
    /// statement that still runs and may be cancelled.
    pub(super) fn forget_pools(&self, key: &ConnectionKey) {
        self.pools.write().remove(key);
    }

    /// The number of connections with pools.
    #[cfg(test)]
    pub(crate) fn pool_count(&self) -> usize {
        self.pools.read().len()
    }

    /// The pools of every database.
    #[cfg(test)]
    pub(crate) fn cached_pools(&self) -> Vec<DatabasePools> {
        self.pools.read().values().cloned().collect()
    }

    /// The options to connect to the database of `settings`: those of its connection string, or
    /// its parameters with the configured password, else the one from the password file, else
    /// the default.
    fn connect_options(settings: &DatabaseSettings) -> Result<PgConnectOptions, sqlx::Error> {
        if let Some(uri) = settings.connection_string.as_ref() {
            return Self::connection_string_options(uri);
        }
        let password = settings
            .password
            .clone()
            .or_else(|| {
                password_from_passfile(&PassfileTarget {
                    host: &settings.host,
                    port: settings.port,
                    database: &settings.database,
                    username: &settings.username,
                })
            })
            .unwrap_or_else(|| DEFAULT_DATABASE_PASSWORD.to_string());
        Ok(PgConnectOptions::new_without_pgpass()
            .host(&settings.host)
            .port(settings.port)
            .username(&settings.username)
            .password(&password)
            .database(&settings.database))
    }

    /// sqlx looks up the password file for a connection string too, but unlike libpq it does not
    /// unescape the password and falls back to `~/.pgpass` when `PGPASSFILE` has no entry.
    /// Prefer the libpq lookup when the connection string and `PGPASSWORD` have no password.
    fn connection_string_options(uri: &str) -> Result<PgConnectOptions, sqlx::Error> {
        let options = PgConnectOptions::from_str(uri)?;
        let url = url::Url::parse(uri).map_err(|err| sqlx::Error::Configuration(err.into()))?;
        let has_password = url.password().is_some()
            || url.query_pairs().any(|(key, _)| key == "password")
            || std::env::var_os("PGPASSWORD").is_some_and(|password| !password.is_empty());
        if has_password {
            return Ok(options);
        }

        let password = password_from_passfile(&PassfileTarget {
            host: options.get_host(),
            port: options.get_port(),
            // Postgres connects to the database named like the user by default.
            database: options.get_database().unwrap_or(options.get_username()),
            username: options.get_username(),
        });
        Ok(match password {
            Some(password) => options.password(&password),
            None => options,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Instant,
    };

    use pgls_configuration::{PartialConfiguration, database::PartialDatabaseConfiguration};
    use sqlx::Executor;

    #[cfg(feature = "testing")]
    use super::super::{
        CATALOG_LOADS_MAX, Clock,
        simulated::{Recording, SimulatedDatabase},
    };
    use super::super::{
        WorkspaceServer,
        acquisition::Acquisition,
        backoff::BackoffDurations,
        relation_sizes::tests::{Proxy, Slow},
        state::{Effect, Event, WorkspaceState},
    };
    use super::*;
    use crate::cancellation::with_cancellation;
    use crate::workspace::{RegisterProjectFolderParams, UpdateSettingsParams, Workspace};

    const START: Duration = Duration::ZERO;

    fn settings() -> DatabaseSettings {
        DatabaseSettings {
            enable_connection: true,
            ..DatabaseSettings::default()
        }
    }

    /// The settings of the test database `test_db`, with `query` in the connection string.
    fn test_db_settings(test_db: &PgPool, query: Option<&str>) -> DatabaseSettings {
        let mut url = url::Url::parse(&pgls_test_utils::db::database_url().unwrap()).unwrap();
        url.set_path(test_db.connect_options().get_database().unwrap());
        url.set_query(query);
        DatabaseSettings::from(PartialDatabaseConfiguration {
            connection_string: Some(url.to_string()),
            ..Default::default()
        })
    }

    /// The pools are created on the workspace's runtime, without one around them.
    #[test]
    fn same_settings_reuse_the_pools() {
        let database = Database::default();
        let first = database.pools(&settings()).unwrap().unwrap();
        drop(first.pool.close());

        let second = database.pools(&settings()).unwrap().unwrap();
        assert!(second.pool.is_closed());
        assert_eq!(database.pool_count(), 1);
    }

    #[test]
    fn changed_settings_have_their_own_pools() {
        let database = Database::default();
        let mut settings = settings();
        let first = database.pools(&settings).unwrap().unwrap();
        drop(first.pool.close());

        settings.password = Some("changed-password".to_string());
        let second = database.pools(&settings).unwrap().unwrap();
        assert!(!second.pool.is_closed());
        // Until the core drops the connection of the settings from before.
        assert_eq!(database.pool_count(), 2);
    }

    /// A database that isn't running fails the load right away, not after the connection timeout,
    /// and the error says so. `hostaddr` takes the place of the host.
    #[test]
    fn a_load_from_a_refusing_database_fails_at_once() {
        let refusing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = refusing.local_addr().unwrap().port();
        drop(refusing);
        let timeout = Duration::from_secs(60);
        let uri = format!("postgres://postgres@db.invalid:{port}/postgres?hostaddr=127.0.0.1");
        for settings in [
            DatabaseSettings {
                host: "127.0.0.1".to_string(),
                port,
                conn_timeout_secs: timeout,
                ..settings()
            },
            DatabaseSettings {
                connection_string: Some(uri),
                conn_timeout_secs: timeout,
                ..settings()
            },
        ] {
            let start = Instant::now();
            let result = WorkspaceServer::new().catalog(&settings, START);
            assert!(start.elapsed() < timeout / 2, "{:?}", start.elapsed());
            let Some(Err(WorkspaceError::DatabaseConnectionError(error))) = result else {
                panic!("{result:?}");
            };
            assert!(error.connection_failure);
            assert!(
                error
                    .message
                    .ends_with(&format!("127.0.0.1:{port} refused the connection")),
                "{error:?}"
            );
        }
    }

    /// A changed `hostaddr` leads to another server: the schema of the one from before isn't used
    /// for it, although host, port, user and database stay the same.
    #[test]
    fn a_changed_hostaddr_does_not_use_the_schema_of_the_old_server() {
        let refusing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = refusing.local_addr().unwrap().port();
        drop(refusing);
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        let configure = |hostaddr: &str| {
            let uri = format!("postgres://postgres@db.invalid:{port}/app?hostaddr={hostaddr}");
            workspace
                .update_settings(UpdateSettingsParams {
                    project_key,
                    configuration: PartialConfiguration {
                        db: Some(PartialDatabaseConfiguration {
                            connection_string: Some(uri),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    gitignore_matches: vec![],
                    vcs_base_path: None,
                    workspace_directory: None,
                    replace: true,
                })
                .unwrap();
            let settings = workspace.settings();
            settings.get_settings(project_key).unwrap().db.clone()
        };

        let old = configure("192.0.2.1");
        install_catalog(&mut workspace.state.lock(), &old);
        assert!(matches!(workspace.catalog(&old, START), Some(Ok(_))));

        let new = configure("127.0.0.1");
        let result = workspace.catalog(&new, START);
        assert!(
            matches!(
                &result,
                Some(Err(WorkspaceError::DatabaseConnectionError(error))) if error.connection_failure
            ),
            "the new server refuses connections: {result:?}"
        );
    }

    /// Makes the core load an empty catalog for the database of `settings`.
    fn install_catalog(state: &mut WorkspaceState, settings: &DatabaseSettings) {
        let key = ConnectionKey::from(settings);
        let mut effects = Vec::new();
        let connect = Event::Connect {
            key: key.clone(),
            catalog: true,
        };
        state.step(START, connect, &mut effects);
        let [Effect::LoadCatalog { load, .. }] = effects[..] else {
            panic!("{effects:?}");
        };
        let loaded = Event::CatalogLoaded {
            key,
            load,
            result: Ok(LoadedCatalog {
                snapshot: Arc::new(Snapshot::default()),
                mark: None,
            }),
        };
        state.step(START, loaded, &mut Vec::new());
    }

    /// Both pools of a dropped connection are closed, also the one for executed statements, even
    /// though a clone of them is still alive.
    #[test]
    fn dropped_connections_close_both_pools() {
        let database = Database::default();
        let used = settings();
        let unused = DatabaseSettings {
            database: "other".to_string(),
            ..settings()
        };
        let used_pools = database.pools(&used).unwrap().unwrap();
        let unused_pools = database.pools(&unused).unwrap().unwrap();

        database.drop_connection(&ConnectionKey::from(&unused));
        assert_eq!(database.pool_count(), 1);
        assert!(unused_pools.pool.is_closed());
        assert!(unused_pools.statement_pool.is_closed());
        assert!(!used_pools.pool.is_closed());
        assert!(!used_pools.statement_pool.is_closed());
    }

    /// Behind a PgBouncer with default settings, the language server's own queries run, but
    /// executed statements get no connection.
    #[pgls_test_utils::db_test]
    async fn pgbouncer_refuses_only_the_statement_pool(test_db: PgPool) {
        let options = test_db.connect_options();
        let port =
            pgls_test_utils::pgbouncer::spawn(options.get_host(), options.get_port()).unwrap();
        let database = Database::default();
        let pools = database
            .pools(&DatabaseSettings {
                host: "127.0.0.1".to_string(),
                port,
                database: options.get_database().unwrap().to_string(),
                ..settings()
            })
            .unwrap()
            .unwrap();

        pools.pool.execute("select 1").await.unwrap();
        let error = pools.statement_pool.acquire().await.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().message(),
            "unsupported startup parameter: extra_float_digits"
        );
    }

    /// A load whose queries take longer than the connection timeout succeeds, and leaves
    /// connections for what else runs meanwhile.
    #[pgls_test_utils::db_test]
    async fn a_slow_load_leaves_connections_for_other_queries(test_db: PgPool) {
        // Enough to log in on a loaded machine.
        let timeout = Duration::from_secs(2);
        let settings = DatabaseSettings {
            conn_timeout_secs: timeout,
            ..test_db_settings(&test_db, None)
        };
        let database = Database::default();
        let pool = database.pools(&settings).unwrap().unwrap().pool;

        let mut lock = test_db.begin().await.unwrap();
        // Queries of the load read it, but unlike catalogs with a syscache, logins don't.
        lock.execute("lock table pg_catalog.pg_description in access exclusive mode")
            .await
            .unwrap();
        let other_queries = async {
            while pool.size() < LOAD_CONNECTIONS_MAX {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut connections = Vec::new();
            for _ in LOAD_CONNECTIONS_MAX..POOL_CONNECTIONS_MAX {
                connections.push(pool.acquire().await.unwrap());
            }
            tokio::time::sleep(timeout + Duration::from_millis(500)).await;
            lock.commit().await.unwrap();
        };
        let (loaded, ()) = futures::future::join(Snapshot::load(&pool), other_queries).await;
        loaded.unwrap();
    }

    /// Opens `count` connections of `pool` and returns them to it.
    async fn open_idle_connections(pool: &PgPool, count: usize) {
        let mut connections = Vec::new();
        for _ in 0..count {
            connections.push(pool.acquire().await.unwrap());
        }
        for connection in &mut connections {
            connection.return_to_pool().await;
        }
        assert_eq!(pool.num_idle(), count);
    }

    /// An acquire that finds a silent idle connection opens a new one after the limit of the ping,
    /// from both pools. With a second silent connection, the next acquire waits that long as well.
    #[pgls_test_utils::db_test]
    async fn silent_idle_connections_are_replaced(test_db: PgPool) {
        let timeout = DatabaseSettings::default().conn_timeout_secs;
        let limit = idle_ping_timeout(timeout);
        let proxy = Proxy::new(&test_db, Slow::Nothing, timeout);
        let database = Database::default();
        let pools = database.pools(&proxy.settings).unwrap().unwrap();
        for (pool, silent) in [(&pools.pool, 2), (&pools.statement_pool, 1)] {
            open_idle_connections(pool, silent).await;
            proxy.silence();
            let logins = proxy.logins();
            let mut acquired = Vec::new();
            for replaced in 1..=silent {
                let start = Instant::now();
                let mut connection = pool.acquire().await.unwrap();
                let waited = start.elapsed();
                assert!(waited >= limit && waited < 2 * limit, "{waited:?}");
                connection.execute("select 1").await.unwrap();
                acquired.push(connection);
                assert_eq!(proxy.logins(), logins + replaced);
            }
        }
    }

    /// The ping leaves time for the login with a short connection timeout as well. One second for each,
    /// so that a busy machine is fast enough.
    #[pgls_test_utils::db_test]
    async fn silent_connections_are_replaced_within_a_short_timeout(test_db: PgPool) {
        let proxy = Proxy::new(&test_db, Slow::Nothing, IDLE_PING_TIMEOUT_MAX);
        let database = Database::default();
        let pools = database.pools(&proxy.settings).unwrap().unwrap();
        for pool in [&pools.pool, &pools.statement_pool] {
            open_idle_connections(pool, 1).await;
            proxy.silence();
            pool.execute("select 1").await.unwrap();
        }
        assert_eq!(proxy.logins(), 4);
    }

    #[pgls_test_utils::db_test]
    async fn healthy_idle_connections_are_reused(test_db: PgPool) {
        let timeout = DatabaseSettings::default().conn_timeout_secs;
        let proxy = Proxy::new(&test_db, Slow::Nothing, timeout);
        let database = Database::default();
        let pools = database.pools(&proxy.settings).unwrap().unwrap();
        for pool in [&pools.pool, &pools.statement_pool] {
            for _ in 0..3 {
                let mut connection = pool.acquire().await.unwrap();
                connection.execute("select 1").await.unwrap();
                connection.return_to_pool().await;
            }
        }
        assert_eq!(proxy.logins(), 2);
    }

    /// The `options` of a connection string whose connections run as `test_login`, a role of the
    /// test migrations that isn't a superuser.
    const AS_TEST_LOGIN: &str = "options=-c%20role%3Dtest_login";

    fn permission_denied(result: Option<Result<Arc<Snapshot>, WorkspaceError>>) -> bool {
        matches!(
            result,
            Some(Err(WorkspaceError::DatabaseConnectionError(error)))
                if error.message.contains("permission denied") && !error.connection_failure
        )
    }

    /// A catalog query that fails on a working connection, here because the role may not read
    /// `pg_proc`, isn't run again on every request, but only once its backoff ends.
    #[pgls_test_utils::db_test]
    async fn failing_catalog_queries_are_backed_off(test_db: PgPool) {
        // The revoke only affects the test's own database.
        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let settings = test_db_settings(&test_db, Some(AS_TEST_LOGIN));
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&settings);
        assert!(permission_denied(workspace.catalog(&settings, START)));

        // The next requests until the backoff ends get the same error without querying the
        // database again. The backoff starts when the queries returned, after the start.
        test_db
            .execute("grant select on pg_catalog.pg_proc to public")
            .await
            .unwrap();
        let backoff = BackoffDurations::default().initial;
        assert!(permission_denied(workspace.catalog(&settings, START)));
        assert!(permission_denied(
            workspace.catalog(&settings, backoff - Duration::from_millis(1))
        ));

        let retry_at = workspace.now() + backoff;
        assert!(matches!(
            workspace.catalog(&settings, retry_at),
            Some(Ok(_))
        ));
    }

    /// A catalog that failed to load is loaded again right away with other settings for the same
    /// database and user, e.g. without a startup `role` that may not read `pg_proc`.
    #[pgls_test_utils::db_test]
    async fn failing_catalog_queries_are_loaded_again_with_other_settings(test_db: PgPool) {
        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let restricted = test_db_settings(&test_db, Some(AS_TEST_LOGIN));
        let workspace = WorkspaceServer::new();
        assert!(permission_denied(workspace.catalog(&restricted, START)));

        let unrestricted = test_db_settings(&test_db, None);
        assert!(matches!(
            workspace.catalog(&unrestricted, START),
            Some(Ok(_))
        ));
    }

    /// A database that never answers, like one that hangs, and the settings to connect to it
    /// with a connection timeout of `timeout`.
    fn hanging_database(timeout: Duration) -> (std::net::TcpListener, DatabaseSettings) {
        let hanging = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        hanging.set_nonblocking(true).unwrap();
        let settings = DatabaseSettings {
            host: "127.0.0.1".to_string(),
            port: hanging.local_addr().unwrap().port(),
            database: "slow".to_string(),
            conn_timeout_secs: timeout,
            ..settings()
        };
        (hanging, settings)
    }

    /// Waits until a load connected to `hanging`, so that it's waiting for the database. The
    /// connection stays open while the returned stream lives.
    fn wait_for_a_connection(
        hanging: &std::net::TcpListener,
        timeout: Duration,
    ) -> std::net::TcpStream {
        let start = Instant::now();
        loop {
            match hanging.accept() {
                Ok((connection, _)) => return connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(start.elapsed() < timeout, "the slow load didn't connect");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
    }

    /// While the catalog of a database that doesn't answer loads, the catalogs of the other
    /// databases are still served.
    #[test]
    fn a_slow_database_does_not_block_the_others() {
        let timeout = Duration::from_secs(3);
        let (hanging, slow) = hanging_database(timeout);
        let cached = DatabaseSettings {
            database: "cached".to_string(),
            ..settings()
        };
        let workspace = WorkspaceServer::new();
        {
            let mut state = workspace.state.lock();
            state.use_database(&slow);
            state.use_database(&cached);
            install_catalog(&mut state, &cached);
        }

        std::thread::scope(|scope| {
            let slow_load = scope.spawn(|| workspace.catalog(&slow, START));
            let _connection = wait_for_a_connection(&hanging, timeout);

            let start = Instant::now();
            assert!(matches!(workspace.catalog(&cached, START), Some(Ok(_))));
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "the cached catalog waited for the slow database: {:?}",
                start.elapsed()
            );
            assert!(!slow_load.is_finished());

            assert!(matches!(slow_load.join().unwrap(), Some(Err(_))));
        });
    }

    /// A request that needs a catalog while another request loads it waits for that load rather
    /// than starting its own. Here the load fails to connect, so the waiting request sees the
    /// backoff and skips the database, where a load of its own would have waited for the
    /// connection timeout again.
    #[test]
    fn requests_wait_for_the_catalog_that_another_request_loads() {
        let timeout = Duration::from_secs(3);
        let (hanging, slow) = hanging_database(timeout);
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&slow);

        std::thread::scope(|scope| {
            let loading = scope.spawn(|| workspace.catalog(&slow, START));
            let _connection = wait_for_a_connection(&hanging, timeout);
            let waiting = scope.spawn(|| workspace.catalog(&slow, START));
            assert!(!loading.is_finished());

            assert!(matches!(
                loading.join().unwrap(),
                Some(Err(WorkspaceError::DatabaseConnectionError(error))) if error.connection_failure
            ));
            assert!(waiting.join().unwrap().is_none());
        });
    }

    /// A cancelled request stops waiting for the load of another one, which goes on.
    #[test]
    fn a_cancelled_request_does_not_wait_for_the_load_of_another() {
        let timeout = Duration::from_secs(3);
        let (hanging, slow) = hanging_database(timeout);
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&slow);
        let cancelled = Arc::new(AtomicBool::new(false));

        std::thread::scope(|scope| {
            let loading = scope.spawn(|| workspace.catalog(&slow, START));
            let _connection = wait_for_a_connection(&hanging, timeout);
            let waiting = scope.spawn(|| {
                with_cancellation(Arc::clone(&cancelled), || {
                    workspace.acquire_catalog(&slow, START)
                })
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!waiting.is_finished());

            cancelled.store(true, Ordering::Relaxed);
            assert!(matches!(waiting.join().unwrap(), Acquisition::Loading));
            assert!(!loading.is_finished());
            assert!(matches!(loading.join().unwrap(), Some(Err(_))));
        });
    }

    /// A workspace whose database has a table `t<n>` more after each of the first `changes` loads
    /// started, which the workspace learns of before the load returns. With the number of loads.
    #[cfg(feature = "testing")]
    async fn changed_during_loads(
        test_db: &PgPool,
        changes: usize,
    ) -> (Arc<WorkspaceServer>, Arc<AtomicUsize>, DatabaseSettings) {
        let schemas: Vec<String> = (1..=changes)
            .map(|table| format!("create table t{table} ()"))
            .collect();
        let schemas: Vec<Vec<&str>> = std::iter::once(Vec::new())
            .chain(schemas.iter().map(|schema| vec![schema.as_str()]))
            .collect();
        let schemas: Vec<&[&str]> = schemas.iter().map(Vec::as_slice).collect();
        let recording = Recording::record(test_db, &schemas, Vec::new()).await;
        let database = Arc::new(SimulatedDatabase::new(
            Arc::new(recording),
            BackoffDurations::default(),
            Clock::default(),
        ));
        let workspace = Arc::new(WorkspaceServer::simulated(Arc::clone(&database)));
        let settings = settings();
        workspace.state.lock().use_database(&settings);

        let loads = Arc::new(AtomicUsize::new(0));
        let (hooked, hooked_loads) = (Arc::downgrade(&workspace), Arc::clone(&loads));
        let (simulated, name) = (Arc::downgrade(&database), settings.database.clone());
        let key = ConnectionKey::from(&settings);
        database.set_hook(move |_| {
            let load = hooked_loads.fetch_add(1, Ordering::Relaxed) + 1;
            if load <= changes {
                simulated.upgrade().unwrap().set_schema(&name, load);
                let workspace = hooked.upgrade().unwrap();
                let event = Event::SchemaMayHaveChanged { key: key.clone() };
                workspace.step(&mut workspace.state.lock(), START, event);
            }
        });
        (workspace, loads, settings)
    }

    /// The request that loads the catalog doesn't answer from the schema before a change, e.g. by a
    /// statement that was executed meanwhile: it loads the catalog again.
    #[cfg(feature = "testing")]
    #[pgls_test_utils::db_test]
    async fn a_load_overtaken_by_a_schema_change_is_repeated(test_db: PgPool) {
        let (workspace, loads, settings) = changed_during_loads(&test_db, 1).await;
        let catalog = workspace.catalog(&settings, START).unwrap().unwrap();
        assert!(catalog.tables.iter().any(|table| table.name == "t1"));
        assert_eq!(loads.load(Ordering::Relaxed), 2);
    }

    /// A schema that changes during every load doesn't keep a request forever.
    #[cfg(feature = "testing")]
    #[pgls_test_utils::db_test]
    async fn a_schema_that_keeps_changing_is_given_up(test_db: PgPool) {
        let (workspace, loads, settings) = changed_during_loads(&test_db, CATALOG_LOADS_MAX).await;
        let acquired = workspace.acquire_catalog(&settings, START);
        assert!(matches!(acquired, Acquisition::Loading), "{acquired:?}");
        assert_eq!(loads.load(Ordering::Relaxed), CATALOG_LOADS_MAX);
        // The next request loads it.
        assert!(matches!(workspace.catalog(&settings, START), Some(Ok(_))));
    }

    /// Copies `from` to `to` on a thread until `from` is closed, without the chunks for whose
    /// length `arrives` returns false: the connection then stays open, but silent.
    fn forward(
        mut from: std::net::TcpStream,
        mut to: std::net::TcpStream,
        arrives: impl Fn(usize) -> bool + Send + 'static,
    ) {
        std::thread::spawn(move || {
            let mut buffer = [0; 8 * 1024];
            while let Ok(read @ 1..) = from.read(&mut buffer) {
                if arrives(read) && to.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(std::net::Shutdown::Both);
        });
    }

    /// The settings of `test_db` through a relay on this machine. `answers` decides for each
    /// chunk of an answer whether it arrives, from the number of the connection and the bytes of
    /// the chunk.
    fn relayed_settings(
        test_db: &PgPool,
        answers: impl Fn(usize, usize) -> bool + Send + Sync + 'static,
    ) -> DatabaseSettings {
        let mut settings = test_db_settings(test_db, None);
        let mut url = url::Url::parse(settings.connection_string.as_ref().unwrap()).unwrap();
        let server = (
            url.host_str().unwrap().to_string(),
            url.port().unwrap_or(5432),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(listener.local_addr().unwrap().port()))
            .unwrap();
        settings.connection_string = Some(url.to_string());

        let answers = Arc::new(answers);
        std::thread::spawn(move || {
            for (number, client) in listener.incoming().map_while(Result::ok).enumerate() {
                let Ok(server) = std::net::TcpStream::connect(&server) else {
                    return;
                };
                let answers = answers.clone();
                forward(
                    client.try_clone().unwrap(),
                    server.try_clone().unwrap(),
                    |_| true,
                );
                forward(server, client, move |read| answers(number, read));
            }
        });
        settings
    }

    /// The connections go silent in the middle of a load, as when a VPN drops, while the database
    /// accepts new ones. The load fails like a refused connection rather than never, and the next
    /// one opens new connections rather than using those that are dead.
    #[pgls_test_utils::db_test]
    async fn a_load_from_a_silent_database_fails_and_the_next_one_reconnects(test_db: PgPool) {
        const SILENT_AFTER_BYTES: usize = 200 * 1024;
        // The bytes answered, and the connections opened until they went silent.
        let answered = AtomicUsize::new(0);
        let opened = Arc::new(AtomicUsize::new(0));
        let silent = Arc::new(AtomicUsize::new(0));
        let (seen, muted) = (opened.clone(), silent.clone());
        let settings = relayed_settings(&test_db, move |number, read| {
            seen.fetch_max(number + 1, Ordering::SeqCst);
            if answered.fetch_add(read, Ordering::SeqCst) < SILENT_AFTER_BYTES {
                muted.store(seen.load(Ordering::SeqCst), Ordering::SeqCst);
            }
            number >= muted.load(Ordering::SeqCst)
                || answered.load(Ordering::SeqCst) < SILENT_AFTER_BYTES
        });

        let database = Database::default();
        let pools = database.pools(&settings).unwrap().unwrap();
        let loaded =
            database.load_catalog_unless_silent(&settings, &pools, false, Duration::from_secs(2));
        let Err(WorkspaceError::DatabaseConnectionError(error)) = loaded else {
            panic!("{loaded:?}");
        };
        assert!(error.connection_failure);
        assert!(
            error.message.ends_with("the database sent nothing for 2s"),
            "{error:?}"
        );
        assert!(pools.pool.is_closed());
        assert_eq!(database.pool_count(), 0);

        let before = opened.load(Ordering::SeqCst);
        let pools = database.pools(&settings).unwrap().unwrap();
        let snapshot = database
            .load_catalog(&settings, &pools, false)
            .unwrap()
            .snapshot;
        assert!(!snapshot.types.is_empty());
        assert!(opened.load(Ordering::SeqCst) > before);
    }

    /// A load on a slow link takes longer than the database may be silent, and isn't given up.
    #[pgls_test_utils::db_test]
    async fn a_slow_load_is_not_given_up(test_db: PgPool) {
        let silence_max = Duration::from_secs(3);
        // The link is shared by the connections.
        let link = std::sync::Mutex::new(());
        let settings = relayed_settings(&test_db, move |_, _| {
            let _link = link.lock();
            std::thread::sleep(Duration::from_millis(30));
            true
        });
        let database = Database::default();
        let pools = database.pools(&settings).unwrap().unwrap();
        let start = Instant::now();
        let loaded = database.load_catalog_unless_silent(&settings, &pools, false, silence_max);
        assert!(loaded.is_ok(), "{loaded:?}");
        assert!(start.elapsed() > silence_max, "{:?}", start.elapsed());
        assert!(!pools.pool.is_closed());
    }
}
