//! The sizes of relations and schemas, which only hover shows. They are not part of the
//! [`super::Snapshot`]: `pg_total_relation_size` stats every file of a relation, so computing it
//! for every relation made the snapshot load several times slower on a large database. Hover asks
//! for the one object it shows.

use sqlx::PgConnection;

use super::{Schema, Table};

/// The most relations of a schema whose sizes [`schema_size`] adds up, about 0.03 ms each: a
/// schema with more has no size, rather than a query that runs for seconds. Counting them first
/// reads only `pg_class`.
pub const SCHEMA_SIZE_RELATIONS_MAX: i64 = 10_000;

/// How long a size waits for the lock of a relation, e.g. of an open migration, as a value of
/// `lock_timeout`. The query then fails with `55P03` and gives its connection back.
///
/// It is below `RELATION_SIZE_WAIT_MAX` of `pgls_workspace`, so that a hover on a near database
/// still learns that there is no size, and short because the lookup holds one of the few that run
/// at a time meanwhile. It counts per lock: a [`schema_size`] fails at the first lock that isn't
/// released in time, but several that are can add up.
const LOCK_TIMEOUT: &str = "400ms";

/// The size of `table` with its indexes and TOAST, in bytes, or `None` if the database has no
/// relation with its id and name. Fails if the relation stays locked for [`LOCK_TIMEOUT`]. One
/// `pg_total_relation_size`: a few `stat` calls.
pub async fn table_bytes(
    conn: &mut PgConnection,
    table: &Table,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_file_scalar!(
        "src/snapshot/queries/table_size.sql",
        table.id,
        table.schema,
        table.name,
        LOCK_TIMEOUT
    )
    .fetch_optional(conn)
    .await
}

/// The size of the tables, indexes and materialized views of `schema`, as `pg_size_pretty`
/// writes it, or `None` if the database has no schema with its id and name, or it has more than
/// [`SCHEMA_SIZE_RELATIONS_MAX`] of them. One `pg_total_relation_size` for each relation.
pub async fn schema_size(
    conn: &mut PgConnection,
    schema: &Schema,
) -> Result<Option<String>, sqlx::Error> {
    schema_size_of_at_most(conn, schema, SCHEMA_SIZE_RELATIONS_MAX).await
}

/// [`schema_size`] of a schema of at most `relations_max` relations.
async fn schema_size_of_at_most(
    conn: &mut PgConnection,
    schema: &Schema,
    relations_max: i64,
) -> Result<Option<String>, sqlx::Error> {
    let size = sqlx::query_file_scalar!(
        "src/snapshot/queries/schema_size.sql",
        schema.id,
        schema.name,
        relations_max,
        LOCK_TIMEOUT
    )
    .fetch_optional(conn)
    .await?;
    Ok(size.flatten())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use sqlx::{ConnectOptions, Executor, PgConnection, PgPool};

    use super::{schema_size, schema_size_of_at_most, table_bytes};
    use crate::snapshot::SnapshotItem;
    use crate::snapshot::load::Rows;
    use crate::{Schema, Table};

    #[pgls_test_utils::db_test]
    async fn sizes_of_one_table_and_schema(test_db: PgPool) {
        let setup = r#"
            create schema sized;
            create table sized.t (id int primary key, v text);
            insert into sized.t select i, repeat('x', 100) from generate_series(1, 1000) i;
            create schema empty_schema;
        "#;
        test_db.execute(setup).await.expect("setup");

        let tables = Table::load(&mut Rows::of(&mut test_db.acquire().await.unwrap()))
            .await
            .expect("tables");
        let table = tables
            .iter()
            .find(|t| t.schema == "sized" && t.name == "t")
            .expect("table sized.t");
        let mut conn = test_db.acquire().await.unwrap();
        let bytes = table_bytes(&mut conn, table)
            .await
            .expect("table size")
            .expect("a size");
        let expected: i64 = sqlx::query_scalar("select pg_total_relation_size('sized.t')")
            .fetch_one(&test_db)
            .await
            .expect("expected size");
        assert_eq!(bytes, expected);
        assert!(bytes > 0);

        // Another relation with the table's id has no size.
        let renamed = Table {
            name: "other".into(),
            ..table.clone()
        };
        assert_eq!(table_bytes(&mut conn, &renamed).await.unwrap(), None);

        let schemas = Schema::load(&mut Rows::of(&mut test_db.acquire().await.unwrap()))
            .await
            .expect("schemas");
        let empty = schemas
            .iter()
            .find(|s| s.name == "empty_schema")
            .expect("schema empty_schema");
        assert_eq!(
            schema_size(&mut conn, empty).await.unwrap().as_deref(),
            Some("0 bytes")
        );
        let sized = schemas.iter().find(|s| s.name == "sized").expect("sized");
        let size = schema_size(&mut conn, sized).await.unwrap();
        assert!(
            size.as_deref().is_some_and(|size| size != "0 bytes"),
            "{size:?}"
        );
        // The table and its index, its TOAST table isn't counted on its own.
        assert!(
            schema_size_of_at_most(&mut conn, sized, 2)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            schema_size_of_at_most(&mut conn, sized, 1).await.unwrap(),
            None
        );
    }
    /// The lookups give up on a relation that a migration has locked, and leave the
    /// `lock_timeout` of the session as it was, with or without a lock.
    #[pgls_test_utils::db_test]
    async fn sizes_do_not_wait_for_a_locked_relation(test_db: PgPool) {
        test_db
            .execute(
                "create schema sized; create table sized.a (id int); create table sized.b (id int);",
            )
            .await
            .expect("setup");
        let mut conn = test_db.acquire().await.unwrap();
        let tables = Table::load(&mut Rows::of(&mut conn)).await.expect("tables");
        let schemas = Schema::load(&mut Rows::of(&mut conn))
            .await
            .expect("schemas");
        drop(conn);
        let table = tables
            .iter()
            .find(|t| t.schema == "sized" && t.name == "b")
            .expect("table sized.b");
        let schema = schemas.iter().find(|s| s.name == "sized").expect("sized");

        let options = test_db.connect_options().as_ref().clone();
        let mut session = options
            .options([("lock_timeout", "7s")])
            .connect()
            .await
            .expect("session");
        let lock_timeout = async |session: &mut PgConnection| {
            sqlx::query_scalar::<_, String>("show lock_timeout")
                .fetch_one(session)
                .await
                .expect("lock_timeout")
        };

        assert!(table_bytes(&mut session, table).await.unwrap().is_some());
        assert_eq!(lock_timeout(&mut session).await, "7s");
        assert!(schema_size(&mut session, schema).await.unwrap().is_some());
        assert_eq!(lock_timeout(&mut session).await, "7s");

        let mut migration = test_db.begin().await.unwrap();
        migration
            .execute("alter table sized.b add column added int")
            .await
            .expect("lock");
        let started = Instant::now();
        let errors = [
            table_bytes(&mut session, table)
                .await
                .map(drop)
                .unwrap_err(),
            schema_size(&mut session, schema)
                .await
                .map(drop)
                .unwrap_err(),
        ];
        let elapsed = started.elapsed();
        for error in errors {
            let code = error.as_database_error().and_then(|error| error.code());
            assert_eq!(code.as_deref(), Some("55P03"), "{error}");
        }
        // Less than the timeout of the session, which each would have waited for.
        assert!(elapsed < Duration::from_secs(7), "{elapsed:?}");
        assert_eq!(lock_timeout(&mut session).await, "7s");
        migration.rollback().await.unwrap();
    }
}
