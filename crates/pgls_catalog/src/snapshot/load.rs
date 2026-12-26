//! Loads a [`Snapshot`] over a few connections that take its queries from one queue.

use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt};
use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, PgPool, Postgres};

use super::changes::CatalogMark;
use super::{
    Column, Extension, Function, Index, Policy, PostgresCast, PostgresOperator, PostgresType, Role,
    Schema, Sequence, Snapshot, SnapshotItem, Table, Trigger, Version,
};

/// The most connections that [`Snapshot::load`] uses at once. Small hosted databases allow 15 to
/// 25 connections, which the load shares with the application and other editors, so it can't have
/// one for each of its queries. Four finish the queries in a few rounds, and opening a connection
/// takes about as many round trips as two queries, so more of them gain little.
pub const LOAD_CONNECTIONS_MAX: u32 = 4;

/// Puts the result of a query into the snapshot.
type Store = Box<dyn FnOnce(&mut Snapshot) + Send>;

/// Runs a query of the snapshot. Boxing the future pins down the lifetime of the borrowed
/// connection, which the compiler otherwise can't prove to be `Send`.
type LoadQuery = fn(&mut PgConnection) -> BoxFuture<'_, Result<Store, sqlx::Error>>;

macro_rules! store_in {
    ($field:ident, $item:ty) => {
        |connection| {
            Box::pin(async move {
                let items = <$item>::load(connection).await?;
                Ok(Box::new(move |snapshot: &mut Snapshot| snapshot.$field = items) as Store)
            })
        }
    };
}

/// The queries of a snapshot, in the order in which they start. The first [`UNMARKED_QUERIES`] read
/// no catalog, so they don't have to wait for the mark.
const LOAD_QUERIES: [LoadQuery; 14] = [
    |connection| {
        Box::pin(async move {
            let versions = Version::load(connection).await?;
            let version = versions
                .into_iter()
                .next()
                .ok_or(sqlx::Error::RowNotFound)?;
            Ok(Box::new(move |snapshot: &mut Snapshot| snapshot.version = version) as Store)
        })
    },
    store_in!(schemas, Schema),
    store_in!(tables, Table),
    store_in!(functions, Function),
    store_in!(types, PostgresType),
    store_in!(columns, Column),
    store_in!(policies, Policy),
    store_in!(triggers, Trigger),
    store_in!(roles, Role),
    store_in!(extensions, Extension),
    store_in!(indexes, Index),
    store_in!(sequences, Sequence),
    store_in!(casts, PostgresCast),
    store_in!(operators, PostgresOperator),
];

/// How many of the [`LOAD_QUERIES`] can start before the [`CatalogMark`] is taken.
const UNMARKED_QUERIES: usize = 1;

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
    Marked(LoadConnection, Option<CatalogMark>),
    Queried(LoadConnection, Result<Store, sqlx::Error>),
}

/// Whether the load took its [`CatalogMark`].
enum Marking {
    /// The next connection takes it.
    Next,
    Running,
    /// `None` without one.
    Done(Option<CatalogMark>),
}

async fn connect(pool: &PgPool) -> Step {
    Step::Connected(pool.acquire().await.map(|connection| LoadConnection {
        connection,
        keep: false,
    }))
}

async fn run(mut connection: LoadConnection, query: LoadQuery) -> Step {
    let result = query(&mut connection.connection).await;
    Step::Queried(connection, result)
}

/// Reads the state of the catalogs before the load. If that fails, the load goes on without it; if
/// it failed because the connection died, the next query on it fails the load.
async fn mark(mut connection: LoadConnection) -> Step {
    let mark = CatalogMark::take(&mut connection.connection)
        .await
        .inspect_err(|error| {
            tracing::debug!("Loading the snapshot without a way to notice changes: {error}");
        })
        .ok();
    Step::Marked(connection, mark)
}

/// Loads the snapshot with up to [`LOAD_CONNECTIONS_MAX`] workers, fewer if the pool is smaller.
///
/// Each worker holds a connection of the pool and runs one query after the other on it, because
/// sqlx tests a connection with a round trip whenever it returns to the pool and leaves it. When
/// no query is left, the workers close their connections, so that others can use the slots, e.g.
/// the next in line at a session pooler. Only the last one leaves its connection to the pool.
///
/// A connection that can't be opened fails the load only if no other can: the rest runs all the
/// queries. A query that fails, also because its connection died, fails the load at once.
///
/// If `with_mark`, the first connection takes the [`CatalogMark`], and the queries that read
/// a catalog start after it, so that they see every change that the mark has: one round trip, and
/// what [`CatalogMark::take`] takes.
pub(super) async fn load(
    pool: &PgPool,
    with_mark: bool,
) -> Result<(Snapshot, Option<CatalogMark>), sqlx::Error> {
    let workers_max = LOAD_CONNECTIONS_MAX.min(pool.options().get_max_connections());
    let mut steps: FuturesUnordered<BoxFuture<'_, Step>> = FuturesUnordered::new();
    for _ in 0..workers_max {
        steps.push(Box::pin(connect(pool)));
    }

    let mut queue = LOAD_QUERIES.into_iter().enumerate().peekable();
    let mut running = 0_usize;
    let mut snapshot = Snapshot::default();
    let mut connect_error = None;
    let mut marking = if with_mark {
        Marking::Next
    } else {
        Marking::Done(None)
    };
    // The connections with nothing to do, which only wait for the mark.
    let mut free = Vec::new();
    while let Some(step) = steps.next().await {
        match step {
            Step::Connected(Ok(connection)) => free.push(connection),
            Step::Connected(Err(error)) => {
                tracing::debug!("Loading the snapshot with a connection less: {error}");
                connect_error.get_or_insert(error);
            }
            Step::Marked(connection, mark) => {
                marking = Marking::Done(mark);
                free.push(connection);
            }
            Step::Queried(connection, result) => {
                result?(&mut snapshot);
                running -= 1;
                free.push(connection);
            }
        }
        while let Some(connection) = free.pop() {
            if matches!(marking, Marking::Next) {
                marking = Marking::Running;
                steps.push(Box::pin(mark(connection)));
                continue;
            }
            let may_start = |query: &(usize, LoadQuery)| {
                matches!(marking, Marking::Done(_)) || query.0 < UNMARKED_QUERIES
            };
            if let Some((_, query)) = queue.next_if(may_start) {
                running += 1;
                steps.push(Box::pin(run(connection, query)));
            } else if queue.peek().is_some() {
                free.push(connection);
                break;
            } else if running == 0 {
                // The workers that still wait for a connection aren't needed anymore.
                drop(steps);
                connection.keep().await;
                snapshot.typing_metadata = true;
                let mark = match marking {
                    Marking::Done(mark) => mark,
                    Marking::Next | Marking::Running => None,
                };
                return Ok((snapshot, mark));
            }
        }
    }
    // Every worker failed to connect: one that connects goes on until the queue is empty.
    Err(connect_error.unwrap_or(sqlx::Error::PoolTimedOut))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::future::{join, join3};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sqlx::{AssertSqlSafe, Executor, PgPool, Postgres, Transaction};

    use super::{LOAD_CONNECTIONS_MAX, Snapshot};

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

    #[pgls_test_utils::db_test]
    async fn a_killed_connection_fails_the_load(test_db: PgPool) {
        let name = unique_name(&test_db);
        let pool = client(options(&test_db), &name);

        // The query for the policies waits for the lock, and with it the load.
        let mut locked = lock(&test_db, "pg_policy").await;
        let kill = async {
            let mut checks = 0;
            while connections(&mut *locked, &name).await.1 == 0 {
                checks += 1;
                assert!(checks < CHECKS_MAX, "no query waits for the lock");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            sqlx::query(
                "select pg_terminate_backend(pid) from pg_stat_get_activity(null)
                where application_name = $1 and wait_event_type = 'Lock'",
            )
            .bind(&name)
            .execute(&mut *locked)
            .await
            .unwrap();
        };
        let load = tokio::time::timeout(LOAD_TIMEOUT, Snapshot::load(&pool));
        let (loaded, ()) = join(load, kill).await;
        loaded.expect("the load hangs").unwrap_err();
        locked.commit().await.unwrap();

        // The next load opens new connections.
        Snapshot::load(&pool).await.unwrap();
        pool.close().await;
    }
}
