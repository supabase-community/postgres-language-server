#[cfg(feature = "db")]
use sqlx::PgConnection;

#[cfg(feature = "db")]
use super::SnapshotItem;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Index {
    pub id: i64,
    pub schema: String,
    pub name: String,
    pub table_name: String,
    /// The columns of the table that the index uses: those of its keys and `INCLUDE` list, and
    /// those its expressions and predicate reference. Dropping any of them drops the index.
    /// `None` if we don't know them: for the index of an exclusion constraint with expressions or
    /// a predicate, whose columns make `DROP COLUMN` fail without `CASCADE`, and for an index
    /// the file created whose columns the catalog doesn't know.
    pub columns: Option<Vec<String>>,
}

#[cfg(feature = "db")]
impl SnapshotItem for Index {
    type Item = Index;

    async fn load(connection: &mut PgConnection) -> Result<Vec<Index>, sqlx::Error> {
        sqlx::query_file_as!(Index, "src/snapshot/queries/indexes.sql")
            .fetch_all(connection)
            .await
    }
}
