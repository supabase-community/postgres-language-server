use serde::{Deserialize, Serialize};

#[cfg(feature = "db")]
use super::SnapshotItem;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Role {
    pub name: String,
    pub is_super_user: bool,
    pub can_create_db: bool,
    pub can_login: bool,
    pub can_bypass_rls: bool,
    pub can_create_roles: bool,
    pub comment: Option<String>,
    pub member_of: Vec<String>,
    pub has_member: Vec<String>,
}

impl Role {
    /// Whether this is one of Postgres' predefined roles, like `pg_monitor`. Postgres reserves
    /// the `pg_` prefix for them, so no other role's name starts with it.
    pub fn is_predefined(&self) -> bool {
        self.name.starts_with("pg_")
    }
}

#[cfg(feature = "db")]
impl SnapshotItem for Role {
    type Item = Role;

    async fn load(connection: &mut sqlx::PgConnection) -> Result<Vec<Self::Item>, sqlx::Error> {
        sqlx::query_file_as!(Role, "src/snapshot/queries/roles.sql")
            .fetch_all(connection)
            .await
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use sqlx::PgPool;

    use sqlx::Executor;

    use crate::snapshot::Snapshot;

    #[pgls_test_utils::db_test]
    async fn loads_roles(test_db: PgPool) {
        let cache = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        let roles = &cache.roles;

        let super_role = roles.iter().find(|r| r.name == "owner").unwrap();
        assert!(super_role.is_super_user);
        assert!(super_role.can_create_db);
        assert!(super_role.can_login);
        assert!(super_role.can_bypass_rls);

        let nologin_role = roles.iter().find(|r| r.name == "test_nologin").unwrap();
        assert!(!nologin_role.is_super_user);
        assert!(!nologin_role.can_create_db);
        assert!(!nologin_role.can_login);
        assert!(!nologin_role.can_bypass_rls);

        let login_role = roles.iter().find(|r| r.name == "test_login").unwrap();
        assert!(!login_role.is_super_user);
        assert!(!login_role.can_create_db);
        assert!(login_role.can_login);
        assert!(!login_role.can_bypass_rls);
    }

    #[pgls_test_utils::db_test]
    async fn loads_comments(test_db: PgPool) {
        let setup = r#"
            comment on role owner is 'test';
        "#;

        test_db.execute(setup).await.expect("Setup failed");

        let cache = Snapshot::load(&test_db)
            .await
            .expect("Failed to load snapshot");

        let roles = &cache.roles;

        let super_role = roles.iter().find(|r| r.name == "owner").unwrap();

        assert_eq!(super_role.comment, Some("test".into()))
    }
}
