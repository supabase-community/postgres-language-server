//! Loads a [`Snapshot`] over a few connections that take batches of its queries from one queue, and
//! gives up on a database that went silent.
//!
//! A batch is one message of the simple query protocol, so it takes one round trip. sqlx's typed
//! queries take two each, to prepare and to execute, which is most of the load on a slow network.
//! Their typed decoding stays: each [`SnapshotItem::load`] decodes the rows of its own query from
//! the results of the batch, see [`Rows`]. The only difference is that Postgres sends the values
//! as text.

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::TryStreamExt;
use futures_util::future::{self, BoxFuture};
use futures_util::stream::{self, BoxStream, FuturesUnordered, StreamExt};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgQueryResult, PgRow, PgStatement, PgTypeInfo};
use sqlx::query::Map;
use sqlx::{
    AssertSqlSafe, Connection, Describe, Either, Execute, Executor, IntoArguments, PgConnection,
    PgPool, Postgres, SqlStr,
};

use super::changes::{self, CatalogMark};
use super::{
    Column, Extension, Function, Index, Policy, PostgresCast, PostgresOperator, PostgresType, Role,
    Schema, Sequence, Snapshot, SnapshotItem, Table, Trigger, Version,
};

/// The most connections that [`Snapshot::load`] uses at once. Small hosted databases allow 15 to
/// 25 connections, which the load shares with the application and other editors, so it can't have
/// one for each of its queries. Opening a connection takes about six round trips and a batch of
/// queries one, so more connections gain little.
pub const LOAD_CONNECTIONS_MAX: u32 = 4;

/// The oldest server version whose catalogs the queries of the snapshot can read, as in
/// `server_version_num`: they need `pg_type.typsubscript`.
const SERVER_VERSION_MIN: u32 = 140_000;

/// Fails for a server that is too old, whose first query would fail with an error that doesn't
/// name the reason. The server reports its version when it accepts the connection.
fn check_server_version(version: Option<u32>) -> Result<(), sqlx::Error> {
    let Some(version) = version.filter(|version| *version < SERVER_VERSION_MIN) else {
        return Ok(());
    };
    // Before Postgres 10, the major version had two parts.
    let (major, minor) = (version / 10_000, version % 10_000);
    let version = if major < 10 {
        format!("{major}.{}.{}", minor / 100, minor % 100)
    } else {
        format!("{major}.{minor}")
    };
    Err(sqlx::Error::InvalidArgument(format!(
        "Postgres {version} is not supported, the oldest supported version is Postgres {}",
        SERVER_VERSION_MIN / 10_000
    )))
}

/// Puts the result of a query into the snapshot.
type Store = Box<dyn FnOnce(&mut Snapshot) -> Result<(), sqlx::Error> + Send>;

/// How often a load looks whether rows arrived, in parts of the longest silence. It notices a
/// silent database at most one part late.
const SILENCE_CHECKS: u32 = 20;

/// How many characters of a query identify it in `pg_stat_activity`, which may cut it after 99
/// bytes (the least `track_activity_query_size`). A batch has the text of its first query there.
const QUERY_PREFIX_LEN: usize = 90;

/// Whether the server works on a query of a load: it computes, reads, or waits for a lock. One
/// that waits for its client (`ClientWrite`) has rows for a connection that is gone.
const IS_COMPUTING: &str = "
    select exists (
        select from pg_catalog.pg_stat_activity
        where datname = current_database()
          and pid <> pg_backend_pid()
          and state = 'active'
          and wait_event_type is distinct from 'Client'
          and left(query, $1) = any($2)
    )";

/// The results of a batch, which arrive in the order of its queries. Each [`SnapshotItem::load`]
/// takes those of its query with [`Self::fetch_all`]. Counts the rows that arrive.
pub(crate) struct Rows<'a> {
    source: Source<'a>,
    received: Option<&'a AtomicU64>,
}

enum Source<'a> {
    Batch {
        /// The queries whose results weren't taken yet.
        queries: std::slice::Iter<'static, LoadQuery>,
        results: BoxStream<'a, Result<Either<PgQueryResult, PgRow>, sqlx::Error>>,
    },
    /// Runs each query on its own with sqlx's prepared statements, to compare the results.
    #[cfg(test)]
    Connection(&'a mut PgConnection),
}

impl<'a> Rows<'a> {
    /// Sends `queries` as one message, after the query for the server if `with_server`, whose result
    /// [`Self::fetch_server`] takes first.
    fn of_batch(
        connection: &'a mut PgConnection,
        queries: &'static [LoadQuery],
        with_server: bool,
        received: &'a AtomicU64,
    ) -> Self {
        // A newline ends a comment, which may be the last thing in a query.
        let batch = (with_server.then_some(changes::SERVER).into_iter())
            .chain(queries.iter().map(|query| query.sql))
            .map(|sql| sql.trim_end().trim_end_matches(';'))
            .collect::<Vec<_>>()
            .join("\n;\n");
        Self {
            source: Source::Batch {
                queries: queries.iter(),
                results: sqlx::raw_sql(AssertSqlSafe(batch)).fetch_many(connection),
            },
            received: Some(received),
        }
    }

    /// The rows of a query outside of a load.
    #[cfg(test)]
    pub(super) fn of(connection: &'a mut PgConnection) -> Self {
        Self {
            source: Source::Connection(connection),
            received: None,
        }
    }

    /// The server that the batch runs on.
    async fn fetch_server(&mut self) -> Result<String, sqlx::Error> {
        let results = match &mut self.source {
            Source::Batch { results, .. } => results,
            #[cfg(test)]
            Source::Connection(_) => return Err(not_in_a_batch()),
        };
        let mut server = None;
        while let Some(Either::Right(row)) = results.try_next().await? {
            server = Some(sqlx::Row::try_get(&row, "server")?);
        }
        server.ok_or(sqlx::Error::RowNotFound)
    }

    pub(super) async fn fetch_all<'q, F, O, A>(
        &mut self,
        query: Map<'q, Postgres, F, A>,
    ) -> Result<Vec<O>, sqlx::Error>
    where
        F: FnMut(PgRow) -> Result<O, sqlx::Error> + Send,
        O: Send + Unpin,
        A: 'q + Send + IntoArguments<Postgres>,
    {
        let received = self.received;
        let mut rows = query.fetch(self);
        let mut fetched = Vec::new();
        while let Some(row) = rows.try_next().await? {
            if let Some(received) = received {
                received.fetch_add(1, Ordering::Relaxed);
            }
            fetched.push(row);
        }
        Ok(fetched)
    }

    /// Reads the end of the batch, after the results of every query were taken, so that the
    /// connection can be used again.
    async fn finish(self) -> Result<(), sqlx::Error> {
        match self.source {
            Source::Batch {
                mut queries,
                mut results,
            } => {
                if queries.next().is_some() || results.try_next().await?.is_some() {
                    return Err(sqlx::Error::Protocol(
                        "a batch of the snapshot has results that nothing took".into(),
                    ));
                }
                Ok(())
            }
            #[cfg(test)]
            Source::Connection(_) => Ok(()),
        }
    }
}

impl fmt::Debug for Rows<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rows").finish_non_exhaustive()
    }
}

/// Answers a query with its results in the batch, which was sent already.
impl<'c> Executor<'c> for &'c mut Rows<'_> {
    type Database = Postgres;

    fn fetch_many<'e, 'q, E>(
        self,
        query: E,
    ) -> BoxStream<'e, Result<Either<PgQueryResult, PgRow>, sqlx::Error>>
    where
        'c: 'e,
        'q: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        let (queries, results) = match &mut self.source {
            Source::Batch { queries, results } => (queries, results),
            #[cfg(test)]
            Source::Connection(connection) => return connection.fetch_many(query),
        };
        let expected = queries.next().map(|query| query.sql);
        if expected != Some(query.sql().as_str()) {
            let error = "a query of the snapshot isn't the next one of its batch";
            return stream::once(future::ready(Err(sqlx::Error::Protocol(error.into())))).boxed();
        }
        // Up to the result that ends the rows of this query.
        stream::try_unfold(Some(results), |results| async move {
            let Some(results) = results else {
                return Ok(None);
            };
            match results.try_next().await? {
                Some(Either::Right(row)) => Ok(Some((Either::Right(row), Some(results)))),
                Some(Either::Left(done)) => Ok(Some((Either::Left(done), None))),
                None => Err(sqlx::Error::Protocol(
                    "a batch of the snapshot ended before its last query".into(),
                )),
            }
        })
        .boxed()
    }

    fn fetch_optional<'e, 'q, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<PgRow>, sqlx::Error>>
    where
        'c: 'e,
        'q: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        // To the end of the results, where the next query's start.
        let rows = Executor::fetch_all(self, query);
        Box::pin(async move { Ok(rows.await?.into_iter().next()) })
    }

    fn prepare_with<'e>(
        self,
        _: SqlStr,
        _: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, Result<PgStatement, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(future::ready(Err(not_in_a_batch())))
    }

    fn describe<'e>(self, _: SqlStr) -> BoxFuture<'e, Result<Describe<Postgres>, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(future::ready(Err(not_in_a_batch())))
    }
}

fn not_in_a_batch() -> sqlx::Error {
    sqlx::Error::Protocol("the queries of a batch aren't prepared".into())
}

/// A query of the snapshot.
struct LoadQuery {
    sql: &'static str,
    /// Takes its rows from the batch. Boxing the future pins down the lifetime of the borrowed
    /// results, which the compiler otherwise can't prove to be `Send`.
    load: for<'a> fn(&'a mut Rows<'_>) -> BoxFuture<'a, Result<Store, sqlx::Error>>,
}

/// The query in `queries/$name.sql`, whose rows go to the field `$name` of the snapshot.
macro_rules! load_query {
    ($name:ident, $item:ty) => {
        load_query!(stringify!($name), $item, |snapshot, items| {
            snapshot.$name = items;
            Ok(())
        })
    };
    ($file:expr, $item:ty, |$snapshot:ident, $items:ident| $store:block) => {
        LoadQuery {
            sql: include_str!(concat!("queries/", $file, ".sql")),
            load: |rows| {
                Box::pin(async move {
                    let $items = <$item>::load(rows).await?;
                    Ok(Box::new(move |$snapshot: &mut Snapshot| $store) as Store)
                })
            },
        }
    };
}

/// The queries of a snapshot, in the batches that the connections take. The slowest batch decides
/// how long the load takes, so each has one of the four slowest queries: those for the columns,
/// types and indexes of a large schema, and for the functions, which are the slowest of a small one.
const LOAD_BATCHES: [&[LoadQuery]; LOAD_CONNECTIONS_MAX as usize] = [
    &[load_query!(columns, Column)],
    &[
        load_query!(types, PostgresType),
        load_query!("versions", Version, |snapshot, versions| {
            snapshot.version = versions
                .into_iter()
                .next()
                .ok_or(sqlx::Error::RowNotFound)?;
            Ok(())
        }),
        load_query!(extensions, Extension),
        load_query!(roles, Role),
        load_query!(casts, PostgresCast),
        load_query!(operators, PostgresOperator),
    ],
    &[
        load_query!(indexes, Index),
        load_query!(tables, Table),
        load_query!(policies, Policy),
        load_query!(triggers, Trigger),
        load_query!(sequences, Sequence),
    ],
    &[
        load_query!(functions, Function),
        load_query!(schemas, Schema),
    ],
];

/// A connection of the load. Dropping it closes it, also in the middle of a query when the load
/// fails or is cancelled, unless it was [kept](Self::keep).
struct LoadConnection {
    connection: PoolConnection<Postgres>,
    keep: bool,
}

impl LoadConnection {
    /// Returns the connection to the pool, and waits for the round trip with which sqlx tests it.
    /// A query that directly follows the load, like the size that a hover shows, would open
    /// another connection otherwise, which takes longer and may be one too many.
    async fn keep(mut self) {
        self.keep = true;
        self.connection.return_to_pool().await;
    }
}

impl Drop for LoadConnection {
    fn drop(&mut self) {
        if !self.keep {
            self.connection.close_on_drop();
        }
    }
}

/// What a worker did last.
enum Step {
    Connected(Result<LoadConnection, sqlx::Error>),
    /// See [`Marking::Take`].
    Marked(LoadConnection, Option<CatalogMark>),
    Queried(LoadConnection, Result<Batch, sqlx::Error>),
}

/// What a batch returned.
struct Batch {
    stores: Vec<Store>,
    /// The server that it ran on, if the load has a mark.
    server: Option<String>,
}

/// How a load gets the [`CatalogMark`] that tells later whether the schema changed.
pub(super) enum Marking {
    None,
    /// The first connection takes it before any query of the load starts.
    Take,
    /// A look before the load took it.
    Since(CatalogMark),
}

/// Whether the queries of a load may start, see [`Marking::Take`].
enum Phase {
    /// The first connection takes the mark.
    Unmarked,
    /// The mark is being taken, and these connections wait for it.
    Taking(Vec<LoadConnection>),
    /// With the mark, if the load has one.
    Loading(Option<CatalogMark>),
}

async fn connect(pool: &PgPool) -> Step {
    Step::Connected(pool.acquire().await.map(|connection| LoadConnection {
        connection,
        keep: false,
    }))
}

/// Takes the mark of a load. If that fails, the load goes on without it, see
/// [`CatalogMark::after_error`]. If it failed because the connection died, the next query on it fails
/// the load.
async fn mark(mut connection: LoadConnection) -> Step {
    let mark = CatalogMark::take(&mut connection.connection)
        .await
        .inspect_err(|error| {
            tracing::debug!("Loading the snapshot without its mark: {error}");
        })
        .map_or_else(|error| CatalogMark::after_error(&error), Some);
    Step::Marked(connection, mark)
}

async fn run(
    mut connection: LoadConnection,
    batch: &'static [LoadQuery],
    with_server: bool,
    received: &AtomicU64,
) -> Step {
    let result = load_batch(&mut connection.connection, batch, with_server, received).await;
    Step::Queried(connection, result)
}

async fn load_batch(
    connection: &mut PgConnection,
    batch: &'static [LoadQuery],
    with_server: bool,
    received: &AtomicU64,
) -> Result<Batch, sqlx::Error> {
    let mut rows = Rows::of_batch(connection, batch, with_server, received);
    let server = if with_server {
        Some(rows.fetch_server().await?)
    } else {
        None
    };
    let mut stores = Vec::with_capacity(batch.len());
    for query in batch {
        stores.push((query.load)(&mut rows).await?);
    }
    rows.finish().await?;
    Ok(Batch { stores, server })
}

/// Returns once `received` didn't change for `max`.
async fn silence(received: &AtomicU64, max: Duration) {
    let mut seen = received.load(Ordering::Relaxed);
    let mut since = tokio::time::Instant::now();
    while since.elapsed() < max {
        tokio::time::sleep(max / SILENCE_CHECKS).await;
        let now = received.load(Ordering::Relaxed);
        if now != seen {
            seen = now;
            since = tokio::time::Instant::now();
        }
    }
}

/// Returns once the database sent nothing for `max` and doesn't work on a query of the load either.
/// The silence alone doesn't tell a connection that is gone from a server that computes long
/// before its first row, or waits for the lock of a migration. So a new connection asks the server,
/// which it has to answer within `max`. While it works, it's asked again after each `max`.
async fn until_gone(pool: &PgPool, received: &AtomicU64, max: Duration) {
    loop {
        silence(received, max).await;
        let before = received.load(Ordering::Relaxed);
        let computing = match tokio::time::timeout(max, is_computing(pool)).await {
            Ok(Ok(computing)) => computing,
            Ok(Err(error)) => {
                tracing::debug!("Can't ask the silent database what it does: {error}");
                false
            }
            Err(_) => false,
        };
        if !computing && received.load(Ordering::Relaxed) == before {
            return;
        }
        tracing::debug!("The database sent nothing for {max:?}, but works on the snapshot");
    }
}

/// Asks the server on a connection of its own, since those of the pool may be gone too.
async fn is_computing(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let prefixes: Vec<String> = LOAD_BATCHES
        .iter()
        .filter_map(|batch| batch.first())
        .map(|query| query.sql)
        // A load with a mark takes it with the first one, and starts its batches with the other.
        .chain([changes::CHANGES, changes::SERVER])
        .map(|sql| sql.chars().take(QUERY_PREFIX_LEN).collect())
        .collect();
    let mut connection = PgConnection::connect_with(&pool.connect_options()).await?;
    let computing = sqlx::query_scalar(IS_COMPUTING)
        .bind(QUERY_PREFIX_LEN as i32)
        .bind(prefixes)
        .fetch_one(&mut connection)
        .await?;
    connection.close().await?;
    Ok(computing)
}

/// Loads the snapshot with up to [`LOAD_CONNECTIONS_MAX`] workers, fewer if the pool is smaller.
///
/// Each worker holds a connection of the pool and runs one batch after the other on it, because
/// sqlx tests a connection with a round trip whenever it returns to the pool and leaves it. When
/// no batch is left, the workers close their connections, so that others can use the slots, e.g.
/// the next in line at a session pooler. Only the last one leaves its connection to the pool.
///
/// The other workers log in once the first one has, which starts its queries meanwhile. Rejected
/// logins get a client banned, e.g. by Supabase after about three, so a wrong password must cost
/// one and not one per worker. If the first worker can't connect, the load fails with its error. If
/// another can't, the rest runs all the batches. A query that fails, also because its connection
/// died, fails the load at once.
///
/// With [`Marking::Take`], no query starts before the first connection has the mark. So the snapshot
/// has every change that the mark has. Without that order, a migration between a query and the mark
/// would be in the mark only, and no look would ever find that the snapshot lacks it. The others
/// still log in meanwhile, which takes longer unless the server is close.
///
/// With `silence_max`, the load also fails once no query received a row for that long, unless the
/// server says that it works on one, see [`until_gone`]. The queries
/// share the bandwidth, so one of them may get nothing for long while the others do. The time in
/// which no query runs, as every worker waits for its connection, has the timeout of the pool.
pub(super) async fn load(
    pool: &PgPool,
    marking: Marking,
    silence_max: Option<Duration>,
) -> Result<(Snapshot, Option<CatalogMark>), sqlx::Error> {
    let received = AtomicU64::new(0);
    let workers_max = LOAD_CONNECTIONS_MAX.min(pool.options().get_max_connections());
    let mut steps: FuturesUnordered<BoxFuture<'_, Step>> = FuturesUnordered::new();
    steps.push(Box::pin(connect(pool)));
    let mut other_workers = 1..workers_max;

    let mut queue = LOAD_BATCHES.into_iter();
    let mut running = 0_usize;
    let mut snapshot = Snapshot::default();
    let mut connect_error = None;
    let mut phase = match marking {
        Marking::None => Phase::Loading(None),
        Marking::Take => Phase::Unmarked,
        Marking::Since(mark) => Phase::Loading(Some(mark)),
    };
    let mut servers = Vec::new();
    loop {
        let step = match silence_max {
            Some(max) if running > 0 => tokio::select! {
                step = steps.next() => step,
                () = until_gone(pool, &received, max) => {
                    return Err(sqlx::Error::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("the database sent nothing for {max:?}"),
                    )));
                }
            },
            _ => steps.next().await,
        };
        let Some(step) = step else {
            break;
        };
        // The connections that take the next batches.
        let ready = match step {
            Step::Connected(Ok(connection)) => {
                check_server_version(connection.connection.server_version_num())?;
                for _ in other_workers.by_ref() {
                    steps.push(Box::pin(connect(pool)));
                }
                match &mut phase {
                    Phase::Unmarked => {
                        phase = Phase::Taking(Vec::new());
                        running += 1;
                        steps.push(Box::pin(mark(connection)));
                        continue;
                    }
                    Phase::Taking(waiting) => {
                        waiting.push(connection);
                        continue;
                    }
                    Phase::Loading(_) => vec![connection],
                }
            }
            Step::Marked(connection, mark) => {
                running -= 1;
                let mut ready = vec![connection];
                if let Phase::Taking(waiting) = std::mem::replace(&mut phase, Phase::Loading(mark))
                {
                    ready.extend(waiting);
                }
                ready
            }
            Step::Connected(Err(error)) => {
                tracing::debug!("Loading the snapshot with a connection less: {error}");
                connect_error.get_or_insert(error);
                continue;
            }
            Step::Queried(connection, result) => {
                let Batch { stores, server } = result?;
                for store in stores {
                    store(&mut snapshot)?;
                }
                servers.extend(server);
                running -= 1;
                vec![connection]
            }
        };
        let with_server = matches!(phase, Phase::Loading(Some(_)));
        let mut idle = None;
        for connection in ready {
            if let Some(batch) = queue.next() {
                running += 1;
                steps.push(Box::pin(run(connection, batch, with_server, &received)));
            } else {
                idle = Some(connection);
            }
        }
        if running == 0
            && let Some(connection) = idle
        {
            // The workers that still wait for a connection aren't needed anymore.
            drop(steps);
            match silence_max {
                // Dropping it if it went silent now closes it.
                Some(max) => {
                    let _ = tokio::time::timeout(max, connection.keep()).await;
                }
                None => connection.keep().await,
            }
            snapshot.typing_metadata = true;
            let mark = match phase {
                Phase::Loading(mark) => mark.map(|mark| mark.if_on_one_server(&servers)),
                Phase::Unmarked | Phase::Taking(_) => None,
            };
            return Ok((snapshot, mark));
        }
    }
    // The first worker failed to connect: one that connects goes on until the queue is empty.
    Err(connect_error.unwrap_or(sqlx::Error::PoolTimedOut))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use futures_util::future::{join, join3};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
    use sqlx::{
        AssertSqlSafe, Column as _, Executor, PgPool, Postgres, Row, Statement, Transaction,
        TypeInfo,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{LOAD_CONNECTIONS_MAX, Snapshot};
    use crate::snapshot::CatalogComparison;
    use crate::{Catalog, Lookup};

    /// How long a load may take that has to end, on a loaded machine.
    const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

    /// How often a test looks at the connections, every 10 ms.
    const CHECKS_MAX: usize = 6_000;

    /// The pool of a client that connects as an editor does, with more connections than a load
    /// uses and named `application`.
    fn client(options: PgConnectOptions, application: &str) -> PgPool {
        PgPoolOptions::new()
            .max_connections(2 * LOAD_CONNECTIONS_MAX)
            .acquire_timeout(LOAD_TIMEOUT)
            .connect_lazy_with(options.application_name(application))
    }

    fn options(test_db: &PgPool) -> PgConnectOptions {
        test_db.connect_options().as_ref().clone()
    }

    /// A name for this test in the views and roles that all databases of the server share.
    fn unique_name(test_db: &PgPool) -> String {
        options(test_db).get_database().unwrap().to_string()
    }

    async fn drop_role(test_db: &PgPool, role: &str) {
        let drop = format!("drop role if exists \"{role}\"");
        test_db.execute(AssertSqlSafe(drop)).await.unwrap();
    }

    /// Creates a role that may open `connections`, and returns its name and the options to
    /// connect as it.
    async fn limited_role(test_db: &PgPool, connections: u32) -> (String, PgConnectOptions) {
        let role = format!("{}_{connections}", unique_name(test_db));
        drop_role(test_db, &role).await;
        let create = format!(
            "create role \"{role}\" login password 'limited' connection limit {connections}"
        );
        test_db.execute(AssertSqlSafe(create)).await.unwrap();
        let options = options(test_db).username(&role).password("limited");
        (role, options)
    }

    /// Locks `table` of the catalog of this database, so that a load waits for the transaction. Only
    /// for catalogs without a syscache: the first login to a database reads the others, and would
    /// wait too.
    async fn lock(test_db: &PgPool, table: &str) -> Transaction<'static, Postgres> {
        let mut transaction = test_db.begin().await.unwrap();
        let lock = format!("lock table pg_catalog.{table} in access exclusive mode");
        transaction.execute(AssertSqlSafe(lock)).await.unwrap();
        transaction
    }

    /// The connections of `application`, and how many of them wait for a lock.
    async fn connections(
        db: impl Executor<'_, Database = Postgres>,
        application: &str,
    ) -> (i64, i64) {
        // Without clearing it, a transaction sees the activity of its first look.
        sqlx::query_as(
            "select count(*), count(*) filter (where wait_event_type = 'Lock')
            from (select pg_stat_clear_snapshot() offset 0) cleared, pg_stat_get_activity(null)
            where application_name = $1",
        )
        .bind(application)
        .fetch_one(db)
        .await
        .unwrap()
    }

    /// Waits until `application` has `expected` connections.
    async fn wait_for_connections(test_db: &PgPool, application: &str, expected: i64) {
        let mut open = -1;
        for _ in 0..CHECKS_MAX {
            open = connections(test_db, application).await.0;
            if open == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{open} connections are open instead of {expected}");
    }

    /// Answers every login on `listener` with the error `code`, and counts them in `logins`.
    async fn reject_logins(listener: TcpListener, code: &str, logins: &AtomicUsize) {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            // The startup message: its length, which includes itself, and the parameters.
            let length = client.read_u32().await.unwrap();
            let mut parameters = vec![0; length as usize - 4];
            client.read_exact(&mut parameters).await.unwrap();
            logins.fetch_add(1, Ordering::Relaxed);

            let fields = format!("SFATAL\0VFATAL\0C{code}\0Mrejected\0\0");
            client.write_u8(b'E').await.unwrap();
            client.write_u32(fields.len() as u32 + 4).await.unwrap();
            client.write_all(fields.as_bytes()).await.unwrap();
        }
    }

    /// Several rejected logins get the client banned, so one has to be enough.
    #[test]
    fn servers_before_postgres_14_are_not_supported() {
        let error = |version| {
            super::check_server_version(version)
                .err()
                .map(|error| error.to_string())
        };
        for supported in [None, Some(140_000), Some(180_006)] {
            assert_eq!(error(supported), None);
        }
        assert_eq!(
            error(Some(130_023)).as_deref(),
            Some("Postgres 13.23 is not supported, the oldest supported version is Postgres 14")
        );
        assert!(error(Some(90_624)).unwrap().starts_with("Postgres 9.6.24 "));
    }

    #[tokio::test]
    async fn a_rejected_login_is_the_only_one() {
        // A wrong password, a refused role and a missing database.
        for code in ["28P01", "28000", "3D000"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let options = PgConnectOptions::new_without_pgpass()
                .host("127.0.0.1")
                .port(listener.local_addr().unwrap().port())
                .username("postgres")
                .password("wrong")
                .ssl_mode(PgSslMode::Disable);
            let pool = client(options, "rejected");
            let logins = AtomicUsize::new(0);

            let error = tokio::select! {
                loaded = Snapshot::load(&pool) => loaded.unwrap_err(),
                () = reject_logins(listener, code, &logins) => unreachable!(),
            };
            let rejected = error.as_database_error().and_then(|error| error.code());
            assert_eq!(rejected.as_deref(), Some(code), "{error}");
            assert_eq!(logins.into_inner(), 1, "{code}");
        }
    }

    #[pgls_test_utils::db_test]
    async fn a_role_with_few_connections_can_load(test_db: PgPool) {
        for limit in [1, LOAD_CONNECTIONS_MAX] {
            let (role, options) = limited_role(&test_db, limit).await;
            let pool = client(options, &role);
            let snapshot = Snapshot::load(&pool).await.unwrap();
            assert!(snapshot.typing_metadata);
            assert!(!snapshot.schemas.is_empty());
            assert!(!snapshot.operators.is_empty());
            assert!(snapshot.version.version_num.is_some());
            pool.close().await;
            wait_for_connections(&test_db, &role, 0).await;
            drop_role(&test_db, &role).await;
        }
    }

    #[pgls_test_utils::db_test]
    async fn a_load_uses_few_connections_and_leaves_one(test_db: PgPool) {
        let name = unique_name(&test_db);
        let pool = client(options(&test_db), &name);
        let max = i64::from(LOAD_CONNECTIONS_MAX);

        let mut locked = lock(&test_db, "pg_description").await;
        let look = async {
            let mut checks = 0;
            while connections(&mut *locked, &name).await.1 < max {
                checks += 1;
                assert!(checks < CHECKS_MAX, "the load doesn't use its connections");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // Time for more connections, if the load opened them.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(connections(&mut *locked, &name).await.0, max);
            locked.commit().await.unwrap();
        };
        let (loaded, ()) = join(Snapshot::load(&pool), look).await;
        loaded.unwrap();

        // The next query runs on the one that is left, also right after the load.
        assert_eq!(pool.num_idle(), 1);
        pool.execute("select 1").await.unwrap();
        wait_for_connections(&test_db, &name, 1).await;
        assert_eq!(pool.size(), 1);
        pool.close().await;
    }

    /// The queries of schemas and tables leave out what the role has no privileges on.
    #[pgls_test_utils::db_test]
    async fn schemas_without_privileges_are_unknown_and_not_missing(test_db: PgPool) {
        test_db
            .execute(
                "create schema with_table; create table with_table.t (id int);
                create schema with_function;
                create function with_function.f() returns int language sql as 'select 1';
                create schema with_sequence; create sequence with_sequence.s;",
            )
            .await
            .unwrap();
        let (role, options) = limited_role(&test_db, LOAD_CONNECTIONS_MAX).await;
        let pool = client(options, &role);
        let snapshot = Snapshot::load(&pool).await.unwrap();
        pool.close().await;
        wait_for_connections(&test_db, &role, 0).await;
        drop_role(&test_db, &role).await;

        let catalog = Catalog::from_snapshot(snapshot);
        let snapshot = catalog.snapshot().unwrap();
        for schema in ["with_table", "with_function", "with_sequence"] {
            assert_eq!(catalog.schema(schema), Lookup::Unknown, "{schema}");
            // Completions and hover read the list of the snapshot.
            assert!(snapshot.find_schema(schema).is_none(), "{schema}");
        }
        assert_eq!(catalog.schema("public"), Lookup::Found(()));
        assert_eq!(catalog.schema("missing"), Lookup::Missing);
    }

    /// Two loads of one client and one of another share the connections that their role may open.
    #[pgls_test_utils::db_test]
    async fn loads_at_once_share_the_connections(test_db: PgPool) {
        let (role, options) = limited_role(&test_db, LOAD_CONNECTIONS_MAX).await;
        let (first, second) = (client(options.clone(), &role), client(options, &role));
        let (one, two, three) = join3(
            Snapshot::load(&first),
            Snapshot::load(&first),
            Snapshot::load(&second),
        )
        .await;
        for loaded in [one, two, three] {
            assert!(!loaded.unwrap().schemas.is_empty());
        }
        first.close().await;
        second.close().await;
        wait_for_connections(&test_db, &role, 0).await;
        drop_role(&test_db, &role).await;
    }

    /// A server that sends nothing because it works, here because it waits for the lock of a
    /// migration, isn't taken for one that is gone.
    #[pgls_test_utils::db_test]
    async fn a_silent_server_that_works_is_waited_for(test_db: PgPool) {
        let silence_max = Duration::from_millis(500);
        let pool = client(options(&test_db), &unique_name(&test_db));
        let locked = lock(&test_db, "pg_description").await;
        let unlock = async {
            tokio::time::sleep(6 * silence_max).await;
            locked.commit().await.unwrap();
        };
        let start = std::time::Instant::now();
        let load = tokio::time::timeout(
            LOAD_TIMEOUT,
            Snapshot::load_unless_silent(&pool, silence_max),
        );
        let (loaded, ()) = join(load, unlock).await;
        assert!(!loaded.expect("the load hangs").unwrap().schemas.is_empty());
        assert!(start.elapsed() > 5 * silence_max, "it didn't wait");
        pool.close().await;
    }

    /// The server recognises a load by the first characters of its batches.
    #[pgls_test_utils::db_test]
    async fn the_server_recognises_every_batch_of_a_load(test_db: PgPool) {
        let mut texts: Vec<_> = super::LOAD_BATCHES.map(|batch| batch[0].sql).to_vec();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), super::LOAD_BATCHES.len());
        for text in texts {
            assert!(text.is_char_boundary(super::QUERY_PREFIX_LEN), "{text}");
            assert!(text[..super::QUERY_PREFIX_LEN].is_ascii(), "{text}");
        }
        assert!(!super::is_computing(&test_db).await.unwrap());
    }

    /// The types of the columns that the snapshot queries return, each with values that Postgres
    /// writes in a special way as text, or that are at the limits of the type.
    const COLUMN_TYPES: [(&str, &[&str]); 11] = [
        ("BOOL", &["true", "false"]),
        // Only `relkind` and `prokind`, which are letters. sqlx can't read a backslash as text.
        ("\"CHAR\"", &["'r'", "'I'", "' '", "''"]),
        ("INT2", &["0", "-1", "-32768", "32767"]),
        ("INT4", &["0", "-1", "-2147483648", "2147483647"]),
        (
            "INT8",
            &[
                "0",
                "-1",
                "-9223372036854775808",
                "9223372036854775807",
                "4294967295",
            ],
        ),
        (
            "NAME",
            &[
                "''",
                "'a b'",
                "'\"Q\",{}'",
                "'NULL'",
                "'\u{e4}\u{4e16}\u{1f418}'",
            ],
        ),
        ("CHAR", &["'r'", "'\u{e4}'", "' '"]),
        (
            "TEXT",
            &[
                "''",
                "' '",
                "'NULL'",
                "E'a\\nb\\r\\t\\\\'",
                "'{\"a\",\\}'",
                "'\u{e4}\u{4e16}\u{1f418}'",
                "repeat('long \"', 100000)",
            ],
        ),
        (
            "TEXT[]",
            &[
                "'{}'",
                "'{\"\"}'",
                "'{a,b}'",
                "array['NULL', 'null', ' ', '', 'a,b', '{}', '\"', E'\\\\', E'\\n', '\u{e4}\u{1f418}']",
            ],
        ),
        (
            "NAME[]",
            &["'{}'", "array['NULL', 'a,b', '\"', E'\\\\', ' ', '\u{e4}']"],
        ),
        (
            "JSONB",
            &[
                "'null'",
                "'[]'",
                r#"'{"a": [null, true, -1.50, 1e30, "\"\\\n\u00e4,{}"], "": {}}'"#,
                "'9223372036854775807'",
            ],
        ),
    ];

    /// The value as the type of the snapshot's fields for a column of the type `name`.
    fn decoded(row: &sqlx::postgres::PgRow, name: &str) -> String {
        fn of<'r, T>(row: &'r sqlx::postgres::PgRow) -> String
        where
            T: sqlx::Decode<'r, Postgres> + sqlx::Type<Postgres> + std::fmt::Debug,
        {
            format!("{:?}", row.try_get_unchecked::<Option<T>, _>(0).unwrap())
        }
        match name {
            "BOOL" => of::<bool>(row),
            "\"CHAR\"" => of::<i8>(row),
            "INT2" => of::<i16>(row),
            "INT4" => of::<i32>(row),
            "INT8" => of::<i64>(row),
            "NAME" | "CHAR" | "TEXT" => of::<String>(row),
            "TEXT[]" | "NAME[]" => of::<Vec<String>>(row),
            "JSONB" => of::<serde_json::Value>(row),
            _ => panic!("no field of the snapshot has the type {name}"),
        }
    }

    /// A batch gets its values as text, a prepared statement as binary. Every value of every type
    /// that a query of the snapshot returns decodes to the same.
    #[pgls_test_utils::db_test]
    async fn text_and_binary_values_decode_to_the_same(test_db: PgPool) {
        let mut connection = test_db.acquire().await.unwrap();
        for query in super::LOAD_BATCHES.into_iter().flatten() {
            let sql = sqlx::SqlStr::from_static(query.sql);
            for column in connection.prepare(sql).await.unwrap().columns() {
                let name = column.type_info().name();
                assert!(
                    COLUMN_TYPES.iter().any(|(covered, _)| *covered == name),
                    "add {name}, the type of {:?}, to COLUMN_TYPES",
                    column.name()
                );
            }
        }
        for (name, values) in COLUMN_TYPES {
            // `char` without a length is `char(1)`, and `"char"` another type.
            let sql_type = if name == "\"CHAR\"" { "\"char\"" } else { name };
            for value in values.iter().chain(&["null"]) {
                let select = format!("select ({value})::{sql_type}");
                let binary = sqlx::query(AssertSqlSafe(select.clone()))
                    .fetch_one(&mut *connection)
                    .await
                    .unwrap();
                let text = sqlx::raw_sql(AssertSqlSafe(select.clone()))
                    .fetch_one(&mut *connection)
                    .await
                    .unwrap();
                assert_eq!(binary.column(0).type_info().name(), name);
                assert_eq!(decoded(&text, name), decoded(&binary, name), "{select}");
            }
        }
    }

    /// A migration that commits while the mark is taken, here as it waits for a lock, is in the mark and
    /// also in the snapshot: the queries on the other connections wait for the mark.
    #[pgls_test_utils::db_test]
    async fn the_queries_of_a_load_start_after_its_mark(test_db: PgPool) {
        let name = unique_name(&test_db);
        let pool = client(options(&test_db), &name);
        let locked = lock(&test_db, "pg_policy").await;
        let load = Snapshot::load_marked(&pool, None, LOAD_TIMEOUT);
        let migrate = async {
            wait_for_connections(&test_db, &name, LOAD_CONNECTIONS_MAX.into()).await;
            // Time for queries that wouldn't wait.
            tokio::time::sleep(Duration::from_millis(300)).await;
            test_db.execute("create schema migrated").await.unwrap();
            locked.commit().await.unwrap();
        };
        let (loaded, ()) = join(load, migrate).await;
        let (snapshot, mark) = loaded.unwrap();
        let mut connection = test_db.acquire().await.unwrap();
        let compared = mark.unwrap().compare(&mut connection).await.unwrap();
        let has_schema = snapshot.schemas.iter().any(|s| s.name == "migrated");
        // Tests on other databases may change the roles, which all databases share.
        assert!(
            has_schema || matches!(compared, CatalogComparison::Changed(_)),
            "the mark hides the migration"
        );
        assert!(has_schema);
        pool.close().await;
    }

    /// A batch gets its values as text, a prepared statement as binary: both decode to the same,
    /// also names, comments and labels that Postgres quotes in the text of an array.
    #[pgls_test_utils::db_test]
    async fn a_batch_loads_what_its_queries_load(test_db: PgPool) {
        test_db
            .execute(
                r#"
                create schema "a,b";
                comment on schema "a,b" is E'line\n"quoted", {braced} \\ back\\slash \u00e4';
                grant usage on schema "a,b" to public, test_login;
                create type "a,b"."NULL" as enum ('NULL', '', 'a,b', '"q"', '{}', E'\\');
                create type "a,b".empty as ();
                create table "a,b"."T" (
                    id int8 generated always as identity primary key,
                    "NULL" "a,b"."NULL"[] default '{NULL,"NULL"}',
                    " " varchar(7) default '',
                    "a""b" text generated always as ('x') stored,
                    "c\d" numeric(5, 2)
                ) partition by range (id);
                create table "a,b".part partition of "a,b"."T" for values from (minvalue) to (0);
                create index on "a,b"."T" ("NULL", " ", "a""b") include ("c\d");
                create function "a,b".f("x,y" int default 1, variadic "NULL" text[] default '{}')
                    returns table ("o,1" int, o2 text) language sql as $$select 1, E'\n{}'$$;
                create function "a,b".t() returns trigger language plpgsql as $$begin return null; end$$;
                create trigger "t,1" after update on "a,b"."T" referencing old table as "NULL"
                    new table as "n,w" for each statement execute function "a,b".t();
                alter table "a,b"."T" enable row level security;
                create policy "p,1" on "a,b"."T" to test_login, test_nologin using (true);
                create policy p2 on "a,b"."T" for select using (true);
                comment on table "a,b"."T" is '';
                comment on column "a,b"."T"." " is 'NULL';
                "#,
            )
            .await
            .unwrap();
        let mut connection = test_db.acquire().await.unwrap();
        let received = std::sync::atomic::AtomicU64::new(0);
        let (mut batched, mut single) = (Snapshot::default(), Snapshot::default());
        for batch in super::LOAD_BATCHES {
            let stores = super::load_batch(&mut connection, batch, false, &received).await;
            for store in stores.unwrap().stores {
                store(&mut batched).unwrap();
            }
            for query in batch {
                let store = (query.load)(&mut super::Rows::of(&mut connection)).await;
                store.unwrap()(&mut single).unwrap();
            }
        }
        assert_eq!(batched.policies.len(), 2);
        // All databases share the roles too, which other tests create, named like their databases.
        let is_of_a_test = |role: &String| role.starts_with("_sqlx_test_");
        for roles in [&mut batched.roles, &mut single.roles] {
            roles.retain(|role| !is_of_a_test(&role.name));
            for role in roles {
                role.has_member.retain(|member| !is_of_a_test(member));
            }
        }
        // All databases share `pg_database`, whose rows other tests change meanwhile.
        for table in batched.tables.iter_mut().chain(&mut single.tables) {
            (table.live_rows_estimate, table.dead_rows_estimate) = (0, 0);
        }
        let (batched, single) = (
            serde_json::to_value(&batched).unwrap(),
            serde_json::to_value(&single).unwrap(),
        );
        for (field, single) in single.as_object().unwrap() {
            // How many connections the server has changes meanwhile.
            if field != "version" {
                assert_eq!(batched[field], *single, "{field}");
            }
        }
        assert_eq!(
            batched["version"]["version_num"],
            single["version"]["version_num"]
        );
    }

    #[pgls_test_utils::db_test]
    async fn a_missing_permission_fails_the_load(test_db: PgPool) {
        // The revoke only affects the test's own database.
        test_db
            .execute("revoke select on pg_catalog.pg_proc from public")
            .await
            .unwrap();
        let name = unique_name(&test_db);
        let pool = client(options(&test_db).options([("role", "test_login")]), &name);

        // The other queries don't delay the error: one of them waits for the lock.
        let locked = lock(&test_db, "pg_policy").await;
        let error = tokio::time::timeout(LOAD_TIMEOUT, Snapshot::load(&pool))
            .await
            .expect("the load waited for its other queries")
            .unwrap_err();
        let code = error.as_database_error().and_then(|error| error.code());
        assert_eq!(code.as_deref(), Some("42501"), "{error}");

        locked.commit().await.unwrap();
        wait_for_connections(&test_db, &name, 0).await;
        pool.close().await;
    }

    /// The load fails, or goes on without a connection that was still logging in, but it always ends.
    #[pgls_test_utils::db_test]
    async fn a_load_ends_whenever_connections_are_killed(test_db: PgPool) {
        let name = unique_name(&test_db);
        // A load of an empty database takes about 60 ms.
        for delay in (0..60).step_by(4).map(Duration::from_millis) {
            let pool = client(options(&test_db), &name);
            let kill = async {
                tokio::time::sleep(delay).await;
                sqlx::query(
                    "select pg_terminate_backend(pid) from pg_stat_activity
                    where application_name = $1",
                )
                .bind(&name)
                .execute(&test_db)
                .await
                .unwrap();
            };
            let load = Snapshot::load_marked(&pool, None, LOAD_TIMEOUT);
            let (loaded, ()) = join(tokio::time::timeout(LOAD_TIMEOUT / 2, load), kill).await;
            assert!(loaded.is_ok(), "the load hangs after a kill at {delay:?}");
            pool.close().await;
        }
    }

    #[pgls_test_utils::db_test]
    async fn a_killed_connection_fails_the_load(test_db: PgPool) {
        let name = unique_name(&test_db);
        let pool = client(options(&test_db), &name);

        // The query for the policies waits for the lock, and with it the load.
        let locked = lock(&test_db, "pg_policy").await;
        // Until the load ends: a query that waits for a lock shows no wait for a moment whenever it
        // looks again, so a single look can miss it.
        let kill = async {
            loop {
                sqlx::query(
                    "select pg_terminate_backend(pid) from pg_stat_activity
                    where application_name = $1 and wait_event_type = 'Lock'",
                )
                .bind(&name)
                .execute(&test_db)
                .await
                .unwrap();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            loaded = tokio::time::timeout(LOAD_TIMEOUT, Snapshot::load(&pool)) => {
                loaded.expect("the load hangs").unwrap_err();
            }
            () = kill => {}
        }
        locked.commit().await.unwrap();

        // The next load opens new connections.
        Snapshot::load(&pool).await.unwrap();
        pool.close().await;
    }
}
