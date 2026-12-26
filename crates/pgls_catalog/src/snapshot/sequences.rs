#[cfg(feature = "db")]
use sqlx::PgConnection;

#[cfg(feature = "db")]
use super::SnapshotItem;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Sequence {
    pub id: i64,
    pub schema: String,
    pub name: String,
}

#[cfg(feature = "db")]
impl SnapshotItem for Sequence {
    type Item = Sequence;

    async fn load(connection: &mut PgConnection) -> Result<Vec<Sequence>, sqlx::Error> {
        sqlx::query_file_as!(Sequence, "src/snapshot/queries/sequences.sql")
            .fetch_all(connection)
            .await
    }
}
