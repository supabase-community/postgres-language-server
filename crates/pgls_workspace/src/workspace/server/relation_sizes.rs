//! The sizes of tables and schemas that hover shows, looked up one object at a time when hover
//! shows it, see [`pgls_hover::RelationSizes`]. The snapshot doesn't have them: computing
//! `pg_total_relation_size` for every relation made it several times slower to load.

use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pgls_catalog::{Schema, Table};
use rustc_hash::{FxHashMap, FxHashSet};
use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, PgPool, Postgres};
use tokio::time::timeout_at;

use super::WorkspaceServer;
use super::connection_key::ConnectionKey;
use super::refusal::DatabaseAddress;
use crate::WorkspaceError;
use crate::diagnostics::is_connection_failure;
use crate::settings::DatabaseSettings;

/// How long a hover waits for a lookup, with the wait for a connection of the pool, once per
/// object and [`RELATION_SIZE_TTL`]. The size of a table is a few `stat` calls; the size of a
/// schema one per relation, at most [`pgls_catalog::sizes::SCHEMA_SIZE_RELATIONS_MAX`], about
/// 0.3 s. On a distant database the round trips take longer: three on an open connection, and
/// those of the login before them. The lookup then goes on without the hover, and a later hover
/// shows what it found.
const RELATION_SIZE_WAIT_MAX: Duration = Duration::from_millis(500);

/// The most lookups that run at a time for one database. Each holds a connection of the pool, of
/// the [`super::database::POOL_CONNECTIONS_MAX`] that a load of the schema and the cancels of
/// statements need too. Two, so that one slow lookup doesn't hold back the next hover. A hover
/// beyond them shows no size.
const RELATION_SIZE_LOOKUPS_MAX: usize = 2;

/// How long a size, or that there is none, is reused. Sizes change all the time; hover shows them
/// as an estimate.
const RELATION_SIZE_TTL: Duration = Duration::from_secs(60);

/// The most sizes that the cache keeps, of all connections. Beyond that the oldest is dropped.
const RELATION_SIZES_MAX: usize = 1024;

/// Which object a size is of: a table or a schema by its oid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Of {
    Table(i64),
    Schema(i64),
}

#[derive(Clone, Debug)]
enum Size {
    Bytes(i64),
    Pretty(String),
}

/// The sizes looked up recently and the lookups that run. The lookups share it, but not the
/// workspace, so that dropping the workspace drops its runtime and with it the lookups.
#[derive(Default)]
pub(super) struct RelationSizeCache {
    shared: Arc<Mutex<Sizes>>,
}

#[derive(Default)]
struct Sizes {
    /// By connection and object, with when they were looked up. That a lookup failed or found no
    /// such object is kept too, so that hovering the object again doesn't wait again. At most
    /// [`RELATION_SIZES_MAX`].
    sizes: FxHashMap<SizeKey, LookedUp>,
    /// The lookups that run, at most [`RELATION_SIZE_LOOKUPS_MAX`] for each connection.
    running: FxHashSet<SizeKey>,
    /// The last connection failure of a lookup, by connection, until a hover steps it. One for
    /// each database that failed in the last [`RELATION_SIZE_TTL`].
    failures: FxHashMap<ConnectionKey, Failure>,
}

/// The connection and the object of a size.
type SizeKey = (ConnectionKey, Of);

/// When a size was looked up, and what the lookup found.
type LookedUp = (Duration, Option<Size>);

/// A connection failure of a lookup with the settings of `fingerprint`, at `at`.
struct Failure {
    fingerprint: u64,
    at: Duration,
    error: sqlx::Error,
}

impl RelationSizeCache {
    /// The size of `of` looked up less than [`RELATION_SIZE_TTL`] before `now`. `None` if there
    /// is none, `Some(None)` if the lookup found none.
    fn get(&self, key: &SizeKey, now: Duration) -> Option<Option<Size>> {
        let shared = self.shared.lock();
        let (at, size) = shared.sizes.get(key)?;
        (now.saturating_sub(*at) < RELATION_SIZE_TTL).then(|| size.clone())
    }

    /// Registers the lookup of `key` for a hover that came in at `now`, unless it runs already or
    /// [`RELATION_SIZE_LOOKUPS_MAX`] others of the connection do. The receiver disconnects when
    /// the lookup ends. O(running lookups), two for each database.
    fn start(
        &self,
        key: &SizeKey,
        fingerprint: u64,
        now: Duration,
    ) -> Option<(Lookup, mpsc::Receiver<()>)> {
        let mut shared = self.shared.lock();
        if shared.running.contains(key) {
            return None;
        }
        let running = shared.running.iter().filter(|(of, _)| *of == key.0).count();
        if running >= RELATION_SIZE_LOOKUPS_MAX {
            tracing::debug!(
                "Not looking up the size of {:?}: {RELATION_SIZE_LOOKUPS_MAX} lookups run already",
                key.1
            );
            return None;
        }
        shared.running.insert(key.clone());
        let (ended, wait) = mpsc::channel();
        let lookup = Lookup {
            shared: Arc::clone(&self.shared),
            key: key.clone(),
            fingerprint,
            now,
            started: Instant::now(),
            _ended: ended,
        };
        Some((lookup, wait))
    }

    /// Takes the connection failure that a lookup on the connection of `key` left.
    fn take_failure(&self, key: &ConnectionKey) -> Option<Failure> {
        self.shared.lock().failures.remove(key)
    }

    /// Drops the connection failures that no hover stepped yet, so that they don't hold back the
    /// retry that the user asked for.
    pub(super) fn forget_failures(&self) {
        self.shared.lock().failures.clear();
    }
}

impl Sizes {
    /// Keeps `size`, looked up at `now`, after dropping the expired sizes and, at
    /// [`RELATION_SIZES_MAX`], the oldest. O(sizes) when full.
    fn insert(&mut self, key: SizeKey, now: Duration, size: Option<Size>) {
        let sizes = &mut self.sizes;
        if sizes.len() >= RELATION_SIZES_MAX && !sizes.contains_key(&key) {
            sizes.retain(|_, (at, _)| now.saturating_sub(*at) < RELATION_SIZE_TTL);
            if sizes.len() >= RELATION_SIZES_MAX {
                tracing::debug!("keeping at most {RELATION_SIZES_MAX} relation sizes");
                let oldest = sizes
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    sizes.remove(&oldest);
                }
            }
        }
        sizes.insert(key, (now, size));
    }
}

/// A lookup that runs. Dropping it, also when its task is dropped or panics, ends it: another
/// one may start, and then the hover that waits for it goes on.
struct Lookup {
    shared: Arc<Mutex<Sizes>>,
    key: SizeKey,
    fingerprint: u64,
    /// When the hover came in, in the time of the workspace, and on the clock.
    now: Duration,
    started: Instant,
    /// Nothing is sent: that it's dropped, after [`Lookup::drop`] ran, wakes the hover.
    _ended: mpsc::Sender<()>,
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.shared.lock().running.remove(&self.key);
    }
}

impl Lookup {
    /// Ends the lookup, and keeps what it found.
    fn found(self, size: Option<Size>) {
        let mut shared = self.shared.lock();
        shared.insert(self.key.clone(), self.now, size);
    }

    /// Ends the lookup, and leaves its connection failure to the next hover, see
    /// [`DatabaseSizes::record_failure`]. No size is kept: it is looked up again once the
    /// database is back.
    fn failed(self, error: sqlx::Error) {
        // The workspace closed the pool, e.g. because no settings use it any more. That says
        // nothing about the database.
        if matches!(error, sqlx::Error::PoolClosed) {
            return;
        }
        let at = self.now.saturating_add(self.started.elapsed());
        let mut shared = self.shared.lock();
        shared
            .failures
            .retain(|_, failure| at.saturating_sub(failure.at) < RELATION_SIZE_TTL);
        let failure = Failure {
            fingerprint: self.fingerprint,
            at,
            error,
        };
        shared.failures.insert(self.key.0.clone(), failure);
    }

    /// Looks up the size of `object` over a connection of `pool`, in at most `limit`, the
    /// connection timeout: the login, the query and returning the connection.
    ///
    /// Owns the pool, so a pool that was dropped or replaced meanwhile lives at most that long.
    ///
    /// Cost: a login unless the pool has an idle connection, the query, and the connection that
    /// [`DatabaseAddress::unless_refused`] opens.
    async fn run(self, pool: PgPool, address: DatabaseAddress, object: Object, limit: Duration) {
        let deadline = tokio::time::Instant::now() + limit;
        let of = self.key.1;
        // Outlives the query, to decide what happens to the connection after it.
        let mut acquired: Option<PoolConnection<Postgres>> = None;
        let query = async { object.size(acquired.insert(pool.acquire().await?)).await };
        let looked_up = timeout_at(deadline, address.unless_refused(query)).await;

        let reusable = match looked_up {
            Ok(Ok(size)) => {
                self.found(size);
                true
            }
            Ok(Err(error)) if is_connection_failure(&error) => {
                tracing::debug!("Failed to look up the size of {of:?}: {error}");
                self.failed(error);
                false
            }
            Ok(Err(error)) => {
                tracing::debug!("Failed to look up the size of {of:?}: {error}");
                self.found(None);
                true
            }
            Err(_elapsed) => {
                tracing::debug!("Looking up the size of {of:?} took longer than {limit:?}");
                if acquired.is_some() {
                    self.found(None);
                } else {
                    self.failed(sqlx::Error::PoolTimedOut);
                }
                false
            }
        };
        let Some(mut conn) = acquired else {
            return;
        };
        if reusable {
            // What dropping the connection would spawn, but bounded: it waits for a round trip.
            // At the deadline, dropping it closes the connection.
            if timeout_at(deadline, conn.return_to_pool()).await.is_err() {
                tracing::debug!("Closed a connection that took too long to return to the pool");
            }
        } else {
            // Closes the socket at once. Returning the connection, or closing it with a message,
            // would wait for a database that may not answer.
            drop(conn.detach());
        }
    }
}

/// The object whose size a lookup queries.
enum Object {
    Table(Table),
    Schema(Schema),
}

impl Object {
    fn of(&self) -> Of {
        match self {
            Self::Table(table) => Of::Table(table.id),
            Self::Schema(schema) => Of::Schema(schema.id),
        }
    }

    async fn size(&self, conn: &mut PgConnection) -> Result<Option<Size>, sqlx::Error> {
        Ok(match self {
            Self::Table(table) => pgls_catalog::sizes::table_bytes(conn, table)
                .await?
                .map(Size::Bytes),
            Self::Schema(schema) => pgls_catalog::sizes::schema_size(conn, schema)
                .await?
                .map(Size::Pretty),
        })
    }
}

/// The sizes of the database of `settings`, for a hover that came in at `now`.
pub(super) struct DatabaseSizes<'a> {
    pub(super) workspace: &'a WorkspaceServer,
    pub(super) settings: &'a DatabaseSettings,
    pub(super) now: Duration,
}

impl DatabaseSizes<'_> {
    /// The size of `object`, from the cache or else from the database. `None` without a connection
    /// (disabled, or during a backoff), after a failure, if the database has no such object, or if
    /// it isn't known yet: the lookup takes longer than [`RELATION_SIZE_WAIT_MAX`], or too many
    /// run already.
    ///
    /// Cost: waits at most [`RELATION_SIZE_WAIT_MAX`], whatever the size of the file.
    fn size(&self, object: Object) -> Option<Size> {
        // An object that only the file creates has a placeholder id, and no size.
        let of = object.of();
        let (Of::Table(id) | Of::Schema(id)) = of;
        if id <= 0 {
            return None;
        }
        let key = (ConnectionKey::from(self.settings), of);
        let cache = &self.workspace.relation_sizes;
        if let Some(size) = cache.get(&key, self.now) {
            return size;
        }
        // Of a lookup that no hover waited for any more.
        self.record_failure(&key.0);

        let database = &self.workspace.database;
        let looked_up = self
            .workspace
            .with_connection(self.settings, self.now, || {
                let pools = match database.pools(self.settings) {
                    Ok(pools) => pools?,
                    Err(error) => return Some(Err(error)),
                };
                let fingerprint = ConnectionKey::fingerprint(self.settings);
                let (lookup, ended) = cache.start(&key, fingerprint, self.now)?;
                let limit = self.settings.conn_timeout_secs;
                let lookup = lookup.run(pools.pool, pools.address, object, limit);
                if let Err(error) = database.runtime.spawn(lookup) {
                    return Some(Err(error));
                }
                if let Err(RecvTimeoutError::Timeout) = ended.recv_timeout(RELATION_SIZE_WAIT_MAX) {
                    tracing::debug!(
                        "The size of {of:?} takes longer than {RELATION_SIZE_WAIT_MAX:?}, a later hover shows it"
                    );
                }
                cache.get(&key, self.now).map(Ok)
            });
        self.record_failure(&key.0);
        match looked_up? {
            Ok(size) => size,
            Err(error) => {
                tracing::debug!("Failed to look up the size of {of:?}: {error}");
                None
            }
        }
    }

    /// Steps the connection failure that a lookup on the connection of `key` left, if any: it
    /// starts a backoff, as for any other request, from when the connection failed. A lookup can't
    /// step it itself, as it doesn't have the workspace. If no hover waited for it any more, the
    /// next one that needs the database does, and connects at once if the backoff is over by then.
    fn record_failure(&self, key: &ConnectionKey) {
        let Some(failure) = self.workspace.relation_sizes.take_failure(key) else {
            return;
        };
        let result: Result<(), _> = Err(WorkspaceError::from(failure.error));
        self.workspace.record_result(
            &mut self.workspace.state.lock(),
            failure.at,
            key.clone(),
            failure.fingerprint,
            &result,
        );
    }
}

impl pgls_hover::RelationSizes for DatabaseSizes<'_> {
    fn table_bytes(&self, table: &Table) -> Option<i64> {
        match self.size(Object::Table(table.clone()))? {
            Size::Bytes(bytes) => Some(bytes),
            Size::Pretty(_) => None,
        }
    }

    fn schema_size(&self, schema: &Schema) -> Option<String> {
        match self.size(Object::Schema(schema.clone()))? {
            Size::Pretty(size) => Some(size),
            Size::Bytes(_) => None,
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use pgls_catalog::Snapshot;
    use pgls_configuration::database::PartialDatabaseConfiguration;
    use pgls_hover::RelationSizes;
    use sqlx::Executor;

    use super::super::catalogs::CatalogStatus;
    use super::*;

    /// Far longer than anything here takes, also on a loaded machine.
    const LONG: Duration = Duration::from_secs(60);

    fn key(id: i64) -> SizeKey {
        let settings = DatabaseSettings::default();
        (ConnectionKey::from(&settings), Of::Table(id))
    }

    #[test]
    fn sizes_expire() {
        let cache = RelationSizeCache::default();
        let size = Some(Size::Bytes(8192));
        cache.shared.lock().insert(key(1), Duration::ZERO, size);
        assert!(matches!(
            cache.get(&key(1), RELATION_SIZE_TTL - Duration::from_millis(1)),
            Some(Some(Size::Bytes(8192)))
        ));
        assert!(cache.get(&key(1), RELATION_SIZE_TTL).is_none());
        // That there is no size is kept as well.
        cache.shared.lock().insert(key(2), Duration::ZERO, None);
        assert!(matches!(cache.get(&key(2), Duration::ZERO), Some(None)));
    }

    #[test]
    fn the_cache_is_bounded() {
        let cache = RelationSizeCache::default();
        let max = i64::try_from(RELATION_SIZES_MAX).unwrap();
        for id in 0..=max {
            let now = Duration::from_millis(id as u64);
            cache.shared.lock().insert(key(id), now, None);
        }
        assert_eq!(cache.shared.lock().sizes.len(), RELATION_SIZES_MAX);
        // The oldest was dropped.
        assert!(cache.get(&key(0), Duration::ZERO).is_none());
        assert!(cache.get(&key(max), Duration::ZERO).is_some());
    }

    #[test]
    fn lookups_are_bounded_for_each_database() {
        let cache = RelationSizeCache::default();
        let start = |key: &SizeKey| cache.start(key, 0, Duration::ZERO);
        let first = start(&key(1)).unwrap();
        assert!(start(&key(1)).is_none(), "one for each object");
        let _second = start(&key(2)).unwrap();
        assert!(start(&key(3)).is_none());
        let other = DatabaseSettings {
            database: "other".to_string(),
            ..DatabaseSettings::default()
        };
        assert!(start(&(ConnectionKey::from(&other), Of::Table(3))).is_some());
        drop(first);
        assert!(start(&key(3)).is_some());
    }

    /// What the database behind a [`Proxy`] is slow at.
    #[derive(Clone, Copy)]
    pub(crate) enum Slow {
        /// Nothing, until [`Proxy::silence`].
        Nothing,
        /// The login, by this much.
        Login(Duration),
        /// It never answers.
        Everything,
        /// It never answers the query of a size.
        Sizes,
    }

    /// A proxy in front of the test database. It counts the logins, and the connections that the
    /// client has open; the connection that looks for a refusal sends nothing and isn't counted.
    pub(crate) struct Proxy {
        pub(crate) settings: DatabaseSettings,
        logins: Arc<AtomicUsize>,
        /// This many of the first connections are silent.
        silent: Arc<AtomicUsize>,
        open: Arc<AtomicUsize>,
    }

    impl Proxy {
        pub(crate) fn new(test_db: &PgPool, slow: Slow, conn_timeout: Duration) -> Self {
            let options = test_db.connect_options();
            let server = (options.get_host().to_string(), options.get_port());
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut url = url::Url::parse(&pgls_test_utils::db::database_url().unwrap()).unwrap();
            url.set_host(Some("127.0.0.1")).unwrap();
            url.set_port(Some(port)).unwrap();
            url.set_path(options.get_database().unwrap());
            // Unencrypted, so that the proxy sees the queries.
            url.set_query(Some("sslmode=disable"));
            let proxy = Self {
                settings: DatabaseSettings {
                    conn_timeout_secs: conn_timeout,
                    ..DatabaseSettings::from(PartialDatabaseConfiguration {
                        connection_string: Some(url.to_string()),
                        ..Default::default()
                    })
                },
                logins: Arc::default(),
                silent: Arc::default(),
                open: Arc::default(),
            };
            let (logins, open) = (Arc::clone(&proxy.logins), Arc::clone(&proxy.open));
            let silent = Arc::clone(&proxy.silent);
            thread::spawn(move || {
                for client in listener.incoming().map_while(Result::ok) {
                    let (server, logins, open) = (server.clone(), logins.clone(), open.clone());
                    let silent = Arc::clone(&silent);
                    thread::spawn(move || {
                        let mut first = [0; 1024];
                        let read = (&client).read(&mut first).unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        let login = logins.fetch_add(1, Ordering::SeqCst);
                        let is_silent = move || login < silent.load(Ordering::SeqCst);
                        open.fetch_add(1, Ordering::SeqCst);
                        let _ = Self::forward(&client, &first[..read], &server, slow, is_silent);
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
            proxy
        }

        /// Forwards a connection until the client closes it.
        fn forward(
            mut client: &TcpStream,
            first: &[u8],
            server: &(String, u16),
            slow: Slow,
            is_silent: impl Fn() -> bool + Clone + Send + 'static,
        ) -> std::io::Result<()> {
            if let Slow::Login(delay) = slow {
                thread::sleep(delay);
            }
            let mut server = TcpStream::connect(server)?;
            let mut hangs = matches!(slow, Slow::Everything);
            if !hangs {
                server.write_all(first)?;
            }
            let (mut answers, mut to_client) = (server.try_clone()?, client.try_clone()?);
            let holds_answers = is_silent.clone();
            thread::spawn(move || {
                let mut buffer = [0; 16 * 1024];
                while let Ok(read @ 1..) = answers.read(&mut buffer) {
                    if !holds_answers() && to_client.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
                // Nor does the client hear that the server closed it.
                if !holds_answers() {
                    let _ = to_client.shutdown(Shutdown::Both);
                }
            });
            let mut buffer = [0; 16 * 1024];
            loop {
                let read = client.read(&mut buffer)?;
                if read == 0 {
                    return server.shutdown(Shutdown::Both);
                }
                let sent = &buffer[..read];
                let query = b"pg_total_relation_size";
                hangs |= matches!(slow, Slow::Sizes)
                    && sent.windows(query.len()).any(|window| window == query);
                hangs |= is_silent();
                if !hangs {
                    server.write_all(sent)?;
                }
            }
        }

        /// From now on, the connections that are open get no answers, like after a NAT timeout.
        /// New ones do.
        pub(crate) fn silence(&self) {
            self.silent.store(self.logins(), Ordering::SeqCst);
        }

        fn workspace(&self) -> WorkspaceServer {
            let workspace = WorkspaceServer::new();
            workspace.state.lock().use_database(&self.settings);
            workspace
        }

        /// The size that a hover over `table` shows now, and how long it waited.
        fn hover(&self, workspace: &WorkspaceServer, table: &Table) -> (Option<i64>, Duration) {
            let start = Instant::now();
            let sizes = DatabaseSizes {
                workspace,
                settings: &self.settings,
                now: workspace.now(),
            };
            (sizes.table_bytes(table), start.elapsed())
        }

        fn backed_off(&self, workspace: &WorkspaceServer) -> bool {
            let key = ConnectionKey::from(&self.settings);
            let status = workspace.state.lock().catalog(&key, workspace.now());
            matches!(status, CatalogStatus::Unavailable(_))
        }

        pub(crate) fn logins(&self) -> usize {
            self.logins.load(Ordering::SeqCst)
        }

        fn wait_until_closed(&self) {
            wait_until(|| self.open.load(Ordering::SeqCst) == 0);
        }
    }

    fn wait_until(condition: impl Fn() -> bool) {
        let start = Instant::now();
        while !condition() {
            assert!(start.elapsed() < LONG);
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn running(workspace: &WorkspaceServer) -> usize {
        workspace.relation_sizes.shared.lock().running.len()
    }

    fn idle_connections(workspace: &WorkspaceServer) -> usize {
        let pools = workspace.database.cached_pools();
        pools.iter().map(|pools| pools.pool.num_idle()).sum()
    }

    /// Creates `count` tables of the same size and loads them.
    async fn tables(test_db: &PgPool, count: usize) -> Vec<Table> {
        for n in 0..count {
            let create = format!("create table sized_{n} as select 1 as id");
            test_db
                .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(create)))
                .await
                .unwrap();
        }
        let snapshot = Snapshot::load(test_db).await.unwrap();
        let sized = |table: &&Table| table.name.starts_with("sized_");
        let tables: Vec<_> = snapshot.tables.iter().filter(sized).cloned().collect();
        assert_eq!(tables.len(), count);
        tables
    }

    /// The first hover stops waiting, but its lookup goes on: the next one shows the size, and
    /// one over another table uses its connection.
    #[pgls_test_utils::db_test]
    async fn a_later_hover_shows_the_size_of_a_slow_lookup(test_db: PgPool) {
        let tables = tables(&test_db, 2).await;
        let login = 2 * RELATION_SIZE_WAIT_MAX;
        let proxy = Proxy::new(&test_db, Slow::Login(login), LONG);
        let workspace = proxy.workspace();

        let (size, waited) = proxy.hover(&workspace, &tables[0]);
        assert_eq!(size, None);
        assert!(waited >= RELATION_SIZE_WAIT_MAX, "{waited:?}");
        // Nothing is kept yet, and no second lookup starts.
        assert_eq!(running(&workspace), 1);
        assert_eq!(proxy.hover(&workspace, &tables[0]).0, None);

        wait_until(|| running(&workspace) == 0);
        assert!(proxy.hover(&workspace, &tables[0]).0.is_some());
        wait_until(|| idle_connections(&workspace) == 1);
        assert!(proxy.hover(&workspace, &tables[1]).0.is_some());
        assert_eq!(proxy.logins(), 1);
    }

    /// A hover whose size can't be looked up, because the database is gone since the schema was
    /// loaded, doesn't take the schema away: the next edit and completion would go without it until
    /// the backoff ends. The backoff still keeps the next hover from connecting.
    #[pgls_test_utils::db_test]
    async fn a_hover_without_the_database_keeps_the_loaded_schema(test_db: PgPool) {
        let tables = tables(&test_db, 2).await;
        let proxy = Proxy::new(&test_db, Slow::Nothing, Duration::from_secs(3));
        let workspace = proxy.workspace();
        let loaded = || {
            let catalog = workspace.catalog(&proxy.settings, workspace.now());
            catalog.is_some_and(|catalog| catalog.is_ok())
        };
        assert!(loaded());

        // From now on, nothing answers.
        proxy.silent.store(usize::MAX, Ordering::SeqCst);
        proxy.hover(&workspace, &tables[0]);
        wait_until(|| running(&workspace) == 0);
        proxy.hover(&workspace, &tables[0]);
        assert!(proxy.backed_off(&workspace));
        assert!(loaded());
        let logins = proxy.logins();
        assert_eq!(proxy.hover(&workspace, &tables[1]).0, None);
        assert_eq!(proxy.logins(), logins);
    }

    /// Of ten hovers over a database that hangs, two start a lookup and wait. Both end at the
    /// connection timeout and close their connections, and the next hover backs off.
    #[pgls_test_utils::db_test]
    async fn lookups_on_a_hanging_database_end_at_their_limit(test_db: PgPool) {
        let tables = tables(&test_db, 10).await;
        let limit = Duration::from_secs(3);
        let proxy = Proxy::new(&test_db, Slow::Everything, limit);
        let workspace = proxy.workspace();

        let start = Instant::now();
        let waited: Vec<_> = tables
            .iter()
            .map(|table| proxy.hover(&workspace, table))
            .collect();
        assert!(waited.iter().all(|(size, _)| size.is_none()));
        let long = |(_, waited): &&(_, Duration)| *waited >= RELATION_SIZE_WAIT_MAX;
        assert_eq!(waited.iter().filter(long).count(), 2, "{waited:?}");
        assert_eq!(running(&workspace), 2);
        assert_eq!(proxy.logins(), 2);
        assert!(!proxy.backed_off(&workspace));

        wait_until(|| running(&workspace) == 0);
        assert!(start.elapsed() >= limit, "{:?}", start.elapsed());
        proxy.wait_until_closed();
        let (size, waited) = proxy.hover(&workspace, &tables[9]);
        assert_eq!(size, None);
        assert!(waited < RELATION_SIZE_WAIT_MAX, "{waited:?}");
        assert!(proxy.backed_off(&workspace));
        assert_eq!(proxy.logins(), 2);
    }

    /// A query that hangs on an open connection ends at the limit as well, and its connection is
    /// closed rather than returned to the pool, also if the pool was dropped meanwhile. That
    /// isn't a connection failure.
    #[pgls_test_utils::db_test]
    async fn a_hanging_query_closes_its_connection(test_db: PgPool) {
        let tables = tables(&test_db, 1).await;
        for drop_pools in [false, true] {
            let proxy = Proxy::new(&test_db, Slow::Sizes, Duration::from_secs(2));
            let workspace = proxy.workspace();
            assert_eq!(proxy.hover(&workspace, &tables[0]).0, None);
            assert_eq!(running(&workspace), 1);
            if drop_pools {
                let key = ConnectionKey::from(&proxy.settings);
                workspace.database.drop_connection(&key);
            }
            wait_until(|| running(&workspace) == 0);
            proxy.wait_until_closed();
            assert_eq!(idle_connections(&workspace), 0);

            // That there is no size is kept.
            let (size, waited) = proxy.hover(&workspace, &tables[0]);
            assert_eq!(size, None);
            assert!(waited < RELATION_SIZE_WAIT_MAX, "{waited:?}");
            assert_eq!(proxy.logins(), 1);
            assert!(!proxy.backed_off(&workspace));
        }
    }

    /// The lookups don't keep the workspace, or its runtime, alive.
    #[pgls_test_utils::db_test]
    async fn dropping_the_workspace_ends_its_lookups(test_db: PgPool) {
        let tables = tables(&test_db, 2).await;
        let proxy = Proxy::new(&test_db, Slow::Everything, 10 * LONG);
        let workspace = proxy.workspace();
        for table in &tables {
            assert_eq!(proxy.hover(&workspace, table).0, None);
        }
        assert_eq!(running(&workspace), 2);
        let shared = Arc::downgrade(&workspace.relation_sizes.shared);
        drop(workspace);
        proxy.wait_until_closed();
        wait_until(|| shared.strong_count() == 0);
    }
}
