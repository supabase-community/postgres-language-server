//! The database snapshot: the objects of the connected database, as loaded by the queries in
//! `queries/`.

mod casts;
#[cfg(feature = "db")]
mod changes;
mod code;
mod columns;
mod extensions;
mod functions;
mod indexes;
#[cfg(feature = "db")]
mod load;
mod operators;
mod policies;
mod roles;
mod schemas;
mod search_path;
mod sequences;
#[cfg(feature = "db")]
pub mod sizes;
mod tables;
mod triggers;
mod types;
mod versions;

pub use casts::PostgresCast;
#[cfg(feature = "db")]
pub use changes::{CatalogComparison, CatalogMark};
pub use code::{CatalogCode, Code};
pub use columns::*;
pub use extensions::Extension;
pub use functions::{ArgumentMode, Behavior, Function, FunctionArg, FunctionArgs, ProcKind};
pub use indexes::Index;
#[cfg(feature = "db")]
pub use load::LOAD_CONNECTIONS_MAX;
pub use operators::PostgresOperator;
pub use policies::{Policy, PolicyCommand};
pub use roles::*;
pub use schemas::Schema;
pub use sequences::Sequence;
pub use tables::{ReplicaIdentity, Table, TableKind};
pub use triggers::{Trigger, TriggerAffected, TriggerEvent, TriggerTiming};
pub use types::{PostgresType, PostgresTypeAttribute, TypeAttributes};
pub use versions::Version;

use serde::{Deserialize, Serialize};
#[cfg(feature = "db")]
use sqlx::PgPool;
#[cfg(feature = "db")]
use std::time::Duration;

/// The objects of the connected database, loaded from the database or from JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct Snapshot {
    pub schemas: Vec<Schema>,
    pub tables: Vec<Table>,
    pub functions: Vec<Function>,
    pub types: Vec<PostgresType>,
    pub version: Version,
    pub columns: Vec<Column>,
    pub policies: Vec<Policy>,
    pub extensions: Vec<Extension>,
    pub triggers: Vec<Trigger>,
    pub roles: Vec<Role>,
    pub indexes: Vec<Index>,
    pub sequences: Vec<Sequence>,
    #[serde(default)]
    pub casts: Vec<PostgresCast>,
    #[serde(default)]
    pub operators: Vec<PostgresOperator>,
    /// Whether typing metadata was collected. A snapshot of a database has it. Schema JSON
    /// without it, exported by a version before 0.27, doesn't load.
    #[serde(default)]
    pub typing_metadata: bool,
}

impl Snapshot {
    /// Loads the snapshot over at most [`LOAD_CONNECTIONS_MAX`] connections of `pool` and leaves
    /// one of them open.
    #[cfg(feature = "db")]
    pub async fn load(pool: &PgPool) -> Result<Snapshot, sqlx::Error> {
        Ok(load::load(pool, load::Marking::None, None).await?.0)
    }

    /// Like [`Snapshot::load`], but fails with an [`std::io::ErrorKind::TimedOut`] once the
    /// database sent nothing for `silence_max` and doesn't say, on a new connection, that it works
    /// on the load, e.g. because the network dropped the connections without closing them. A load
    /// that is slow but gets rows continues.
    #[cfg(feature = "db")]
    pub async fn load_unless_silent(
        pool: &PgPool,
        silence_max: Duration,
    ) -> Result<Snapshot, sqlx::Error> {
        let (snapshot, _) = load::load(pool, load::Marking::None, Some(silence_max)).await?;
        Ok(snapshot)
    }

    /// Like [`Snapshot::load_unless_silent`], with the mark that tells later whether the schema changed
    /// since, see [`CatalogMark::compare`]. If a look already found the schema changed, `since` is
    /// the mark that it returned, which saves taking another one.
    ///
    /// The mark is `None` if the server doesn't tell it, e.g. because the role may not read one of the
    /// catalogs. That doesn't fail the load. It isn't [known](CatalogMark::is_known) if taking it
    /// failed for a reason that may pass, or if the connections were to several servers.
    #[cfg(feature = "db")]
    pub async fn load_marked(
        pool: &PgPool,
        since: Option<CatalogMark>,
        silence_max: Duration,
    ) -> Result<(Snapshot, Option<CatalogMark>), sqlx::Error> {
        let marking = since.map_or(load::Marking::Take, load::Marking::Since);
        load::load(pool, marking, Some(silence_max)).await
    }

    /// Reads a snapshot that `postgres-language-server schema-export` wrote. A snapshot without
    /// the typing metadata, which versions before 0.27 exported, is an error: lookups in it would
    /// be unknown rather than missing.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let snapshot: Self =
            serde_json::from_str(json).map_err(|e| format!("Invalid schema JSON: {e}"))?;
        if !snapshot.typing_metadata {
            return Err(
                "The schema JSON has no type metadata: it was exported by a version \
                before 0.27, which 1.0 no longer loads. Re-export it with \
                `postgres-language-server schema-export --connection-string <url> --output \
                schema.json`."
                    .into(),
            );
        }
        Ok(snapshot)
    }

    // The `find_*` lookups take names, not identifiers as written: convert SQL text with
    // [`pgls_query::Identifier::name`] first.

    /// The extension `name`, if the server has it available. See [`Extension::is_installed`].
    pub fn extension(&self, name: &str) -> Option<&Extension> {
        self.extensions.iter().find(|e| e.name == name)
    }

    pub fn find_schema(&self, name: &str) -> Option<&Schema> {
        self.schemas.iter().find(|s| s.name == name)
    }

    pub fn find_tables(&self, name: &str, schema: Option<&str>) -> Vec<&Table> {
        self.tables
            .iter()
            .filter(|t| t.name == name && schema.is_none_or(|s| s == t.schema))
            .collect()
    }

    pub fn find_type(&self, name: &str, schema: Option<&str>) -> Option<&PostgresType> {
        self.types
            .iter()
            .find(|t| t.name == name && schema.is_none_or(|s| s == t.schema))
    }

    pub fn find_type_by_id(&self, id: i64) -> Option<&PostgresType> {
        self.types.iter().find(|t| t.id == id)
    }

    pub fn find_table_by_id(&self, id: i64) -> Option<&Table> {
        self.tables.iter().find(|t| t.id == id)
    }

    pub fn find_function_by_id(&self, id: i64) -> Option<&Function> {
        self.functions.iter().find(|f| f.id == id)
    }

    pub fn find_schema_by_id(&self, id: i64) -> Option<&Schema> {
        self.schemas.iter().find(|s| s.id == id)
    }

    pub fn find_index_by_id(&self, id: i64) -> Option<&Index> {
        self.indexes.iter().find(|i| i.id == id)
    }

    pub fn find_sequence_by_id(&self, id: i64) -> Option<&Sequence> {
        self.sequences.iter().find(|s| s.id == id)
    }

    pub fn find_cols(&self, name: &str, table: Option<&str>, schema: Option<&str>) -> Vec<&Column> {
        self.columns
            .iter()
            .filter(|c| {
                c.name.as_str() == name
                    && table.is_none_or(|t| t == c.table_name)
                    && schema.is_none_or(|s| s == c.schema_name)
            })
            .collect()
    }

    pub fn find_functions(&self, name: &str, schema: Option<&str>) -> Vec<&Function> {
        self.functions
            .iter()
            .filter(|f| f.name == name && schema.is_none_or(|s| s == f.schema))
            .collect()
    }

    pub fn find_roles(&self, name: &str) -> Vec<&Role> {
        self.roles.iter().filter(|r| r.name == name).collect()
    }
}

#[cfg(feature = "db")]
pub(crate) trait SnapshotItem {
    type Item;

    async fn load(rows: &mut load::Rows<'_>) -> Result<Vec<Self::Item>, sqlx::Error>;
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use std::collections::HashSet;

    use sqlx::{Executor, PgPool};

    use super::Snapshot;
    use crate::OperatorKind;
    use crate::catalog::Catalog;
    use crate::lookup::Lookup;
    use crate::typing::TypeId;
    use std::sync::Arc;

    #[pgls_test_utils::db_test]
    async fn typing_snapshot_has_catalog_metadata(test_db: PgPool) {
        test_db.execute("CREATE FUNCTION public.typing_defaults(a int, b int DEFAULT 3) RETURNS int LANGUAGE sql AS 'SELECT a + b'").await.unwrap();
        let snapshot = Arc::new(Snapshot::load(&test_db).await.unwrap());
        assert!(snapshot.typing_metadata);
        let array = snapshot.find_type("_int4", Some("pg_catalog")).unwrap();
        let scalar = snapshot.find_type("int4", Some("pg_catalog")).unwrap();
        assert!(array.is_array);
        assert_eq!(array.typelem, scalar.id);
        assert_eq!(scalar.typarray, array.id);

        let catalog = Catalog::from_snapshot(snapshot);
        assert!(matches!(
            catalog.cast(&TypeId::Snapshot(23), &TypeId::Snapshot(20)),
            Lookup::Found(_)
        ));
        assert_eq!(
            catalog.cast(&TypeId::Snapshot(23), &TypeId::Snapshot(25)),
            Lookup::Missing
        );
        assert!(
            catalog
                .operator_candidates(None, "+", OperatorKind::Infix, &[])
                .items
                .iter()
                .any(|op| {
                    op.left == Some(TypeId::Snapshot(23))
                        && op.right == Some(TypeId::Snapshot(23))
                        && op.result == Some(TypeId::Snapshot(23))
                })
        );
        let functions = catalog.function_candidates(None, "now", &[]);
        assert!(
            functions.items.iter().any(|f| f
                .signature
                .as_ref()
                .is_some_and(
                    |s| s.arguments.is_empty() && s.return_type == Some(TypeId::Snapshot(1184))
                ))
        );
        let series = catalog.function_candidates(None, "generate_series", &[]);
        assert!(!series.items.is_empty());
        let defaults = catalog.function_candidates(Some("public"), "typing_defaults", &[]);
        assert!(
            defaults
                .items
                .iter()
                .any(|f| f.signature.as_ref().is_some_and(|s| s.input_defaults == 1))
        );
        let format = catalog.function_candidates(None, "format", &[]);
        assert!(format.items.iter().any(|f| {
            f.signature
                .as_ref()
                .is_some_and(|s| s.variadic_element.is_some())
        }));
    }

    #[pgls_test_utils::db_test]
    async fn it_does_not_have_duplicate_entries(test_db: PgPool) {
        // we had some duplicate columns in the snapshot because of indices including the same column multiple times.
        // the columns were unnested as duplicates in the query
        let setup = r#"
        CREATE TABLE public.mfa_factors (
            id uuid PRIMARY KEY,
            factor_name text NOT NULL
        );

        -- a second index on id!
        CREATE INDEX idx_mfa_user_factor ON public.mfa_factors(id, factor_name);
        "#;

        test_db.execute(setup).await.unwrap();

        let cache = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        let set: HashSet<String> = cache
            .columns
            .iter()
            .map(|c| format!("{}.{}.{}", c.schema_name, c.table_name, c.name))
            .collect();

        assert_eq!(set.len(), cache.columns.len());
    }

    #[pgls_test_utils::db_test]
    async fn it_loads_comments(test_db: PgPool) {
        // OIDs are only unique within a catalog. The comments on `pg_proc` stand for functions that
        // have the OID of a table or type: they must neither win over its comment nor become it.
        let setup = r#"
            create type public.commented_type as enum ('a');
            create type public.plain_type as enum ('a');
            create table public.commented_table (commented_column int, plain_column int);
            create table public.plain_table (plain_column int);

            comment on type public.commented_type is 'a type';
            comment on table public.commented_table is 'a table';
            comment on column public.commented_table.commented_column is 'a column';

            insert into pg_catalog.pg_description (objoid, classoid, objsubid, description)
            select oid, 'pg_catalog.pg_proc'::regclass, 0, 'a function'
            from (values
                ('public.commented_type'::regtype::oid),
                ('public.plain_type'::regtype::oid),
                ('public.commented_table'::regclass::oid),
                ('public.plain_table'::regclass::oid)
            ) as colliding (oid);
        "#;

        test_db.execute(setup).await.unwrap();

        let snapshot = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        let table_comment = |name: &str| {
            let table = snapshot.tables.iter().find(|t| t.name == name).unwrap();
            table.comment.as_deref()
        };
        assert_eq!(table_comment("commented_table"), Some("a table"));
        assert_eq!(table_comment("plain_table"), None);

        let type_comment = |name: &str| {
            let ty = snapshot.types.iter().find(|t| t.name == name).unwrap();
            ty.comment.as_deref()
        };
        assert_eq!(type_comment("commented_type"), Some("a type"));
        assert_eq!(type_comment("plain_type"), None);

        let column_comment = |table: &str, name: &str| {
            let column = snapshot
                .columns
                .iter()
                .find(|c| c.table_name == table && c.name == name)
                .unwrap();
            column.comment.as_deref()
        };
        assert_eq!(
            column_comment("commented_table", "commented_column"),
            Some("a column")
        );
        assert_eq!(column_comment("commented_table", "plain_column"), None);
        assert_eq!(column_comment("plain_table", "plain_column"), None);
    }

    #[pgls_test_utils::db_test]
    async fn it_skips_orphaned_catalog_objects(test_db: PgPool) {
        // objects whose namespace no longer exists must be skipped instead of failing the
        // whole snapshot. deleting the `pg_namespace` row directly leaves them orphaned.
        let setup = r#"
        CREATE SCHEMA orphaned;
        CREATE TYPE orphaned.mood AS ENUM ('happy', 'sad');
        CREATE FUNCTION orphaned.trigger_fn() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
        CREATE TABLE orphaned.items (id int);
        CREATE TRIGGER items_trigger BEFORE INSERT ON orphaned.items
            FOR EACH ROW EXECUTE FUNCTION orphaned.trigger_fn();
        CREATE POLICY items_policy ON orphaned.items USING (true);

        CREATE TABLE public.users (id int);
        CREATE FUNCTION public.healthy() RETURNS int LANGUAGE sql AS 'SELECT 1';
        CREATE TRIGGER users_trigger BEFORE INSERT ON public.users
            FOR EACH ROW EXECUTE FUNCTION orphaned.trigger_fn();

        DELETE FROM pg_catalog.pg_namespace WHERE nspname = 'orphaned';
        "#;

        test_db.execute(setup).await.unwrap();

        let snapshot = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        assert!(snapshot.tables.iter().any(|t| t.name == "users"));
        assert!(snapshot.functions.iter().any(|f| f.name == "healthy"));

        assert!(!snapshot.functions.iter().any(|f| f.name == "trigger_fn"));
        assert!(!snapshot.types.iter().any(|t| t.name == "mood"));
        assert!(!snapshot.tables.iter().any(|t| t.name == "items"));
        assert!(snapshot.triggers.is_empty());
        assert!(snapshot.policies.is_empty());
    }
}
