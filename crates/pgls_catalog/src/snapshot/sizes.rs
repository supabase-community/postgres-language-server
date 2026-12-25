//! The sizes of relations and schemas, which only hover shows. They are not part of the
//! [`super::Snapshot`]: `pg_total_relation_size` stats every file of a relation, so computing it
//! for every relation made the snapshot load several times slower on a large database. Hover asks
//! for the one object it shows.

use sqlx::PgPool;

use super::{Schema, Table};

/// The most relations of a schema whose sizes [`schema_size`] adds up, about 0.03 ms each: a
/// schema with more has no size, rather than a query that runs for seconds. Counting them first
/// reads only `pg_class`.
pub const SCHEMA_SIZE_RELATIONS_MAX: i64 = 10_000;

/// The size of `table` with its indexes and TOAST, in bytes, or `None` if the database has no
/// relation with its id and name. One `pg_total_relation_size`: a few `stat` calls.
pub async fn table_bytes(pool: &PgPool, table: &Table) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_file_scalar!(
        "src/snapshot/queries/table_size.sql",
        table.id,
        table.schema,
        table.name
    )
    .fetch_optional(pool)
    .await
}

/// The size of the tables, indexes and materialized views of `schema`, as `pg_size_pretty`
/// writes it, or `None` if the database has no schema with its id and name, or it has more than
/// [`SCHEMA_SIZE_RELATIONS_MAX`] of them. One `pg_total_relation_size` for each relation.
pub async fn schema_size(pool: &PgPool, schema: &Schema) -> Result<Option<String>, sqlx::Error> {
    schema_size_of_at_most(pool, schema, SCHEMA_SIZE_RELATIONS_MAX).await
}

/// [`schema_size`] of a schema of at most `relations_max` relations.
async fn schema_size_of_at_most(
    pool: &PgPool,
    schema: &Schema,
    relations_max: i64,
) -> Result<Option<String>, sqlx::Error> {
    let size = sqlx::query_file_scalar!(
        "src/snapshot/queries/schema_size.sql",
        schema.id,
        schema.name,
        relations_max
    )
    .fetch_optional(pool)
    .await?;
    Ok(size.flatten())
}

#[cfg(test)]
mod tests {
    use sqlx::{Executor, PgPool};

    use super::{schema_size, schema_size_of_at_most, table_bytes};
    use crate::snapshot::SnapshotItem;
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

        let tables = Table::load(&mut test_db.acquire().await.unwrap())
            .await
            .expect("tables");
        let table = tables
            .iter()
            .find(|t| t.schema == "sized" && t.name == "t")
            .expect("table sized.t");
        let bytes = table_bytes(&test_db, table)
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
        assert_eq!(table_bytes(&test_db, &renamed).await.unwrap(), None);

        let schemas = Schema::load(&mut test_db.acquire().await.unwrap())
            .await
            .expect("schemas");
        let empty = schemas
            .iter()
            .find(|s| s.name == "empty_schema")
            .expect("schema empty_schema");
        assert_eq!(
            schema_size(&test_db, empty).await.unwrap().as_deref(),
            Some("0 bytes")
        );
        let sized = schemas.iter().find(|s| s.name == "sized").expect("sized");
        let size = schema_size(&test_db, sized).await.unwrap();
        assert!(
            size.as_deref().is_some_and(|size| size != "0 bytes"),
            "{size:?}"
        );
        // The table and its index, its TOAST table isn't counted on its own.
        assert!(
            schema_size_of_at_most(&test_db, sized, 2)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            schema_size_of_at_most(&test_db, sized, 1).await.unwrap(),
            None
        );
    }
}
