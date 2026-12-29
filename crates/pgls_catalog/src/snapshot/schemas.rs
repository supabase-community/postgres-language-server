use serde::{Deserialize, Serialize};

#[cfg(feature = "db")]
use super::{SnapshotItem, load::Rows};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Schema {
    pub id: i64,
    pub name: String,
    pub owner: String,
    pub allowed_users: Vec<String>,
    pub allowed_creators: Vec<String>,
    pub table_count: i64,
    pub view_count: i64,
    pub function_count: i64,
    pub comment: Option<String>,
}

impl Schema {
    /// Whether `name` is one of the schemas Postgres creates with every database, whose objects
    /// are built in.
    pub fn is_builtin(name: &str) -> bool {
        matches!(name, "pg_catalog" | "information_schema")
    }
}

#[cfg(feature = "db")]
impl SnapshotItem for Schema {
    type Item = Schema;

    async fn load(rows: &mut Rows<'_>) -> Result<Vec<Schema>, sqlx::Error> {
        rows.fetch_all(sqlx::query_file_as!(
            Schema,
            "src/snapshot/queries/schemas.sql"
        ))
        .await
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use crate::snapshot::load::Rows;
    use sqlx::{Executor, PgPool};

    use super::Schema;
    use crate::snapshot::SnapshotItem;

    #[pgls_test_utils::db_test]
    async fn counts_objects_per_schema(test_db: PgPool) {
        let setup = r#"
            create schema counted;
            create table counted.a (id int);
            create table counted.b (id int primary key);
            create view counted.v as select * from counted.a;
            create materialized view counted.mv as select * from counted.a;
            create sequence counted.s;
            create function counted.f1() returns int language sql as 'select 1';
            create function counted.f2() returns int language sql as 'select 2';
            create procedure counted.p() language sql as 'select 1';

            create schema empty_schema;
        "#;

        test_db
            .execute(setup)
            .await
            .expect("Failed to setup test database");

        let schemas = Schema::load(&mut Rows::of(&mut test_db.acquire().await.unwrap()))
            .await
            .expect("Failed to load schemas");

        let counted = schemas
            .iter()
            .find(|s| s.name == "counted")
            .expect("schema counted");
        // Only ordinary tables and views are counted; indexes, sequences and
        // materialized views are not. Procedures count as functions.
        assert_eq!(
            (
                counted.table_count,
                counted.view_count,
                counted.function_count
            ),
            (2, 1, 3)
        );

        let empty = schemas
            .iter()
            .find(|s| s.name == "empty_schema")
            .expect("schema empty_schema");
        assert_eq!(
            (empty.table_count, empty.view_count, empty.function_count),
            (0, 0, 0)
        );
    }
}
