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

/// The queries of a snapshot, in the order in which they start.
const LOAD_QUERIES: [LoadQuery; 14] = [
    store_in!(schemas, Schema),
    store_in!(tables, Table),
    store_in!(functions, Function),
    store_in!(types, PostgresType),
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
    /// The mark of the load, see [`Marking::Take`].
    Marked(LoadConnection, Option<CatalogMark>),
    /// The server that the connection is on, see [`CatalogMark::if_on_one_server`].
    Pointed(LoadConnection, CatalogMark),
    Queried(LoadConnection, Result<Store, sqlx::Error>),
}

/// How a load gets its [`CatalogMark`].
pub(super) enum Marking {
    None,
    /// The connection that opens first starts with it.
    Take,
    /// The look before the load took it.
    Since(CatalogMark),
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

/// Reads the state of the catalogs at the start of the load. If that fails, the load goes on without
/// it, see [`CatalogMark::after_error`]; if it failed because the connection died, the next query on
/// it fails the load.
async fn mark(mut connection: LoadConnection) -> Step {
    let mark = CatalogMark::take_at_load(&mut connection.connection)
        .await
        .inspect_err(|error| {
            tracing::debug!("Loading the snapshot without its mark: {error}");
        })
        .map_or_else(|error| CatalogMark::after_error(&error), Some);
    Step::Marked(connection, mark)
}

/// Reads which server the connection is on. If that fails, the mark of the load isn't kept.
async fn point(mut connection: LoadConnection) -> Step {
    let point = CatalogMark::point(&mut connection.connection)
        .await
        .inspect_err(|error| tracing::debug!("Loading from an unknown server: {error}"))
        .unwrap_or_default();
    Step::Pointed(connection, point)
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
/// With [`Marking::Take`], the connection that opens first starts with the [`CatalogMark`]. The
/// queries on the others don't wait for it, but still read the catalogs after it: they are sent
/// later, and take a round trip to prepare before they run. The others start with a round trip for
/// the server that they are on, as all of them do with [`Marking::Since`].
pub(super) async fn load(
    pool: &PgPool,
    marking: Marking,
) -> Result<(Snapshot, Option<CatalogMark>), sqlx::Error> {
    let workers_max = LOAD_CONNECTIONS_MAX.min(pool.options().get_max_connections());
    let mut steps: FuturesUnordered<BoxFuture<'_, Step>> = FuturesUnordered::new();
    for _ in 0..workers_max {
        steps.push(Box::pin(connect(pool)));
    }

    let mut queue = LOAD_QUERIES.into_iter();
    let mut running = 0_usize;
    let mut snapshot = Snapshot::default();
    let mut connect_error = None;
    let mut to_mark = matches!(marking, Marking::Take);
    let mut points = Vec::new();
    let (with_points, mut taken_mark) = match marking {
        Marking::None => (false, None),
        Marking::Take => (true, None),
        Marking::Since(mark) => (true, Some(mark)),
    };
    while let Some(step) = steps.next().await {
        let connection = match step {
            Step::Connected(Ok(connection)) if to_mark => {
                to_mark = false;
                running += 1;
                steps.push(Box::pin(mark(connection)));
                continue;
            }
            Step::Connected(Ok(connection)) if with_points => {
                running += 1;
                steps.push(Box::pin(point(connection)));
                continue;
            }
            Step::Connected(Ok(connection)) => connection,
            Step::Pointed(connection, point) => {
                points.push(point);
                running -= 1;
                connection
            }
            Step::Marked(connection, mark) => {
                taken_mark = mark;
                running -= 1;
                connection
            }
            Step::Connected(Err(error)) => {
                tracing::debug!("Loading the snapshot with a connection less: {error}");
                connect_error.get_or_insert(error);
                continue;
            }
            Step::Queried(connection, result) => {
                result?(&mut snapshot);
                running -= 1;
                connection
            }
        };
        if let Some(query) = queue.next() {
            running += 1;
            steps.push(Box::pin(run(connection, query)));
        } else if running == 0 {
            // The workers that still wait for a connection aren't needed anymore.
            drop(steps);
            connection.keep().await;
            snapshot.typing_metadata = true;
            let mark = taken_mark.map(|mark| mark.if_on_one_server(&points));
            return Ok((snapshot, mark));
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
