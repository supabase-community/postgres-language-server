//! Tells whether the schema of the database changed since a [`Snapshot`] was loaded, without
//! loading it again.
//!
//! A [`CatalogMark`] has three things from before the load. The first is which server and database
//! it is of, see below. The second is Postgres' own snapshot, i.e. which transactions have finished:
//! as long as both are the same, nothing was committed since, and reading them takes 0.1 ms. The
//! third is a fingerprint of the catalogs that the snapshot's queries
//! read, which tells the changes of the schema from all other writes. It reads those catalogs, in
//! 4 ms with 100 tables and 40 ms with 5,000, so a check only takes it after a commit.
//!
//! Both are exact as soon as a transaction has committed. The statistics of the catalogs
//! (`n_tup_ins` and the like) are cheaper than the fingerprint, but Postgres 15 to 18 show the
//! changes of a session that stays open only after ten seconds (`PGSTAT_IDLE_INTERVAL`), count
//! those that were rolled back, and don't show those that a standby replays.
//!
//! Transaction numbers and `xmin` only mean something within one database of one server: a container
//! that is created again with an edited init script has the same ones for another schema. So a mark
//! of another server, by when it started, or of another database, by its oid, always counts as
//! changed, and a restart costs a load. Every role may read the start by default. The
//! `system_identifier` of `pg_control_system()` would tell a restart from another server, but not a
//! standby that took over, or a server recovered to an earlier point in time, whose transactions
//! can have the numbers of others that were lost. Within a database, numbers only grow, so rows that
//! replace as many others always have a larger sum of `xmin`.
//!
//! A pooler can spread the connections over a primary and its replicas, which have started at
//! different times. A replica that lags still has the old schema, so every connection of a load says
//! which server it is on, and a mark is only kept if all are on its server. Otherwise the state that
//! the snapshot is from isn't known ([`CatalogMark::is_known`]), and the next look loads it again.

use std::cmp::Ordering;

use sqlx::{PgConnection, Row};

use super::Snapshot;

/// The first two columns of `queries/changes.sql`: the server and database, and which transactions
/// have finished, `null` on a standby.
macro_rules! point {
    () => {
        "select concat(extract(epoch from pg_catalog.pg_postmaster_start_time()), ' ', \
         (select oid from pg_catalog.pg_database where datname = pg_catalog.current_database())) \
         as server, \
         case when not pg_catalog.pg_is_in_recovery() \
         then pg_catalog.pg_current_snapshot()::text end as transactions"
    };
}

const POINT: &str = point!();

const CHANGES: &str = include_str!("queries/changes.sql");

/// The state of the catalogs at one point, see the [module](self).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogMark {
    /// When the server started, and the oid of the database. Empty if the mark isn't known.
    server: String,
    transactions: Option<String>,
    /// `None` if it isn't known for the point of `transactions`.
    fingerprint: Option<String>,
}

/// What [`CatalogMark::compare`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogComparison {
    /// The schema is the same, with the mark for it now.
    Same(CatalogMark),
    /// The schema changed, or may have as the fingerprint isn't known. A snapshot whose load
    /// starts now has at least the changes up to this mark.
    Changed(CatalogMark),
}

// With the simple query protocol: a round trip each, and nothing prepared that a pooler could lose.
impl CatalogMark {
    /// A mark of a simulated database.
    #[doc(hidden)]
    pub fn simulated(server: usize, transactions: usize, fingerprint: usize) -> Self {
        Self {
            server: server.to_string(),
            transactions: Some(transactions.to_string()),
            fingerprint: Some(fingerprint.to_string()),
        }
    }

    /// Whether it tells the state that a snapshot is from. The default doesn't: every
    /// [`Self::compare`] with it finds a change.
    pub fn is_known(&self) -> bool {
        !self.server.is_empty()
    }

    /// The mark of a load whose connections were at `points`: not known unless all of them are on
    /// the server of the mark.
    pub fn if_on_one_server(self, points: &[Self]) -> Self {
        if !self.is_known() || points.iter().all(|point| point.server == self.server) {
            self
        } else {
            tracing::debug!(
                "The snapshot is from several servers, so the next look loads it again"
            );
            Self::default()
        }
    }

    /// The mark of a load whose own mark failed with `error`: `None`, so that nothing looks for
    /// changes, if the role may not read it or the server doesn't have what it reads. Anything else,
    /// e.g. a timeout, can be over at the next look.
    pub(super) fn after_error(error: &sqlx::Error) -> Option<Self> {
        let code = error.as_database_error().and_then(|error| error.code());
        // "Syntax Error or Access Rule Violation" and "Feature Not Supported".
        let is_permanent = code.is_some_and(|code| code.starts_with("42") || code == "0A000");
        (!is_permanent).then(Self::default)
    }

    /// Whether nothing was committed from the mark to `now`, whose fingerprint doesn't matter.
    fn is_same_point(&self, now: &Self) -> bool {
        self.server == now.server
            && self.transactions.is_some()
            && self.transactions == now.transactions
    }

    /// What changed from the mark to `now`.
    pub fn compare_with(&self, now: Self) -> CatalogComparison {
        let is_same_schema = self.server == now.server && self.fingerprint == now.fingerprint;
        if self.is_same_point(&now) || is_same_schema {
            CatalogComparison::Same(now)
        } else {
            CatalogComparison::Changed(now)
        }
    }

    /// Reads the server and which transactions have finished, without the fingerprint.
    pub(super) async fn point(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let row = sqlx::raw_sql(POINT).fetch_one(connection).await?;
        Ok(Self {
            server: row.try_get("server")?,
            transactions: row.try_get("transactions")?,
            fingerprint: None,
        })
    }

    /// Reads the state of the catalogs now.
    async fn take(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let row = sqlx::raw_sql(CHANGES).fetch_one(connection).await?;
        Ok(Self {
            server: row.try_get("server")?,
            transactions: row.try_get("transactions")?,
            fingerprint: row.try_get("fingerprint")?,
        })
    }

    /// Like [`Self::take`], for a load that doesn't wait for it: its queries may start while the
    /// fingerprint is taken. The transactions are read first, which takes 0.1 ms. The fingerprint
    /// is only kept if no other transaction finished until it was taken, so that it is the one of
    /// that point too. On a server that is busy at that moment, or a standby, it isn't known, and
    /// the first [`Self::compare`] finds a change.
    pub(super) async fn take_at_load(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let rows = sqlx::raw_sql(concat!(point!(), ";", include_str!("queries/changes.sql")))
            .fetch_all(connection)
            .await?;
        let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
            return Err(sqlx::Error::RowNotFound);
        };
        let server = first.try_get("server")?;
        let transactions: Option<String> = first.try_get("transactions")?;
        let is_same = transactions.is_some() && transactions == last.try_get("transactions")?;
        let fingerprint: String = last.try_get("fingerprint")?;
        Ok(Self {
            server,
            transactions,
            fingerprint: is_same.then_some(fingerprint),
        })
    }

    /// Compares the schema now with the one of the mark.
    pub async fn compare(
        &self,
        connection: &mut PgConnection,
    ) -> Result<CatalogComparison, sqlx::Error> {
        if self.transactions.is_some() {
            let now = Self::point(&mut *connection).await?;
            if self.is_same_point(&now) {
                return Ok(CatalogComparison::Same(self.clone()));
            }
        }
        Ok(self.compare_with(Self::take(connection).await?))
    }
}

impl Snapshot {
    /// Whether `other` has the same schema: the same objects in any order, apart from those of
    /// temporary tables, which other sessions create and drop all the time. The estimates of rows
    /// and connections may differ. O(n log n) in the objects.
    pub fn has_same_schema(&self, other: &Self) -> bool {
        // Listing every field makes a new one an error here.
        let Self {
            schemas,
            tables,
            functions,
            types,
            version,
            columns,
            policies,
            extensions,
            triggers,
            roles,
            indexes,
            sequences,
            casts,
            operators,
            typing_metadata,
            revision: _,
        } = self;
        let tables_without_estimates = |tables: &[super::Table]| -> Vec<super::Table> {
            let without_estimates = |table: &super::Table| super::Table {
                live_rows_estimate: 0,
                dead_rows_estimate: 0,
                ..table.clone()
            };
            tables.iter().map(without_estimates).collect()
        };
        let version_without_estimates = |version: &super::Version| super::Version {
            active_connections: None,
            // Not set until the connection has run PL/pgSQL, which then has the default.
            plpgsql_variable_conflict: (version.plpgsql_variable_conflict.clone())
                .filter(|conflict| conflict != "error"),
            ..version.clone()
        };
        *typing_metadata == other.typing_metadata
            && version_without_estimates(version) == version_without_estimates(&other.version)
            && same_items(schemas, &other.schemas, |s| &s.name, |a, b| a.id.cmp(&b.id))
            && same_items(
                &tables_without_estimates(tables),
                &tables_without_estimates(&other.tables),
                |t| &t.schema,
                |a, b| a.id.cmp(&b.id),
            )
            && same_items(
                columns,
                &other.columns,
                |c| &c.schema_name,
                |a, b| (a.table_oid, a.number).cmp(&(b.table_oid, b.number)),
            )
            && same_items(types, &other.types, |t| &t.schema, |a, b| a.id.cmp(&b.id))
            && same_items(
                functions,
                &other.functions,
                |f| &f.schema,
                |a, b| a.id.cmp(&b.id),
            )
            && same_items(
                indexes,
                &other.indexes,
                |i| &i.schema,
                |a, b| a.id.cmp(&b.id),
            )
            && same_items(
                sequences,
                &other.sequences,
                |s| &s.schema,
                |a, b| a.id.cmp(&b.id),
            )
            && same_items(
                policies,
                &other.policies,
                |p| &p.schema_name,
                |a, b| {
                    (&a.schema_name, &a.table_name, &a.name).cmp(&(
                        &b.schema_name,
                        &b.table_name,
                        &b.name,
                    ))
                },
            )
            && same_items(
                triggers,
                &other.triggers,
                |t| &t.table_schema,
                |a, b| {
                    (&a.table_schema, &a.table_name, &a.name).cmp(&(
                        &b.table_schema,
                        &b.table_name,
                        &b.name,
                    ))
                },
            )
            && same_items(
                extensions,
                &other.extensions,
                |_| "",
                |a, b| a.name.cmp(&b.name),
            )
            && same_items(roles, &other.roles, |_| "", |a, b| a.name.cmp(&b.name))
            && same_items(
                casts,
                &other.casts,
                |_| "",
                |a, b| (a.source, a.target).cmp(&(b.source, b.target)),
            )
            && same_items(
                operators,
                &other.operators,
                |_| "",
                |a, b| a.oid.cmp(&b.oid),
            )
    }
}

/// Whether `a` and `b` have the same items once sorted by `order`, without those whose `schema` is
/// that of a session's temporary tables.
fn same_items<T: PartialEq>(
    a: &[T],
    b: &[T],
    schema: impl Fn(&T) -> &str,
    order: impl Fn(&T, &T) -> Ordering,
) -> bool {
    fn sorted<'a, T>(
        items: &'a [T],
        schema: &impl Fn(&T) -> &str,
        order: &impl Fn(&T, &T) -> Ordering,
    ) -> Vec<&'a T> {
        let is_temporary = |item: &T| {
            let schema = schema(item);
            schema.starts_with("pg_temp_") || schema.starts_with("pg_toast_temp_")
        };
        let mut items: Vec<&T> = items.iter().filter(|item| !is_temporary(item)).collect();
        items.sort_by(|x, y| order(x, y));
        items
    }
    sorted(a, &schema, &order) == sorted(b, &schema, &order)
}

#[cfg(test)]
mod tests {
    use sqlx::postgres::PgPoolOptions;
    use sqlx::{AssertSqlSafe, Connection, Executor, PgPool};

    use super::*;

    const SETUP: &str = "
        create table a (id int primary key, b text, c varchar(10));
        create table p (id int) partition by range (id);
        create table p1 (id int);
        create table mandatory (b int);
        create view v as select 1 as x;
        create materialized view mv as select id from a;
        create unique index on mv (id);
        create type mood as enum ('a');
        create type pair as (x int);
        create domain d as int;
        create sequence s;
        create schema other;
        create function tf() returns trigger language plpgsql as 'begin return new; end';
        insert into a select i from generate_series(1, 50) i;
    ";

    /// Statements that change the snapshot. `{role}` is a role of the test.
    const CHANGES: &[&str] = &[
        "create table n (id int)",
        "alter table a add e int",
        "alter table a rename e to f",
        "alter table a alter f type bigint",
        "alter table a alter c type varchar(20)",
        "alter table a alter f set default 3",
        "alter table a alter f set default 4",
        "alter table a alter c set default 'x'",
        "alter table a drop f",
        "alter table mandatory alter b set not null",
        "alter table a add g int generated always as (id + 1) stored",
        "alter table n set schema other",
        "drop table other.n",
        "alter table a enable row level security",
        "alter table a replica identity full",
        "alter table p attach partition p1 for values from (1) to (2)",
        "alter table p detach partition p1",
        "create type other_mood as enum ('x')",
        "alter type mood add value 'b'",
        "alter type mood rename value 'b' to 'c'",
        "alter type pair add attribute y int",
        "alter domain d set default 1",
        "create function f() returns int language sql as 'select 1'",
        "create or replace function f() returns int language sql as 'select 2'",
        "alter function f() stable",
        "drop function f()",
        "create policy po on a using (true)",
        "alter policy po on a rename to pq",
        "drop policy pq on a",
        "create trigger t before insert on a for each row execute function tf()",
        "alter trigger t on a rename to u",
        "drop trigger u on a",
        "create index i on a (b)",
        "alter index i rename to j",
        "drop index j",
        "alter table a add constraint uq unique (b)",
        "alter table a drop constraint uq",
        "comment on table a is 'x'",
        "comment on table a is 'y'",
        "comment on column a.b is 'x'",
        "create role \"{role}\"",
        "comment on role \"{role}\" is 'x'",
        "alter role \"{role}\" createdb",
        "grant pg_monitor to \"{role}\"",
        "revoke pg_monitor from \"{role}\"",
        "grant select on a to \"{role}\"",
        "grant select (b) on a to \"{role}\"",
        "grant usage on schema other to \"{role}\"",
        "drop owned by \"{role}\"",
        "drop role \"{role}\"",
        "create extension hstore",
        "drop extension hstore",
        "create cast (pair as text) with inout",
        "create operator === (leftarg = int, rightarg = int, procedure = int4eq)",
        "create or replace view v as select 1 as x, 2 as y",
        "alter sequence s rename to s2",
        "alter schema other rename to other2",
        "drop table a cascade",
    ];

    /// Statements that write to the database, most of them also to its catalogs, but don't change
    /// the snapshot.
    const OTHER_WRITES: &[&str] = &[
        "insert into a (id, b) values (1000, 'x')",
        "update a set b = 'y'",
        "select nextval('s')",
        "truncate p1",
        "refresh materialized view mv",
        "refresh materialized view concurrently mv",
        "analyze",
        "vacuum a",
        "vacuum full a",
        "vacuum full pg_attribute",
        "reindex table a",
        "alter table a set (fillfactor = 90)",
        "drop table if exists temp",
        "create temporary table if not exists temp (id serial primary key, b text default 'x')",
        "comment on table temp is 'x'",
        "create or replace trigger t before insert on temp for each row execute function tf()",
    ];

    /// The mark for the same schema now, or `None` if it changed.
    async fn renew(mark: &CatalogMark, connection: &mut PgConnection) -> Option<CatalogMark> {
        match mark.compare(connection).await.unwrap() {
            CatalogComparison::Same(mark) => Some(mark),
            CatalogComparison::Changed(_) => None,
        }
    }

    async fn execute(db: impl Executor<'_, Database = sqlx::Postgres>, sql: &str) {
        db.execute(AssertSqlSafe(sql.to_string())).await.unwrap();
    }

    #[pgls_test_utils::db_test]
    async fn every_change_of_the_schema_is_noticed_at_once(test_db: PgPool) {
        execute(&test_db, SETUP).await;
        let role = test_db
            .connect_options()
            .get_database()
            .unwrap()
            .to_string();
        execute(&test_db, &format!("drop role if exists \"{role}\"")).await;
        let mut connection = test_db.acquire().await.unwrap();
        // Stays open, which delays what the statistics show.
        let mut other = test_db.acquire().await.unwrap();
        let mut mark = CatalogMark::take(&mut connection).await.unwrap();
        for change in CHANGES {
            execute(&mut *other, &change.replace("{role}", &role)).await;
            assert_eq!(renew(&mark, &mut connection).await, None, "{change}");
            mark = CatalogMark::take(&mut connection).await.unwrap();
        }
    }

    #[pgls_test_utils::db_test]
    async fn other_writes_are_not_changes(test_db: PgPool) {
        execute(&test_db, SETUP).await;
        let mut connection = test_db.acquire().await.unwrap();
        let mut other = test_db.acquire().await.unwrap();
        let rolled_back = "begin; create table n (id int); rollback";
        for write in OTHER_WRITES.iter().chain([&rolled_back]) {
            // Tests on other databases of the server change its roles, which all of them share.
            let mut attempts = 0;
            loop {
                let mark = CatalogMark::take(&mut connection).await.unwrap();
                execute(&mut *other, write).await;
                if renew(&mark, &mut connection).await.is_some() {
                    break;
                }
                attempts += 1;
                assert!(attempts < 10, "{write}");
            }
        }
    }

    /// A server with other contents can have the same transaction numbers and `xmin`: a container that
    /// is created again with an edited init script. A template copies them within a server.
    #[pgls_test_utils::db_test]
    async fn another_server_or_database_is_a_change(test_db: PgPool) {
        let mut connection = test_db.acquire().await.unwrap();
        let mark = CatalogMark::take(&mut connection).await.unwrap();
        let elsewhere = CatalogMark {
            server: mark.server.replacen(char::is_numeric, "", 1),
            ..mark.clone()
        };
        assert_ne!(elsewhere.server, mark.server);
        assert_eq!(renew(&elsewhere, &mut connection).await, None);
        // The next one is of this server.
        let CatalogComparison::Changed(now) = elsewhere.compare_with(mark.clone()) else {
            panic!("the same as elsewhere");
        };
        assert_eq!(now, mark);

        let mut other = PgConnection::connect_with(
            &(test_db.connect_options().as_ref().clone()).database("postgres"),
        )
        .await
        .unwrap();
        let there = CatalogMark::take(&mut other).await.unwrap();
        let start = |mark: &CatalogMark| mark.server.split(' ').next().unwrap().to_string();
        assert_eq!(start(&there), start(&mark));
        assert_ne!(there.server, mark.server);
    }

    /// A mark taken while a migration is still running doesn't have it, and the commit ends it.
    #[pgls_test_utils::db_test]
    async fn a_commit_after_the_mark_is_noticed(test_db: PgPool) {
        let mut connection = test_db.acquire().await.unwrap();
        let mut transaction = test_db.begin().await.unwrap();
        execute(&mut *transaction, "create table n (id int)").await;
        let during = CatalogMark::take(&mut connection).await.unwrap();
        // A transaction that starts later and finishes earlier.
        execute(&mut *connection, "create temporary table t (id int)").await;
        transaction.commit().await.unwrap();
        assert_eq!(renew(&during, &mut connection).await, None);
    }

    /// The mark of a load on a quiet server knows its fingerprint, and one that another transaction
    /// overtakes doesn't pretend to.
    #[pgls_test_utils::db_test]
    async fn a_change_during_a_load_is_noticed(test_db: PgPool) {
        let options = test_db.connect_options().as_ref().clone();
        let pool = PgPoolOptions::new().connect_lazy_with(options);
        // While tables are created all the time, no load may miss one without the mark saying so.
        for round in 0..20 {
            let create = async {
                for table in 0..20 {
                    let create = format!("create table t_{round}_{table} (id int)");
                    execute(&test_db, &create).await;
                }
            };
            let load = Snapshot::load_with_mark(&pool);
            let ((), loaded) = futures_util::future::join(create, load).await;
            let (snapshot, mark) = loaded.unwrap();
            let mut connection = pool.acquire().await.unwrap();
            let is_same = renew(&mark.unwrap(), &mut connection).await.is_some();
            let tables = snapshot.tables.iter();
            let seen = tables.filter(|table| table.name.starts_with("t_")).count();
            assert!(!is_same || seen == (round + 1) * 20, "{seen} in {round}");
        }

        // Other tests commit on the server as well.
        let mut attempts = 0;
        while Snapshot::load_with_mark(&pool)
            .await
            .unwrap()
            .1
            .is_none_or(|mark| mark.fingerprint.is_none())
        {
            attempts += 1;
            assert!(attempts < 50, "no load has a fingerprint");
        }
    }

    /// A pooler gives the connections of a load different servers, here two databases. The snapshot
    /// may lack what the mark has, so the mark isn't kept. On one server it is.
    #[pgls_test_utils::db_test]
    async fn a_load_from_several_servers_has_no_mark(test_db: PgPool) {
        let options = test_db.connect_options().as_ref().clone();
        let pool = PgPoolOptions::new().connect_lazy_with(options.clone());
        let mut connection = pool.acquire().await.unwrap();
        let mark = CatalogMark::take(&mut connection).await.unwrap();
        connection.return_to_pool().await;
        let (_, kept) = Snapshot::load_since(&pool, mark.clone()).await.unwrap();
        assert_eq!(kept, mark);

        // One connection is left. The others go elsewhere.
        pool.set_connect_options(options.database("postgres"));
        let (snapshot, kept) = Snapshot::load_since(&pool, mark).await.unwrap();
        assert!(!snapshot.schemas.is_empty());
        assert!(!kept.is_known());
        let mut connection = test_db.acquire().await.unwrap();
        let now = CatalogMark::take(&mut connection).await.unwrap();
        assert_eq!(
            kept.compare_with(now.clone()),
            CatalogComparison::Changed(now)
        );
    }

    /// A mark that failed for a reason that passes is taken again at the next look.
    #[pgls_test_utils::db_test]
    async fn a_mark_that_timed_out_is_taken_again(test_db: PgPool) {
        let mut connection = test_db.acquire().await.unwrap();
        execute(&mut *connection, "set statement_timeout = 1").await;
        let mut failed = async |sql: &str| {
            let failed = connection.execute(AssertSqlSafe(sql.to_string())).await;
            CatalogMark::after_error(&failed.unwrap_err())
        };
        let timed_out = failed("select pg_sleep(1)").await;
        assert_eq!(timed_out, Some(CatalogMark::default()));
        assert_eq!(failed("select no_such_function()").await, None);
    }

    /// A server that doesn't tell the mark still loads the snapshot.
    #[pgls_test_utils::db_test]
    async fn a_mark_that_fails_does_not_fail_the_load(test_db: PgPool) {
        let revoke = "revoke execute on function pg_catalog.pg_current_snapshot() from public";
        execute(&test_db, revoke).await;
        let options = test_db.connect_options().as_ref().clone();
        let pool =
            PgPoolOptions::new().connect_lazy_with(options.options([("role", "test_login")]));
        let (snapshot, mark) = Snapshot::load_with_mark(&pool).await.unwrap();
        assert!(!snapshot.schemas.is_empty());
        assert_eq!(mark, None);
    }

    #[pgls_test_utils::db_test]
    async fn the_same_schema_is_equal_in_any_order(test_db: PgPool) {
        execute(&test_db, SETUP).await;
        let before = Snapshot::load(&test_db).await.unwrap();
        let mut other = test_db.acquire().await.unwrap();
        // Moves the row of the table behind the others, and adds a temporary one.
        execute(&mut *other, "cluster a using a_pkey").await;
        execute(
            &mut *other,
            "create temporary table temp (id serial, b text)",
        )
        .await;
        execute(&mut *other, "delete from a; analyze a").await;
        let mut same = Snapshot::load(&test_db).await.unwrap();
        same.tables.reverse();
        same.types.reverse();
        // Tests on other databases of the server change them.
        same.roles.clone_from(&before.roles);
        assert!(before.has_same_schema(&same));
        assert!(same.has_same_schema(&before));

        execute(&test_db, "alter table a rename b to d").await;
        let changed = Snapshot::load(&test_db).await.unwrap();
        assert!(!before.has_same_schema(&changed));
    }
}
