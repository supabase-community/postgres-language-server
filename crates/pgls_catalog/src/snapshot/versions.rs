use serde::{Deserialize, Serialize};
#[cfg(feature = "db")]
use sqlx::PgConnection;

#[cfg(feature = "db")]
use super::SnapshotItem;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Version {
    pub version: Option<String>,
    pub version_num: Option<i64>,
    pub major_version: Option<i64>,
    pub active_connections: Option<i64>,
    pub max_connections: Option<i64>,
    /// The `plpgsql.variable_conflict` setting of the session that loaded the snapshot. `None`
    /// if PL/pgSQL wasn't loaded in it and the setting isn't set, so it has its default `error`.
    pub plpgsql_variable_conflict: Option<String>,
}

#[cfg(feature = "db")]
impl SnapshotItem for Version {
    type Item = Version;

    async fn load(connection: &mut PgConnection) -> Result<Vec<Version>, sqlx::Error> {
        sqlx::query_file_as!(Version, "src/snapshot/queries/versions.sql")
            .fetch_all(connection)
            .await
    }

    /*
    Sample Output:
    -[ RECORD 1 ]------+--------------------------------------------------------------------------------------------------------------------------
    version            | PostgreSQL 15.7 (Debian 15.7-1.pgdg120+1) on aarch64-unknown-linux-gnu, compiled by gcc (Debian 12.2.0-14) 12.2.0, 64-bit
    version_num        | 150007
    active_connections | 8
    max_connections    | 100
    */
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use sqlx::{PgPool, postgres::PgPoolOptions};

    use crate::snapshot::Snapshot;

    #[pgls_test_utils::db_test]
    async fn loads_the_variable_conflict_setting(test_db: PgPool) {
        let snapshot = Snapshot::load(&test_db).await.expect("the snapshot");
        // Unset unless PL/pgSQL is loaded in the session.
        assert!(
            matches!(
                snapshot.version.plpgsql_variable_conflict.as_deref(),
                None | Some("error")
            ),
            "{:?}",
            snapshot.version.plpgsql_variable_conflict
        );

        let options = test_db
            .connect_options()
            .as_ref()
            .clone()
            .options([("plpgsql.variable_conflict", "use_column")]);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("a connection with the setting");
        let snapshot = Snapshot::load(&pool).await.expect("the snapshot");
        pool.close().await;
        assert_eq!(
            snapshot.version.plpgsql_variable_conflict.as_deref(),
            Some("use_column")
        );
    }
}
