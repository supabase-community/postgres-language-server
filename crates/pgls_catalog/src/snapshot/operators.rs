#[cfg(feature = "db")]
use super::SnapshotItem;
use serde::{Deserialize, Serialize};
#[cfg(feature = "db")]
use sqlx::PgConnection;

use super::code::Code;
use crate::{Behavior, OperatorKind};

/// An operator present in pg_operator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PostgresOperator {
    pub oid: i64,
    pub schema: String,
    pub name: String,
    /// `prefix` or `infix`, from `pg_operator.oprkind`. Unknown for a postfix operator
    /// (Postgres 13 and older).
    pub kind: Code<OperatorKind>,
    pub left: i64,
    pub right: i64,
    pub result: i64,
    /// The volatility of the operator's function, `pg_proc.provolatile` of `oprcode`. Unknown
    /// for a shell operator and in snapshots from before it was loaded.
    #[serde(default)]
    pub volatility: Code<Behavior>,
}
#[cfg(feature = "db")]
impl SnapshotItem for PostgresOperator {
    type Item = PostgresOperator;
    async fn load(connection: &mut PgConnection) -> Result<Vec<Self::Item>, sqlx::Error> {
        sqlx::query_file_as!(PostgresOperator, "src/snapshot/queries/operators.sql")
            .fetch_all(connection)
            .await
    }
}
