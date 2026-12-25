use serde::{Deserialize, Serialize};

#[cfg(feature = "db")]
use super::{SnapshotItem, load::Rows};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PolicyCommand {
    Select,
    Insert,
    Update,
    Delete,
    All,
}

impl From<&str> for PolicyCommand {
    fn from(value: &str) -> Self {
        match value {
            "SELECT" => PolicyCommand::Select,
            "INSERT" => PolicyCommand::Insert,
            "UPDATE" => PolicyCommand::Update,
            "DELETE" => PolicyCommand::Delete,
            "ALL" => PolicyCommand::All,
            _ => panic!("Invalid Policy Command {value}"),
        }
    }
}
impl From<String> for PolicyCommand {
    fn from(value: String) -> Self {
        PolicyCommand::from(value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PolicyQueried {
    name: String,
    table_name: String,
    schema_name: String,
    is_permissive: String,
    command: String,
    role_names: Option<Vec<String>>,
}

impl From<PolicyQueried> for Policy {
    fn from(value: PolicyQueried) -> Self {
        Self {
            name: value.name,
            table_name: value.table_name,
            schema_name: value.schema_name,
            is_permissive: value.is_permissive == "PERMISSIVE",
            command: PolicyCommand::from(value.command),
            role_names: value.role_names.unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Policy {
    pub name: String,
    pub table_name: String,
    pub schema_name: String,
    pub is_permissive: bool,
    pub command: PolicyCommand,
    pub role_names: Vec<String>,
}

#[cfg(feature = "db")]
impl SnapshotItem for Policy {
    type Item = Policy;

    async fn load(rows: &mut Rows<'_>) -> Result<Vec<Self::Item>, sqlx::Error> {
        let policies = rows
            .fetch_all(sqlx::query_file_as!(
                PolicyQueried,
                "src/snapshot/queries/policies.sql"
            ))
            .await?;

        Ok(policies.into_iter().map(Policy::from).collect())
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use crate::snapshot::load::Rows;

    use std::cell::Cell;

    use futures_util::future::join;
    use sqlx::{Executor, PgPool, postgres::PgPoolOptions};

    use crate::snapshot::{
        Snapshot, SnapshotItem,
        policies::{Policy, PolicyCommand},
    };

    /// How often the deadlock test looks whether the load finished or waits.
    const LOAD_CHECKS_MAX: usize = 1_000;

    #[pgls_test_utils::db_test]
    async fn loads_policies(test_db: PgPool) {
        let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );

            -- multiple policies to test various commands
            create policy public_policy
                on public.users
                for select
                to public
                using (true);

            create policy public_policy_del
                on public.users
                for delete
                to public
                using (true);

            create policy public_policy_ins
                on public.users
                for insert
                to public
                with check (true);

            create policy owner_policy
                on public.users
                for all
                to owner
                with check (true);

            create schema real_estate;

            create table real_estate.properties (
                id serial primary key,
                owner_id int not null
            );

            create policy test_nologin_policy
                on real_estate.properties
                for update
                to test_nologin
                using (owner_id = current_user::int);
        "#;

        test_db
            .execute(setup)
            .await
            .expect("Failed to setup test database");

        let cache = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        let public_policies = cache
            .policies
            .iter()
            .filter(|p| p.schema_name == "public")
            .count();

        assert_eq!(public_policies, 4);

        let real_estate_policies = cache
            .policies
            .iter()
            .filter(|p| p.schema_name == "real_estate")
            .count();

        assert_eq!(real_estate_policies, 1);

        let public_policy = cache
            .policies
            .iter()
            .find(|p| p.name == "public_policy")
            .unwrap();
        assert_eq!(public_policy.table_name, "users");
        assert_eq!(public_policy.schema_name, "public");
        assert!(public_policy.is_permissive);
        assert_eq!(public_policy.command, PolicyCommand::Select);
        assert_eq!(public_policy.role_names, vec!["public"]);

        let owner_policy = cache
            .policies
            .iter()
            .find(|p| p.name == "owner_policy")
            .unwrap();
        assert_eq!(owner_policy.table_name, "users");
        assert_eq!(owner_policy.schema_name, "public");
        assert!(owner_policy.is_permissive);
        assert_eq!(owner_policy.command, PolicyCommand::All);
        assert_eq!(owner_policy.role_names, vec!["owner"]);

        let owner_policy = cache
            .policies
            .iter()
            .find(|p| p.name == "test_nologin_policy")
            .unwrap();
        assert_eq!(owner_policy.table_name, "properties");
        assert_eq!(owner_policy.schema_name, "real_estate");
        assert!(owner_policy.is_permissive);
        assert_eq!(owner_policy.command, PolicyCommand::Update);
        assert_eq!(owner_policy.role_names, vec!["test_nologin"]);
    }

    #[pgls_test_utils::db_test]
    async fn does_not_wait_for_an_open_migration(test_db: PgPool) {
        test_db
            .execute(
                r#"
                create table public.locked (id int);
                create table public.other (id int);
                create policy own on public.locked using (id > 0);
                create policy reads_locked on public.other
                    using (exists (select 1 from public.locked l where l.id = other.id));
                "#,
            )
            .await
            .expect("Failed to setup test database");

        let mut migration = test_db.begin().await.expect("Failed to begin");
        migration
            .execute("alter table public.locked add column added int;")
            .await
            .expect("Failed to alter the table");

        // Waiting for the migration fails the load instead of hanging the test.
        let options = test_db.connect_options().as_ref().clone();
        let reader = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.options([("lock_timeout", "500ms")]))
            .await
            .expect("Failed to connect");

        let policies = Policy::load(&mut Rows::of(&mut reader.acquire().await.unwrap()))
            .await
            .expect("Loading the policies waited for the migration");
        let mut names: Vec<_> = policies.iter().map(|p| p.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["own", "reads_locked"]);

        migration.rollback().await.expect("Failed to roll back");
        reader.close().await;
    }

    #[pgls_test_utils::db_test]
    async fn does_not_deadlock_with_a_migration(test_db: PgPool) {
        // Deparsing the expression locks `b`, then `a`.
        test_db
            .execute(
                r#"
                create table public.a (id int);
                create table public.b (id int);
                create table public.guarded (id int);
                create policy reads_both on public.guarded using (
                    exists (select 1 from public.b) and exists (select 1 from public.a)
                );
                "#,
            )
            .await
            .expect("Failed to setup test database");

        // The first session whose `deadlock_timeout` passes is cancelled: always the migration.
        let options = test_db.connect_options().as_ref().clone();
        let reader = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.options([("deadlock_timeout", "60s")]))
            .await
            .expect("Failed to connect");
        let reader_pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&reader)
            .await
            .expect("Failed to read the pid");

        let mut migration = test_db.begin().await.expect("Failed to begin");
        migration
            .execute(
                "set local deadlock_timeout = '10ms'; alter table public.a add column added int;",
            )
            .await
            .expect("Failed to alter the first table");

        let loaded = Cell::new(false);
        let load = async {
            let policies = Policy::load(&mut Rows::of(&mut reader.acquire().await.unwrap())).await;
            loaded.set(true);
            policies
        };
        let migrate = async {
            let mut waits = false;
            for _ in 0..LOAD_CHECKS_MAX {
                if waits || loaded.get() {
                    break;
                }
                waits = sqlx::query_scalar(
                    "select cardinality(pg_blocking_pids($1)) > 0 from pg_sleep(0.01)",
                )
                .bind(reader_pid)
                .fetch_one(&test_db)
                .await
                .expect("Failed to check the load");
            }
            assert!(waits || loaded.get(), "The load neither finished nor waits");

            migration
                .execute("alter table public.b add column added int;")
                .await
                .expect("Loading the policies cancelled the migration");
            migration.commit().await.expect("Failed to commit");
        };
        let (policies, ()) = join(load, migrate).await;

        assert_eq!(policies.expect("Failed to load").len(), 1);
        reader.close().await;
    }

    #[test]
    fn loads_a_schema_json_with_the_expressions() {
        let mut json = serde_json::to_value(Snapshot::default()).unwrap();
        json["typing_metadata"] = true.into();
        json["policies"] = serde_json::json!([{
            "name": "own",
            "table_name": "users",
            "schema_name": "public",
            "is_permissive": true,
            "command": "All",
            "role_names": ["public"],
            "security_qualification": "(id > 0)",
            "with_check": null,
        }]);

        let snapshot = Snapshot::from_json(&json.to_string()).expect("Failed to load the JSON");

        assert_eq!(snapshot.policies.len(), 1);
        assert_eq!(snapshot.policies[0].name, "own");
    }
}
