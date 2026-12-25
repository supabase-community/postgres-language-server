use std::collections::HashMap;
use std::str::FromStr;
#[cfg(feature = "testing")]
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use pgls_catalog::Snapshot;
use sqlx::{
    ConnectOptions, Connection, PgPool, Postgres, pool::PoolOptions, postgres::PgConnectOptions,
};

use crate::{
    WorkspaceError,
    settings::{DEFAULT_DATABASE_PASSWORD, DatabaseSettings},
};

use super::catalogs::POOL_IDLE_TIMEOUT;
use super::connection_key::ConnectionKey;
use super::pgpass::{PassfileTarget, password_from_passfile};
use super::runtime::WorkspaceRuntime;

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

    /// Whether a catalog load first makes one connection attempt, see [`Self::connect_once`].
    pub(super) fail_fast: bool,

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
    pub(super) fn load_catalog(&self, pools: &DatabasePools) -> Result<Snapshot, WorkspaceError> {
        let pool = pools.pool.clone();
        let fail_fast = self.fail_fast;
        self.runtime
            .run(async move {
                if fail_fast {
                    Self::connect_once(&pool).await?;
                }
                Snapshot::load(&pool).await
            })
            .and_then(|loaded| loaded.map_err(WorkspaceError::from))
    }

    /// Connects to the database of `pool` once, outside of the pool, and returns why that failed.
    ///
    /// The pool retries a connection that is refused, or that the server turns away because it
    /// is starting or full, until its acquire timeout, on every connection of a load. The
    /// requests of the editor wait for that, and the workspace's backoff only starts after it.
    ///
    /// Every load does this, also with connections in the pool: they are dead if the database
    /// stopped since the last load, and the pool then retries to replace them. It costs a login,
    /// about seven round trips, before the load.
    async fn connect_once(pool: &PgPool) -> Result<(), sqlx::Error> {
        // The configured connection timeout. A host that doesn't answer fails here, so that the
        // load doesn't wait for a timeout of its own.
        let timeout = pool.options().get_acquire_timeout();
        let connection = tokio::time::timeout(timeout, pool.connect_options().connect())
            .await
            .map_err(|_elapsed| sqlx::Error::PoolTimedOut)??;
        // The load doesn't wait for the goodbye.
        tokio::spawn(connection.close());
        Ok(())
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
    use std::{
        io::{Read, Write},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Instant,
    };

    use pgls_configuration::{PartialConfiguration, database::PartialDatabaseConfiguration};
    use sqlx::Executor;

    use super::super::{
        WorkspaceServer,
        backoff::BackoffDurations,
        state::{Effect, Event},
    };
    use super::*;
    use crate::{
        features::diagnostics::CheckDatabaseConnectionParams,
        workspace::{self, RegisterProjectFolderParams, UpdateSettingsParams, Workspace},
    };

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

    /// Settings for `port` with a connection timeout of `timeout`, without TLS.
    fn local_settings(port: u16, timeout: Duration) -> DatabaseSettings {
        DatabaseSettings::from(PartialDatabaseConfiguration {
            connection_string: Some(format!(
                "postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable"
            )),
            conn_timeout_secs: Some(u16::try_from(timeout.as_secs()).unwrap()),
            ..Default::default()
        })
    }

    /// A server that turns every connection away with the SQLSTATE `code`, and the number of
    /// connections it got.
    fn turning_away(code: &'static str) -> (u16, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                counter.fetch_add(1, Ordering::SeqCst);
                // The startup message arrives in one piece.
                let _ = connection.read(&mut [0; 1024]);
                let fields = format!("SFATAL\0VFATAL\0C{code}\0Mturned away\0\0");
                let length = u32::try_from(fields.len() + 4).unwrap();
                let mut message = vec![b'E'];
                message.extend(length.to_be_bytes());
                message.extend(fields.as_bytes());
                let _ = connection.write_all(&message);
            }
        });
        (port, connections)
    }

    fn connection_failed(result: Result<Snapshot, WorkspaceError>) -> bool {
        matches!(
            result,
            Err(WorkspaceError::DatabaseConnectionError(error)) if error.connection_failure
        )
    }

    fn failing_fast() -> Database {
        Database {
            fail_fast: true,
            ..Database::default()
        }
    }

    /// Far longer than a refused connection takes, also on a loaded machine.
    const LONG_TIMEOUT: Duration = Duration::from_secs(60);

    #[test]
    fn a_refused_connection_fails_a_load_at_once() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let database = failing_fast();
        let pools = database
            .pools(&local_settings(port, LONG_TIMEOUT))
            .unwrap()
            .unwrap();
        let start = Instant::now();
        assert!(connection_failed(database.load_catalog(&pools)));
        assert!(start.elapsed() < LONG_TIMEOUT / 2);
    }

    /// A server that is starting (57P03) or full (53300) gets one connection per load, where the
    /// pool would retry until its timeout.
    #[test]
    fn a_load_connects_once_to_a_server_that_turns_it_away() {
        for code in ["57P03", "53300"] {
            let (port, connections) = turning_away(code);
            let database = failing_fast();
            let pools = database
                .pools(&local_settings(port, LONG_TIMEOUT))
                .unwrap()
                .unwrap();
            for loads in 1..=2 {
                assert!(connection_failed(database.load_catalog(&pools)));
                assert_eq!(connections.load(Ordering::SeqCst), loads, "{code}");
            }
        }
    }

    /// The connections that the pool kept from a load are dead once the database stopped. The
    /// next load doesn't retry to replace them.
    #[pgls_test_utils::db_test]
    async fn a_load_fails_at_once_after_the_database_stopped(test_db: PgPool) {
        let options = test_db.connect_options();
        let target = (options.get_host().to_string(), options.get_port());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        // The load blocks the thread of the test, so the proxy runs on a runtime of its own.
        let proxy = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .build()
            .unwrap();
        proxy.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            while let Ok((mut client, _)) = listener.accept().await {
                let target = target.clone();
                tokio::spawn(async move {
                    let mut server = tokio::net::TcpStream::connect(target).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                });
            }
        });

        let mut settings = test_db_settings(&test_db, None);
        let mut url = url::Url::parse(settings.connection_string.as_ref().unwrap()).unwrap();
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(port)).unwrap();
        settings.connection_string = Some(url.to_string());
        settings.conn_timeout_secs = LONG_TIMEOUT;
        let database = failing_fast();
        let pools = database.pools(&settings).unwrap().unwrap();
        database.load_catalog(&pools).unwrap();
        assert!(pools.pool.size() > 0);

        // Closes the listener and every connection.
        proxy.shutdown_background();
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        assert!(connection_failed(database.load_catalog(&pools)));
        assert!(start.elapsed() < LONG_TIMEOUT / 2);
    }

    /// A host that never answers costs the connection timeout once: the load doesn't wait for it
    /// again after the first attempt.
    #[test]
    fn a_host_that_never_answers_costs_one_timeout() {
        let timeout = Duration::from_secs(3);
        let (hanging, _) = hanging_database(timeout);
        let port = hanging.local_addr().unwrap().port();
        let database = failing_fast();
        let pools = database
            .pools(&local_settings(port, timeout))
            .unwrap()
            .unwrap();
        let start = Instant::now();
        assert!(connection_failed(database.load_catalog(&pools)));
        let elapsed = start.elapsed();
        assert!(elapsed >= timeout && elapsed < 2 * timeout, "{elapsed:?}");

        // The listener's backlog has the one connection of the load.
        assert!(hanging.accept().is_ok());
        assert!(hanging.accept().is_err());
    }

    /// Only the language server's workspace gives up after one attempt. The CLI's waits for a
    /// database that is starting.
    #[test]
    fn only_the_language_server_fails_fast() {
        let connections_of = |workspace: &dyn Workspace| {
            let (port, connections) = turning_away("57P03");
            let project_key = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .unwrap();
            workspace
                .update_settings(UpdateSettingsParams {
                    project_key,
                    configuration: PartialConfiguration {
                        db: Some(PartialDatabaseConfiguration {
                            connection_string: local_settings(port, LONG_TIMEOUT).connection_string,
                            conn_timeout_secs: Some(1),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    gitignore_matches: vec![],
                    vcs_base_path: None,
                    workspace_directory: None,
                    replace: false,
                })
                .unwrap();
            let checked = workspace
                .check_database_connection(CheckDatabaseConnectionParams {
                    project_key,
                    path: None,
                })
                .unwrap();
            assert_eq!(checked.errors.len(), 1, "{checked:?}");
            connections.load(Ordering::SeqCst)
        };
        assert_eq!(connections_of(workspace::server_sync().as_ref()), 1);
        let queries = usize::try_from(Snapshot::QUERIES).unwrap();
        assert!(connections_of(workspace::server().as_ref()) > queries);
    }
}
