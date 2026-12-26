//! Tells whether the schema of the database changed since a [`Snapshot`] was loaded, without
//! loading it again.
//!
//! [`CatalogMark::take`] reads two things before the load. One is Postgres' own snapshot, i.e.
//! which transactions have finished: as long as it's the same, nothing was committed since, and
//! reading it takes 0.1 ms. The other is a fingerprint of the catalogs that the snapshot's queries
//! read, which tells the changes of the schema from all other writes. It reads those catalogs, in
//! 4 ms with 100 tables and 40 ms with 5,000, so a check only takes it after a commit.
//!
//! Both are exact as soon as a transaction has committed. The statistics of the catalogs
//! (`n_tup_ins` and the like) are cheaper than the fingerprint, but Postgres 15 to 18 show the
//! changes of a session that stays open only after ten seconds (`PGSTAT_IDLE_INTERVAL`), count
//! those that were rolled back, and don't show those that a standby replays.

use std::cmp::Ordering;

use sqlx::{PgConnection, Row};

use super::Snapshot;

/// Which transactions have finished, `null` on a standby, see `queries/changes.sql`.
const TRANSACTIONS: &str = "select case when not pg_catalog.pg_is_in_recovery() \
     then pg_catalog.pg_current_snapshot()::text end";

/// The state of the catalogs at one point, see the [module](self).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogMark {
    transactions: Option<String>,
    fingerprint: String,
}

impl CatalogMark {
    /// Reads the state of the catalogs now. A snapshot whose load starts after it has every
    /// change up to the mark, so that a change during the load makes the mark outdated.
    ///
    /// With the simple query protocol: one round trip, and nothing prepared that a pooler could
    /// lose.
    pub async fn take(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let row = sqlx::raw_sql(include_str!("queries/changes.sql"))
            .fetch_one(connection)
            .await?;
        Ok(Self {
            transactions: row.try_get("transactions")?,
            fingerprint: row.try_get("fingerprint")?,
        })
    }

    /// The mark for the same schema now, or `None` if the schema changed since this one.
    pub async fn renew(&self, connection: &mut PgConnection) -> Result<Option<Self>, sqlx::Error> {
        if self.transactions.is_some() {
            let row = sqlx::raw_sql(TRANSACTIONS)
                .fetch_one(&mut *connection)
                .await?;
            if row.try_get::<Option<String>, _>(0)? == self.transactions {
                return Ok(Some(self.clone()));
            }
        }
        let now = Self::take(connection).await?;
        Ok((now.fingerprint == self.fingerprint).then_some(now))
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
    use sqlx::{AssertSqlSafe, Executor, PgPool};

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
            assert_eq!(mark.renew(&mut connection).await.unwrap(), None, "{change}");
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
                if mark.renew(&mut connection).await.unwrap().is_some() {
                    break;
                }
                attempts += 1;
                assert!(attempts < 10, "{write}");
            }
        }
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
        assert_eq!(during.renew(&mut connection).await.unwrap(), None);
    }

    /// The mark is from before every query of the load that reads a catalog, so a change while they
    /// run is noticed after it.
    #[pgls_test_utils::db_test]
    async fn a_change_during_a_load_is_noticed(test_db: PgPool) {
        let options = test_db.connect_options().as_ref().clone();
        let pool = PgPoolOptions::new().connect_lazy_with(options);
        let mut lock = test_db.begin().await.unwrap();
        // The query for the extensions waits, and not the mark: it reads the catalog as well, but
        // before the lock.
        execute(&mut *lock, "create table changed (id int)").await;
        let load = Snapshot::load_with_mark(&pool);
        let change = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            lock.commit().await.unwrap();
        };
        let (loaded, ()) = futures_util::future::join(load, change).await;
        let (snapshot, mark) = loaded.unwrap();
        let mut connection = test_db.acquire().await.unwrap();
        let unchanged = mark
            .unwrap()
            .renew(&mut connection)
            .await
            .unwrap()
            .is_some();
        let seen = snapshot.tables.iter().any(|table| table.name == "changed");
        assert!(
            seen || !unchanged,
            "a table is missing, and nothing says so"
        );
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
