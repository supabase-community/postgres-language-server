use std::collections::HashMap;
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use pgls_catalog::{CatalogComparison, CatalogMark, LOAD_CONNECTIONS_MAX, Snapshot};
use sqlx::{Connection, PgPool, Postgres, pool::PoolOptions, postgres::PgConnectOptions};

use crate::{
    WorkspaceError,
    settings::{DEFAULT_DATABASE_PASSWORD, DatabaseSettings},
};

use super::catalogs::{CatalogChange, LoadedCatalog, POOL_IDLE_TIMEOUT};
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

/// The longest look whether the schema changed, once it has a connection. It takes tens of
/// milliseconds with thousands of tables; one that takes this long waits for a lock on a catalog or
/// for a silent connection, and holds one of the few connections of the pool.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest load after the schema changed elsewhere. Far more than a large schema takes over a
/// slow link. No request waits for it, but while it runs, nothing looks for the next change.
const RELOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Compares the schema with `mark` on a connection of `pool`, which closes if that takes longer than
/// [`CHECK_TIMEOUT`]. Returns how long it took once it had the connection.
async fn compare_schema(
    pool: &PgPool,
    mark: &CatalogMark,
) -> Result<(CatalogComparison, Duration), sqlx::Error> {
    let mut connection = pool.acquire().await?;
    let started = Instant::now();
    match tokio::time::timeout(CHECK_TIMEOUT, mark.compare(&mut connection)).await {
        Ok(compared) => {
            let compared = compared?;
            let took = started.elapsed();
            // Before the load after it, not with the task that dropping it starts: with a role that
            // may only open this connection, the load would try to open others until its timeout.
            let _ = tokio::time::timeout(CHECK_TIMEOUT, connection.return_to_pool()).await;
            Ok((compared, took))
        }
        Err(_) => {
            // Closes the socket at once: returning the connection waits for the database.
            drop(connection.detach());
            Err(sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))
        }
    }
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

    /// The number of the last catalog that was loaded, see [`Snapshot::revision`].
    revisions: AtomicU64,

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
            address: DatabaseAddress::new(&options, Self::hostaddr(settings)),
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
        pools.insert(
            key,
            CachedPools {
                pools: created.clone(),
                fingerprint,
            },
        );
        Ok(Some(created))
    }

    /// Loads the catalog of the database of `pools` on the runtime.
    pub(super) fn load_catalog(
        &self,
        pools: &DatabasePools,
    ) -> Result<LoadedCatalog, WorkspaceError> {
        let DatabasePools { pool, address, .. } = pools.clone();
        self.runtime
            .run(async move {
                address
                    .unless_refused(Snapshot::load_with_mark(&pool))
                    .await
            })
            .and_then(|loaded| loaded.map_err(WorkspaceError::from))
            .map(|(catalog, mark)| self.loaded_catalog(catalog, mark))
    }

    fn loaded_catalog(&self, mut catalog: Snapshot, mark: Option<CatalogMark>) -> LoadedCatalog {
        catalog.revision = self.revisions.fetch_add(1, Ordering::Relaxed) + 1;
        LoadedCatalog {
            catalog: Arc::new(catalog),
            mark,
        }
    }

    /// Looks whether the schema of the database of `pools` changed since `loaded`, and loads it
    /// again if so, on the runtime. Every failure is logged only: what was loaded stays in use.
    ///
    /// Cost: a round trip on a connection of the pool. If something was committed since the last
    /// look, a second one with the fingerprint of the catalogs, see [`CatalogMark`]. A load if
    /// that differs. Returns how long the look took, without the login, or the load if there was one.
    pub(super) fn check_catalog(
        &self,
        pools: &DatabasePools,
        loaded: &Snapshot,
        mark: &CatalogMark,
    ) -> (CatalogChange, Duration) {
        let DatabasePools { pool, address, .. } = pools.clone();
        let mark = mark.clone();
        let checked = self.runtime.run(async move {
            let (compared, took) = address.unless_refused(compare_schema(&pool, &mark)).await?;
            let mark = match compared {
                CatalogComparison::Same(mark) => return Ok((mark, None, took)),
                CatalogComparison::Changed(mark) => mark,
            };
            let started = Instant::now();
            let load = address.unless_refused(Snapshot::load_since(&pool, mark));
            // Dropping the load closes its connections.
            let (catalog, mark) = tokio::time::timeout(RELOAD_TIMEOUT, load)
                .await
                .map_err(|_| sqlx::Error::Io(std::io::ErrorKind::TimedOut.into()))??;
            Ok::<_, sqlx::Error>((mark, Some(catalog), started.elapsed()))
        });
        let failed = |error: &dyn std::fmt::Display| {
            tracing::debug!("Couldn't look whether the schema changed: {error}");
            (CatalogChange::Unknown, Duration::ZERO)
        };
        match checked {
            Ok(Ok((mark, None, took))) => (CatalogChange::None(mark), took),
            Ok(Ok((mark, Some(catalog), took))) => {
                let change = if catalog.has_same_schema(loaded) {
                    CatalogChange::SameSchema(mark)
                } else {
                    CatalogChange::Reloaded(self.loaded_catalog(catalog, Some(mark)))
                };
                (change, took)
            }
            Ok(Err(error)) => failed(&error),
            Err(error) => failed(&error),
        }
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

    /// The IP address that sqlx connects to instead of the host: `hostaddr` of the connection
    /// string, or else `PGHOSTADDR`.
    fn hostaddr(settings: &DatabaseSettings) -> Option<IpAddr> {
        let url = settings
            .connection_string
            .as_ref()
            .and_then(|uri| url::Url::parse(uri).ok());
        let parameter = url.and_then(|url| {
            url.query_pairs()
                .filter(|(key, _)| key == "hostaddr")
                .last()
                .map(|(_, value)| value.into_owned())
        });
        parameter
            .or_else(|| std::env::var("PGHOSTADDR").ok())
            .and_then(|hostaddr| hostaddr.parse().ok())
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
        relation_sizes::tests::{Proxy, Slow},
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

    /// A role that may only open one connection: the load after a schema change gets the one of the
    /// look, instead of trying to open others until its timeout.
    #[pgls_test_utils::db_test]
    async fn one_connection_is_enough_to_notice_a_change(test_db: PgPool) {
        let role = format!("{}_one", test_db.connect_options().get_database().unwrap());
        let run = async |sql: String| {
            test_db.execute(sqlx::AssertSqlSafe(sql)).await.unwrap();
        };
        run(format!("drop role if exists \"{role}\"")).await;
        run(format!(
            "create role \"{role}\" login password 'one' connection limit 1"
        ))
        .await;
        let mut url = url::Url::parse(
            test_db_settings(&test_db, None)
                .connection_string
                .as_deref()
                .unwrap(),
        )
        .unwrap();
        url.set_username(&role).unwrap();
        url.set_password(Some("one")).unwrap();
        let settings = DatabaseSettings::from(PartialDatabaseConfiguration {
            connection_string: Some(url.to_string()),
            ..Default::default()
        });

        let look = tokio::task::spawn_blocking(move || {
            let database = Database::default();
            let pools = database.pools(&settings).unwrap().unwrap();
            let loaded = database.load_catalog(&pools).unwrap();
            (database, pools, loaded)
        });
        let (database, pools, loaded) = look.await.unwrap();
        run("create table public.migrated (id int)".to_string()).await;
        let change = tokio::task::spawn_blocking(move || {
            let mark = loaded.mark.unwrap();
            let (change, _) = database.check_catalog(&pools, &loaded.catalog, &mark);
            pools.close();
            change
        });
        let change = change.await.unwrap();
        assert!(matches!(change, CatalogChange::Reloaded(_)), "{change:?}");

        // Until the server noticed that the connection is closed.
        for _ in 0..100 {
            let drop = format!("drop role if exists \"{role}\"");
            if test_db.execute(sqlx::AssertSqlSafe(drop)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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
        assert_eq!(
            ConnectionKey::from(&restricted),
            ConnectionKey::from(&unrestricted)
        );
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

    /// A request that doesn't wait gets no catalog while there is none, also from a database that
    /// never answers, and starts no load. Once a load failed, it gets the failure, also after the
    /// backoff ended: only the next load decides whether the database is back.
    #[test]
    fn a_request_does_not_wait_for_the_catalog() {
        let timeout = Duration::from_secs(1);
        let (hanging, settings) = hanging_database(timeout);
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&settings);
        let ask =
            |now| crate::catalog_wait::without_waiting(|| workspace.try_catalog(&settings, now));
        let is_loading = |result| {
            matches!(
                result,
                Some(Err(WorkspaceError::DatabaseConnectionError(error))) if error.is_loading()
            )
        };
        assert!(is_loading(ask(START)));
        assert!(hanging.accept().is_err(), "it connected");

        std::thread::scope(|scope| {
            let loading = scope.spawn(|| workspace.catalog(&settings, START));
            let _connection = wait_for_a_connection(&hanging, timeout);
            assert!(is_loading(ask(START)));
            assert!(matches!(loading.join().unwrap(), Some(Err(_))));
        });
        let after_the_backoff = workspace.now() + BackoffDurations::default().max;
        for now in [START, after_the_backoff] {
            assert!(matches!(
                ask(now),
                Some(Err(WorkspaceError::DatabaseConnectionError(error))) if error.connection_failure
            ));
        }
        // A request that a user waits for tries again after the backoff, but not during it.
        let start = Instant::now();
        let failed = crate::catalog_wait::unless_outdated(|| {
            workspace.try_catalog(&settings, workspace.now())
        });
        assert!(matches!(
            failed,
            Some(Err(WorkspaceError::DatabaseConnectionError(error))) if error.connection_failure
        ));
        assert!(start.elapsed() < timeout / 2, "it waited");
        // Other settings may connect.
        let corrected = DatabaseSettings {
            password: Some("corrected".to_string()),
            ..settings.clone()
        };
        let result = crate::catalog_wait::without_waiting(|| {
            workspace.try_catalog(&corrected, after_the_backoff)
        });
        assert!(is_loading(result));
    }

    /// A cancelled request stops waiting for the catalog that another one loads, so it gives its
    /// thread back long before the load ends.
    #[test]
    fn a_cancelled_request_does_not_wait_for_the_catalog() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let timeout = Duration::from_secs(5);
        let (hanging, settings) = hanging_database(timeout);
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&settings);
        std::thread::scope(|scope| {
            let loading = scope.spawn(|| workspace.catalog(&settings, START));
            let _connection = wait_for_a_connection(&hanging, timeout);
            let cancelled = Arc::new(AtomicBool::new(false));
            let waiting = scope.spawn({
                let cancelled = Arc::clone(&cancelled);
                || {
                    crate::cancellation::with_cancellation(cancelled, || {
                        workspace.catalog(&settings, START)
                    })
                }
            });
            std::thread::sleep(Duration::from_millis(300));
            assert!(!waiting.is_finished(), "it didn't wait");
            cancelled.store(true, Ordering::Relaxed);
            assert!(matches!(waiting.join().unwrap(), Some(Err(_))));
            assert!(!loading.is_finished(), "it waited for the load");
        });
    }

    /// After a schema change, a request that doesn't wait still waits for the new catalog for a
    /// moment, and then takes the one from before it and says so. It waits once for each change, not
    /// once for each request, and not at all at the first load.
    #[pgls_test_utils::db_test]
    async fn a_request_waits_a_moment_for_a_changed_schema(test_db: PgPool) {
        use super::super::RELOAD_WAIT_MAX;
        use crate::catalog_wait::without_waiting;
        use sqlx::Executor;

        let settings = test_db_settings(&test_db, None);
        let workspace = WorkspaceServer::new();
        workspace.state.lock().use_database(&settings);
        let ask = || {
            let start = Instant::now();
            let answer = without_waiting(|| workspace.try_catalog(&settings, workspace.now()));
            (answer.unwrap().ok(), start.elapsed())
        };
        let change = || {
            let key = ConnectionKey::from(&settings);
            let event = super::super::state::Event::SchemaMayHaveChanged { key };
            workspace.step(&mut workspace.state.lock(), workspace.now(), event);
        };
        let (none, waited) = ask();
        assert!(none.is_none() && waited < RELOAD_WAIT_MAX, "{waited:?}");
        workspace.catalog(&settings, START).unwrap().unwrap();

        // The new catalog arrives in time, unless the machine is so busy that the load takes longer.
        test_db
            .execute("create table added (id int)")
            .await
            .unwrap();
        let arrives = || {
            change();
            let (answer, _) = std::thread::scope(|scope| {
                let asked = scope.spawn(ask);
                let loaded = workspace.catalog(&settings, workspace.now());
                loaded.unwrap().unwrap();
                asked.join().unwrap()
            });
            answer.is_some_and(|catalog| catalog.tables.iter().any(|table| table.name == "added"))
        };
        assert!((0..10).any(|_| arrives()), "no request got the new catalog");

        // Nobody loads it.
        change();
        let (none, waited) = ask();
        assert!(
            none.is_none() && waited >= RELOAD_WAIT_MAX / 2,
            "{waited:?}"
        );
        let (none, waited) = ask();
        assert!(none.is_none() && waited < RELOAD_WAIT_MAX / 2, "{waited:?}");
    }

    /// An analysis that started without the catalog starts again when it arrives, so a large file
    /// isn't analysed to its end twice.
    #[pgls_test_utils::db_test]
    async fn an_analysis_starts_again_when_the_catalog_arrives(test_db: PgPool) {
        use crate::Workspace;
        use crate::workspace::{OpenFileParams, PullFileDiagnosticsParams};
        use std::sync::atomic::{AtomicBool, Ordering};

        let settings = test_db_settings(&test_db, None);
        let workspace = WorkspaceServer::new();
        let project_key = workspace.state.lock().use_database(&settings);
        let path = pgls_fs::PgLSPath::new("test.sql");
        workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "select unknown_column from pg_class;\n".repeat(200),
                version: 1,
            })
            .unwrap();
        // The first check for a reason to stop, before any statement, waits for the catalog. The
        // scope of the thread covers the analysis alone.
        let loaded = AtomicBool::new(false);
        let should_stop = || {
            if !loaded.swap(true, Ordering::SeqCst) {
                std::thread::scope(|scope| {
                    let load = scope.spawn(|| workspace.catalog(&settings, START));
                    assert!(matches!(load.join().unwrap(), Some(Ok(_))));
                });
            }
            false
        };
        let snapshot = workspace.snapshot(project_key, &path);
        let path_settings = snapshot.settings_for(project_key, path.as_path()).unwrap();
        let doc = snapshot.document(None).unwrap();
        let request = super::super::analysis::AnalysisRequest::all(&[], &[], &should_stop, START);
        let analysis = crate::catalog_wait::without_waiting(|| {
            workspace.analyse_document(project_key, &path_settings, &path, doc, &request)
        })
        .unwrap();
        assert!(loaded.load(Ordering::SeqCst));
        assert!(!analysis.is_provisional() && analysis.with_database());

        // The caller sees the same through the workspace.
        let pulled = crate::catalog_wait::without_waiting(|| {
            workspace.pull_file_diagnostics(PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: pgls_analyse::RuleCategories::all(),
                max_diagnostics: 1_000,
                only: vec![],
                skip: vec![],
            })
        })
        .unwrap();
        assert!(!pulled.provisional && !pulled.without_database);
        assert_eq!(pulled.diagnostics.len(), 200);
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
                result: Ok(Arc::new(Snapshot::default()).into()),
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
