use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pgls_catalog::Snapshot;
use sqlx::{PgPool, Postgres, pool::PoolOptions, postgres::PgConnectOptions};

use crate::{
    WorkspaceError,
    settings::{DEFAULT_DATABASE_PASSWORD, DatabaseSettings},
};

use super::catalogs::POOL_IDLE_TIMEOUT;
use super::connection_key::ConnectionKey;
use super::pgpass::{PassfileTarget, password_from_passfile};
use super::runtime::WorkspaceRuntime;

/// How many connections of the language server's own pool stay open after a catalog load, which
/// opens [`Snapshot::QUERIES`] of them. Small databases allow 15 to 25 connections in total, so
/// the others would lock out a second editor until [`POOL_IDLE_TIMEOUT`]. One stays because a
/// hover's size lookup on a remote database has no time to connect first.
const CONNECTIONS_AFTER_LOAD_MAX: usize = 1;

/// How often the release after a load looks for connections that came back to the pool. sqlx pings
/// a connection before it returns it, so most come back a round trip after the load.
const RELEASE_INTERVAL: Duration = Duration::from_millis(100);

/// How long the release after a load waits for connections to come back. Those of a failed load
/// come back when their cancelled queries end, and those on a dead network may never do. What
/// comes back later closes after [`POOL_IDLE_TIMEOUT`].
const RELEASE_WAIT_MAX: Duration = Duration::from_secs(60);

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
    /// How many catalog loads run on `pool`.
    loads: Arc<AtomicUsize>,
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

    /// Closes the idle connections of `pool` after a catalog load until
    /// [`CONNECTIONS_AFTER_LOAD_MAX`] are left. If another load is running, it needs them, and
    /// releases them when it ends.
    ///
    /// A connection is taken out of the pool before it's closed, so no query can be using it or
    /// get it.
    async fn release_connections(self) {
        let pool = &self.pool;
        let start = Instant::now();
        while pool.size() as usize > CONNECTIONS_AFTER_LOAD_MAX && !pool.is_closed() {
            while self.loads.load(Ordering::SeqCst) == 0
                && pool.num_idle() > CONNECTIONS_AFTER_LOAD_MAX
                && let Some(mut connection) = pool.try_acquire()
            {
                // A query may have taken the others since the check: then this one goes back.
                if pool.num_idle() >= CONNECTIONS_AFTER_LOAD_MAX {
                    // Closes it in a task of its own, for at most 5 seconds.
                    connection.close_on_drop();
                }
            }
            if self.loads.load(Ordering::SeqCst) > 0 {
                return;
            }
            if start.elapsed() >= RELEASE_WAIT_MAX {
                tracing::debug!(
                    "{} connections are still open {RELEASE_WAIT_MAX:?} after a catalog load",
                    pool.size()
                );
                return;
            }
            tokio::time::sleep(RELEASE_INTERVAL).await;
        }
    }
}

/// The pools of a connection, with the fingerprint of the settings they were created with.
struct CachedPools {
    pools: DatabasePools,
    fingerprint: u64,
}

/// The part of the shell that talks to the databases: the connection pools, the runtime that
/// the queries run on, and the credentials. It decides nothing: the core says which connections
/// a request may use and when their pools are dropped (see [`super::state::Effect`]), and this
/// does it.
#[derive(Default)]
pub(super) struct Database {
    pools: RwLock<HashMap<ConnectionKey, CachedPools>>,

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
        let fingerprint = ConnectionKey::fingerprint(settings);
        if let Some(cached) = self.pools.read().get(&key)
            && cached.fingerprint == fingerprint
        {
            return Ok(Some(cached.pools.clone()));
        }

        let options = match Self::connect_options(settings) {
            Ok(options) => options,
            Err(err) => {
                tracing::error!("Failed to parse database connection URI: {err}");
                return Ok(None);
            }
        };

        let mut pools = self.pools.write();
        // Another request may have created them meanwhile. Pools with stale connection
        // parameters are replaced.
        if let Some(cached) = pools.get(&key)
            && cached.fingerprint == fingerprint
        {
            return Ok(Some(cached.pools.clone()));
        }

        let timeout = settings.conn_timeout_secs;
        let pool_options = || {
            PoolOptions::<Postgres>::new()
                .acquire_timeout(timeout)
                .acquire_slow_threshold(Duration::from_secs(2))
                .idle_timeout(POOL_IDLE_TIMEOUT)
        };
        let _runtime = self.runtime.enter()?;
        let created = DatabasePools {
            // The acquire timeout also bounds the wait for a free connection, so the snapshot load
            // gets a connection for each of its queries.
            pool: pool_options()
                .max_connections(Snapshot::QUERIES)
                .connect_lazy_with(options.clone()),
            // Without cached prepared statements, `discard all` can reset the whole session after
            // a statement.
            statement_pool: pool_options().connect_lazy_with(options.statement_cache_capacity(0)),
            loads: Arc::default(),
        };
        pools.insert(
            key,
            CachedPools {
                pools: created.clone(),
                fingerprint,
            },
        );
        Ok(Some(created))
    }

    /// Loads the catalog of the database of `pools` on the runtime. The connections it opened are
    /// released in the background, whether it succeeds or not.
    pub(super) fn load_catalog(&self, pools: &DatabasePools) -> Result<Snapshot, WorkspaceError> {
        let pools = pools.clone();
        self.runtime
            .run(async move {
                pools.loads.fetch_add(1, Ordering::SeqCst);
                let loaded = Snapshot::load(&pools.pool).await;
                pools.loads.fetch_sub(1, Ordering::SeqCst);
                tokio::spawn(pools.release_connections());
                loaded
            })
            .and_then(|loaded| loaded.map_err(WorkspaceError::from))
    }

    /// Closes and drops the pools of the connection of `key`, including the one for executed
    /// statements. Closing doesn't wait for anything.
    pub(super) fn drop_connection(&self, key: &ConnectionKey) {
        if let Some(cached) = self.pools.write().remove(key) {
            cached.pools.close();
            tracing::debug!(
                "Closed the pools of {}:{}/{}",
                key.host,
                key.port,
                key.database
            );
        }
    }

    /// The number of connections with pools.
    #[cfg(test)]
    pub(crate) fn pool_count(&self) -> usize {
        self.pools.read().len()
    }

    /// The pools of every database.
    #[cfg(test)]
    pub(crate) fn cached_pools(&self) -> Vec<DatabasePools> {
        self.pools
            .read()
            .values()
            .map(|cached| cached.pools.clone())
            .collect()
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
    use pgls_configuration::database::PartialDatabaseConfiguration;
    use sqlx::Executor;

    use super::super::{
        WorkspaceServer,
        backoff::BackoffDurations,
        state::{Effect, Event},
    };
    use super::*;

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
    fn changed_settings_replace_the_pools() {
        let database = Database::default();
        let mut settings = settings();
        let first = database.pools(&settings).unwrap().unwrap();
        drop(first.pool.close());

        settings.password = Some("changed-password".to_string());
        let second = database.pools(&settings).unwrap().unwrap();
        assert!(!second.pool.is_closed());
        assert_eq!(database.pool_count(), 1);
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

    /// The queries of a snapshot load that take longer than the connection timeout don't wait
    /// for each other's connections until they time out.
    #[pgls_test_utils::db_test]
    async fn snapshot_queries_do_not_wait_for_a_connection(test_db: PgPool) {
        let database = Database::default();
        let pool = database
            .pools(&DatabaseSettings {
                database: test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
                conn_timeout_secs: Duration::from_secs(1),
                ..settings()
            })
            .unwrap()
            .unwrap()
            .pool;

        // Open the connections one after the other first. The test runs on a single thread, where
        // the client's side of the password exchange of 14 connects at once can take longer than
        // the timeout on a loaded machine, though each connect alone takes a fraction of it.
        let mut connections = Vec::new();
        for _ in 0..Snapshot::QUERIES {
            connections.push(pool.acquire().await.unwrap());
        }
        drop(connections);

        futures::future::try_join_all(
            (0..Snapshot::QUERIES).map(|_| sqlx::query("select pg_sleep(1.5)").execute(&pool)),
        )
        .await
        .unwrap();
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
        assert_eq!(
            ConnectionKey::from(&restricted),
            ConnectionKey::from(&unrestricted)
        );
        assert!(matches!(
            workspace.catalog(&unrestricted, START),
            Some(Ok(_))
        ));
    }

    /// The backends of the connections with `application_name`, once at most one is left.
    async fn backends_after_release(test_db: &PgPool, application_name: &str) -> Vec<i32> {
        let start = Instant::now();
        loop {
            let backends: Vec<i32> =
                sqlx::query_scalar("select pid from pg_stat_activity where application_name = $1")
                    .bind(application_name)
                    .fetch_all(test_db)
                    .await
                    .unwrap();
            if backends.len() <= CONNECTIONS_AFTER_LOAD_MAX {
                return backends;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{} connections are still open",
                backends.len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A load leaves one connection open, and the next query runs on it.
    #[pgls_test_utils::db_test]
    async fn a_load_keeps_one_connection(test_db: PgPool) {
        let name = format!("keeps_one_{}", std::process::id());
        let settings = test_db_settings(&test_db, Some(&format!("application_name={name}")));
        let database = Database::default();
        let pools = database.pools(&settings).unwrap().unwrap();
        database.load_catalog(&pools).unwrap();

        let kept = backends_after_release(&test_db, &name).await;
        assert_eq!(kept.len(), 1);
        let used: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&pools.pool)
            .await
            .unwrap();
        assert_eq!(kept, [used]);
        assert_eq!(pools.pool.size(), 1);
    }

    #[pgls_test_utils::db_test]
    async fn a_failed_load_releases_its_connections(test_db: PgPool) {
        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let name = format!("failed_load_{}", std::process::id());
        let query = format!("{AS_TEST_LOGIN}&application_name={name}");
        let database = Database::default();
        let pools = database
            .pools(&test_db_settings(&test_db, Some(&query)))
            .unwrap()
            .unwrap();
        // With all connections open, the failure can't come before most of them are.
        let mut connections = Vec::new();
        for _ in 0..Snapshot::QUERIES {
            connections.push(pools.pool.acquire().await.unwrap());
        }
        drop(connections);

        assert!(database.load_catalog(&pools).is_err());
        backends_after_release(&test_db, &name).await;
        assert!(pools.pool.size() <= 1);
    }

    /// The release after the first of two loads doesn't take the connections of the other.
    #[pgls_test_utils::db_test]
    async fn two_loads_at_once_succeed_and_release_their_connections(test_db: PgPool) {
        let name = format!("two_loads_{}", std::process::id());
        let settings = DatabaseSettings {
            conn_timeout_secs: Duration::from_secs(60),
            ..test_db_settings(&test_db, Some(&format!("application_name={name}")))
        };
        let database = Database::default();
        let pools = database.pools(&settings).unwrap().unwrap();
        std::thread::scope(|scope| {
            let loads = [(); 2].map(|()| scope.spawn(|| database.load_catalog(&pools)));
            for load in loads {
                load.join().unwrap().unwrap();
            }
        });

        assert_eq!(backends_after_release(&test_db, &name).await.len(), 1);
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
            let key = ConnectionKey::from(&cached);
            let mut effects = Vec::new();
            let connect = Event::Connect {
                key: key.clone(),
                fingerprint: ConnectionKey::fingerprint(&cached),
                catalog: true,
            };
            state.step(START, connect, &mut effects);
            let [Effect::LoadCatalog { load, .. }] = effects[..] else {
                panic!("{effects:?}");
            };
            let loaded = Event::CatalogLoaded {
                key,
                load,
                result: Ok(Arc::new(Snapshot::default())),
            };
            state.step(START, loaded, &mut Vec::new());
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
}
