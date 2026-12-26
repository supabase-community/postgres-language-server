#[cfg(feature = "db")]
use super::SnapshotItem;
use serde::{Deserialize, Serialize};
#[cfg(feature = "db")]
use sqlx::PgConnection;

use super::code::Code;
use crate::{CastMethod, typing::CoercionContext};

/// A cast present in pg_cast.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PostgresCast {
    pub source: i64,
    pub target: i64,
    /// `pg_cast.castcontext`.
    pub context: Code<CoercionContext>,
    /// `pg_cast.castmethod`.
    pub method: Code<CastMethod>,
}
#[cfg(feature = "db")]
impl SnapshotItem for PostgresCast {
    type Item = PostgresCast;
    async fn load(connection: &mut PgConnection) -> Result<Vec<Self::Item>, sqlx::Error> {
        sqlx::query_file_as!(PostgresCast, "src/snapshot/queries/casts.sql")
            .fetch_all(connection)
            .await
    }
}
