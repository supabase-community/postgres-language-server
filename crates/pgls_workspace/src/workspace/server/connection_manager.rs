use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::str::FromStr;
use std::time::Duration;

use parking_lot::RwLock;
use pgls_catalog::Snapshot;
use sqlx::{PgPool, Postgres, pool::PoolOptions, postgres::PgConnectOptions};

use crate::{
    WorkspaceError,
    diagnostics::DatabaseConnectionError,
    settings::{DEFAULT_DATABASE_PASSWORD, DatabaseSettings},
};

use super::backoff::{Backoff, BackoffDurations};
use super::connection_key::ConnectionKey;
use super::last_used::LastUsed;
use super::pgpass::{PassfileTarget, password_from_passfile};

/// How long a pool, and each of its connections, may stay unused before it is closed. An open
/// connection holds a backend process on the server, and a project that isn't edited for a while
/// shouldn't keep one. Reconnecting takes a few milliseconds on the next use.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How often [`ConnectionManager::get_pools`] looks for idle pools at most.
const IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Fingerprints the connection parameters that [`ConnectionKey`] does not cover, so that a change
/// to one of them invalidates the cached pool instead of being silently ignored. Hashing keeps the
/// credentials out of the cache entries, and therefore out of anything that prints them.
fn settings_fingerprint(settings: &DatabaseSettings) -> u64 {
    let mut hasher = DefaultHasher::new();
    settings.connection_string.hash(&mut hasher);
    settings.password.hash(&mut hasher);
    settings.conn_timeout_secs.hash(&mut hasher);
    hasher.finish()
}

/// The configured password, else the one from the password file, else the default.
fn password(settings: &DatabaseSettings) -> String {
    settings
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
        .unwrap_or_else(|| DEFAULT_DATABASE_PASSWORD.to_string())
}

/// sqlx looks up the password file for a connection string too, but unlike libpq it does not
/// unescape the password and falls back to `~/.pgpass` when `PGPASSFILE` has no entry. Prefer
/// the libpq lookup when the connection string and `PGPASSWORD` have no password.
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

/// Cached connection pool with last access time
struct CachedPool {
    pools: DatabasePools,
    settings_fingerprint: u64,
    last_used: LastUsed,
}

struct CachedFailure {
    error: DatabaseConnectionError,
    message: String,
    settings_fingerprint: u64,
    backoff: Backoff,
}

pub(super) struct ConnectionManager {
    pools: RwLock<HashMap<ConnectionKey, CachedPool>>,
    failures: RwLock<HashMap<ConnectionKey, CachedFailure>>,
    /// When the pools were last checked for idle ones. The workspace starts at zero, so the
    /// first sweep is one interval after it.
    last_idle_sweep: LastUsed,
    /// How long a connection that failed isn't retried.
    backoff: BackoffDurations,
}

impl ConnectionManager {
    pub(crate) fn new(backoff: BackoffDurations) -> Self {
        Self {
            pools: RwLock::new(HashMap::new()),
            failures: RwLock::new(HashMap::new()),
            last_idle_sweep: LastUsed::default(),
            backoff,
        }
    }

    /// Closes and drops the pools and drops the failures of the connections for which `is_used`
    /// is false, e.g. because no configuration points at them any more. That includes the pool
    /// for executed statements.
    pub(crate) fn retain(&self, is_used: impl Fn(&ConnectionKey) -> bool) {
        self.pools.write().retain(|key, cached| {
            let used = is_used(key);
            if !used {
                cached.pools.close();
                tracing::debug!(
                    "Closing the pool of {}:{}/{}, which no configuration uses",
                    key.host,
                    key.port,
                    key.database
                );
            }
            used
        });
        self.failures.write().retain(|key, _| is_used(key));
    }

    /// The number of cached pools.
    #[cfg(test)]
    pub(crate) fn pool_count(&self) -> usize {
        self.pools.read().len()
    }

    /// The cached pools of every database.
    #[cfg(test)]
    pub(crate) fn cached_pools(&self) -> Vec<DatabasePools> {
        self.pools
            .read()
            .values()
            .map(|cached| cached.pools.clone())
            .collect()
    }

    /// Closes the pools that weren't used for [`POOL_IDLE_TIMEOUT`] at `now`, looking at most
    /// once per [`IDLE_SWEEP_INTERVAL`].
    fn close_idle_pools(&self, now: Duration) {
        if self.last_idle_sweep.idle_for(now) < IDLE_SWEEP_INTERVAL {
            return;
        }
        self.last_idle_sweep.touch(now);
        let has_idle = self
            .pools
            .read()
            .values()
            .any(|pool| pool.last_used.idle_for(now) > POOL_IDLE_TIMEOUT);
        if !has_idle {
            return;
        }
        self.pools.write().retain(|key, pool| {
            let idle_for = pool.last_used.idle_for(now);
            let idle = idle_for > POOL_IDLE_TIMEOUT;
            if idle {
                pool.pools.close();
                tracing::debug!(
                    "Closing the pool of {}:{}/{}, unused for {idle_for:?}",
                    key.host,
                    key.port,
                    key.database
                );
            }
            !idle
        });
    }

    #[cfg(test)]
    pub(crate) fn get_pool(&self, settings: &DatabaseSettings, now: Duration) -> Option<PgPool> {
        self.get_pools(settings, now).map(|pools| pools.pool)
    }

    /// Get the connection pools for the given database settings, used at `now`.
    /// If pools already exist for these settings, they will be returned.
    /// If not, new pools will be created if connections are enabled.
    /// Will also clean up idle connections that haven't been accessed for a while.
    pub(crate) fn get_pools(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
    ) -> Option<DatabasePools> {
        let key = ConnectionKey::from(settings);

        if !settings.enable_connection {
            tracing::info!("Database connection disabled.");
            return None;
        }

        if self.failure_in_backoff(settings, now).is_some() {
            return None;
        }
        let settings_fingerprint = settings_fingerprint(settings);

        self.close_idle_pools(now);
        {
            if let Some(cached_pool) = self.pools.read().get(&key)
                && cached_pool.settings_fingerprint == settings_fingerprint
            {
                cached_pool.last_used.touch(now);
                return Some(cached_pool.pools.clone());
            }
        }

        let mut pools = self.pools.write();

        // Drop a pool created with stale connection parameters.
        if pools
            .get(&key)
            .is_some_and(|pool| pool.settings_fingerprint != settings_fingerprint)
        {
            pools.remove(&key);
        }

        // Double-check after acquiring write lock
        if let Some(cached_pool) = pools.get(&key) {
            cached_pool.last_used.touch(now);
            return Some(cached_pool.pools.clone());
        }

        // Create a new pool
        let config = if let Some(uri) = settings.connection_string.as_ref() {
            match connection_string_options(uri) {
                Ok(options) => options,
                Err(err) => {
                    tracing::error!("Failed to parse database connection URI: {err}");
                    return None;
                }
            }
        } else {
            PgConnectOptions::new_without_pgpass()
                .host(&settings.host)
                .port(settings.port)
                .username(&settings.username)
                .password(&password(settings))
                .database(&settings.database)
        };

        let timeout = settings.conn_timeout_secs;

        let pool_options = || {
            PoolOptions::<Postgres>::new()
                .acquire_timeout(timeout)
                .acquire_slow_threshold(Duration::from_secs(2))
                .idle_timeout(POOL_IDLE_TIMEOUT)
        };
        let database_pools = DatabasePools {
            // The acquire timeout also bounds the wait for a free connection, so the snapshot load
            // gets a connection for each of its queries.
            pool: pool_options()
                .max_connections(Snapshot::QUERIES)
                .connect_lazy_with(config.clone()),
            // Without cached prepared statements, `discard all` can reset the whole session after
            // a statement.
            statement_pool: pool_options().connect_lazy_with(config.statement_cache_capacity(0)),
        };

        let cached_pool = CachedPool {
            pools: database_pools.clone(),
            settings_fingerprint,
            last_used: LastUsed::at(now),
        };

        pools.insert(key, cached_pool);

        Some(database_pools)
    }

    /// Records the result of an operation on the database of `settings` that returned at `now`:
    /// a connection failure holds back the next connection attempt, a success ends that.
    pub(crate) fn record_result<T>(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
        result: &Result<T, WorkspaceError>,
    ) {
        let key = ConnectionKey::from(settings);
        match result {
            Ok(_) => self.clear_failure(&key),
            Err(err @ WorkspaceError::DatabaseConnectionError(error))
                if error.connection_failure =>
            {
                self.record_failure(
                    &key,
                    settings_fingerprint(settings),
                    error,
                    &err.to_string(),
                    now,
                );
            }
            // A query that fails, e.g. on a division by zero, says nothing about the connection.
            Err(_) => {}
        }
    }

    fn record_failure(
        &self,
        key: &ConnectionKey,
        settings_fingerprint: u64,
        error: &DatabaseConnectionError,
        message: &str,
        now: Duration,
    ) {
        let mut failures = self.failures.write();
        let backoff = Backoff::after_failure(
            failures.get(key).map(|failure| &failure.backoff),
            self.backoff,
            now,
        );
        let delay = backoff.delay();

        let was_cached = failures.contains_key(key);
        failures.insert(
            key.clone(),
            CachedFailure {
                error: error.clone(),
                message: message.to_string(),
                settings_fingerprint,
                backoff,
            },
        );

        if was_cached {
            tracing::debug!(
                "Database connection failed again. Retrying after {delay:?}: {message}"
            );
        } else {
            tracing::warn!(
                "Database connection failed. Skipping database-backed features for {delay:?}: {message}"
            );
        }
    }

    /// The failure that holds back the next connection attempt to the database of `settings` at
    /// `now`, if any.
    pub(crate) fn failure_in_backoff(
        &self,
        settings: &DatabaseSettings,
        now: Duration,
    ) -> Option<DatabaseConnectionError> {
        let key = ConnectionKey::from(settings);
        let mut failures = self.failures.write();
        if failures
            .get(&key)
            .is_some_and(|failure| failure.settings_fingerprint != settings_fingerprint(settings))
        {
            failures.remove(&key);
            return None;
        }
        let failure = failures.get(&key)?;

        if failure.backoff.is_active(now) {
            tracing::debug!(
                "Skipping database connection retry during backoff until {:?} after the start: {}",
                failure.backoff.next_retry_at(),
                failure.message
            );
            return Some(failure.error.clone());
        }

        None
    }

    fn clear_failure(&self, key: &ConnectionKey) {
        self.failures.write().remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> DatabaseSettings {
        DatabaseSettings {
            enable_connection: true,
            ..DatabaseSettings::default()
        }
    }

    const START: Duration = Duration::ZERO;

    #[tokio::test]
    async fn same_settings_reuse_cached_pool() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let settings = settings();
        let first = manager.get_pool(&settings, START).unwrap();

        first.close().await;
        let second = manager.get_pool(&settings, START).unwrap();

        assert!(second.is_closed());
        assert_eq!(manager.pools.read().len(), 1);
    }

    #[tokio::test]
    async fn password_change_replaces_cached_pool_with_new_settings() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let mut settings = settings();
        let first_fingerprint = settings_fingerprint(&settings);
        let first = manager.get_pool(&settings, START).unwrap();
        first.close().await;

        settings.password = Some("changed-password".to_string());
        let changed_fingerprint = settings_fingerprint(&settings);
        let pool = manager.get_pool(&settings, START).unwrap();

        assert!(!pool.is_closed());
        let pools = manager.pools.read();
        let cached = pools.get(&ConnectionKey::from(&settings)).unwrap();
        assert_ne!(first_fingerprint, changed_fingerprint);
        assert_eq!(cached.settings_fingerprint, changed_fingerprint);
        assert_eq!(
            cached.pools.pool.connect_options().get_host(),
            pool.connect_options().get_host()
        );
        assert_eq!(pools.len(), 1);
    }

    #[test]
    fn password_change_clears_failure_backoff() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let mut settings = settings();
        let key = ConnectionKey::from(&settings);
        let old_fingerprint = settings_fingerprint(&settings);
        manager.failures.write().insert(
            key.clone(),
            CachedFailure {
                error: authentication_failed(),
                message: "authentication failed".to_string(),
                settings_fingerprint: old_fingerprint,
                backoff: Backoff::after_failure(None, manager.backoff, START),
            },
        );

        settings.password = Some("corrected-password".to_string());
        assert!(manager.failure_in_backoff(&settings, START).is_none());
        assert!(!manager.failures.read().contains_key(&key));
        assert!(manager.get_pool(&settings, START).is_some());
    }

    #[tokio::test]
    async fn unused_connections_are_dropped() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let used = settings();
        let unused = DatabaseSettings {
            database: "other".to_string(),
            ..settings()
        };
        manager.get_pool(&used, START).unwrap();
        let unused_pools = manager.get_pools(&unused, START).unwrap();
        manager.record_failure(
            &ConnectionKey::from(&unused),
            settings_fingerprint(&unused),
            &authentication_failed(),
            "authentication failed",
            START,
        );

        let used_key = ConnectionKey::from(&used);
        manager.retain(|key| key == &used_key);

        let pools = manager.pools.read();
        assert_eq!(pools.keys().collect::<Vec<_>>(), [&used_key]);
        assert!(manager.failures.read().is_empty());
        // Both pools of the database are closed, also the one for executed statements, even
        // though a clone of them is still alive.
        assert!(unused_pools.pool.is_closed());
        assert!(unused_pools.statement_pool.is_closed());
        let used_pools = &pools[&used_key].pools;
        assert!(!used_pools.pool.is_closed());
        assert!(!used_pools.statement_pool.is_closed());
    }

    /// A pool is closed once it is unused for longer than [`POOL_IDLE_TIMEOUT`], by the first
    /// use of any pool at least [`IDLE_SWEEP_INTERVAL`] after the last sweep.
    #[tokio::test]
    async fn idle_pools_are_closed() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let idle = DatabaseSettings {
            database: "idle".to_string(),
            ..settings()
        };
        let busy = settings();
        let is_cached = |settings: &DatabaseSettings| {
            manager
                .pools
                .read()
                .contains_key(&ConnectionKey::from(settings))
        };
        let idle_pools = manager.get_pools(&idle, START).unwrap();
        manager.get_pool(&busy, START).unwrap();

        // The first sweep is an interval after the start; `idle` is used too recently.
        manager
            .get_pool(&busy, START + IDLE_SWEEP_INTERVAL)
            .unwrap();
        // At the timeout, `idle` isn't idle yet.
        let last_sweep = START + POOL_IDLE_TIMEOUT;
        manager.get_pool(&busy, last_sweep).unwrap();
        assert!(is_cached(&idle));

        // Once it is idle, it stays until the next sweep is due.
        manager
            .get_pool(
                &busy,
                last_sweep + IDLE_SWEEP_INTERVAL - Duration::from_millis(1),
            )
            .unwrap();
        assert!(is_cached(&idle));
        assert!(!idle_pools.pool.is_closed());

        manager
            .get_pool(&busy, last_sweep + IDLE_SWEEP_INTERVAL)
            .unwrap();
        assert!(!is_cached(&idle));
        assert!(is_cached(&busy));
        assert!(idle_pools.pool.is_closed());
        assert!(idle_pools.statement_pool.is_closed());
    }

    /// The queries of a snapshot load that take longer than the connection timeout don't wait
    /// for each other's connections until they time out.
    #[pgls_test_utils::db_test]
    async fn snapshot_queries_do_not_wait_for_a_connection(test_db: PgPool) {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let pool = manager
            .get_pool(
                &DatabaseSettings {
                    database: test_db
                        .connect_options()
                        .get_database()
                        .unwrap()
                        .to_string(),
                    conn_timeout_secs: Duration::from_secs(1),
                    ..settings()
                },
                START,
            )
            .unwrap();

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

    fn authentication_failed() -> DatabaseConnectionError {
        DatabaseConnectionError {
            message: "password authentication failed".to_string(),
            code: Some("28P01".to_string()),
            connection_failure: true,
        }
    }

    /// A connection that failed isn't used until its backoff, from when it failed, ends; each
    /// failure in a row doubles it. A success ends it.
    #[test]
    fn failed_connections_are_backed_off_from_the_failure() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let settings = settings();
        let failure = Err::<(), _>(WorkspaceError::DatabaseConnectionError(
            authentication_failed(),
        ));
        let in_backoff = |now| {
            let failure = manager.failure_in_backoff(&settings, now);
            assert_eq!(
                failure.is_some(),
                manager.get_pools(&settings, now).is_none()
            );
            failure.is_some_and(|error| error.message == "password authentication failed")
        };

        let failed_at = Duration::from_secs(10);
        manager.record_result(&settings, failed_at, &failure);
        assert!(in_backoff(failed_at));
        assert!(in_backoff(failed_at + Duration::from_millis(4999)));
        assert!(!in_backoff(failed_at + Duration::from_secs(5)));

        let failed_again_at = failed_at + Duration::from_secs(5);
        manager.record_result(&settings, failed_again_at, &failure);
        assert!(in_backoff(failed_again_at + Duration::from_millis(9999)));
        assert!(!in_backoff(failed_again_at + Duration::from_secs(10)));

        manager.record_result(&settings, failed_again_at, &failure);
        manager.record_result(&settings, failed_again_at, &Ok(()));
        assert!(!in_backoff(failed_again_at));
    }

    #[test]
    fn only_connection_failures_start_the_backoff() {
        let manager = ConnectionManager::new(BackoffDurations::default());
        let settings = settings();

        manager.record_result(
            &settings,
            START,
            &Err::<(), _>(WorkspaceError::from(sqlx::Error::ColumnNotFound(
                "id".to_string(),
            ))),
        );
        assert!(manager.get_pools(&settings, START).is_some());

        manager.record_result(
            &settings,
            START,
            &Err::<(), _>(WorkspaceError::from(sqlx::Error::PoolTimedOut)),
        );
        assert!(manager.get_pools(&settings, START).is_none());
    }
}
