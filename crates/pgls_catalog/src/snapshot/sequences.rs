#[cfg(feature = "db")]
use super::{SnapshotItem, load::Rows};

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

    async fn load(rows: &mut Rows<'_>) -> Result<Vec<Sequence>, sqlx::Error> {
        rows.fetch_all(sqlx::query_file_as!(
            Sequence,
            "src/snapshot/queries/sequences.sql"
        ))
        .await
    }
}
