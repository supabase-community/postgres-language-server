use std::sync::Arc;

use pgls_catalog::Snapshot;

use crate::WorkspaceError;
#[cfg(feature = "db")]
use crate::diagnostics::DatabaseConnectionError;

/// What a request got when it asked for the catalog of its file.
#[derive(Debug)]
pub(super) enum Acquisition {
    /// The catalog, with every schema change that the workspace knew of when it was loaded.
    Ready(Arc<Snapshot>),
    /// There is no database to ask: connections are disabled, or the settings can't be read.
    Disabled,
    /// The connection failed recently, and isn't tried again until its backoff ends.
    #[cfg(feature = "db")]
    BackedOff(DatabaseConnectionError),
    /// The load failed, or its queries did recently.
    #[cfg(feature = "db")]
    Failed(WorkspaceError),
    /// The request stopped waiting: the load took too long, the schema kept changing, or the
    /// request was cancelled.
    #[cfg(feature = "db")]
    Loading,
}

impl Acquisition {
    /// The catalog of `schema_file` if the database has none.
    pub(super) fn or_schema_file(self, schema_file: Option<Arc<Snapshot>>) -> Self {
        let Some(schema_file) = schema_file else {
            return self;
        };
        match self {
            Self::Ready(catalog) => return Self::Ready(catalog),
            Self::Disabled => {}
            #[cfg(feature = "db")]
            Self::BackedOff(error) => {
                tracing::debug!(
                    "Using the schema file, as the database can't be used: {}",
                    error.message
                );
            }
            #[cfg(feature = "db")]
            Self::Failed(error) => {
                tracing::debug!("Using the schema file, as the database can't be used: {error}");
            }
            #[cfg(feature = "db")]
            Self::Loading => {
                tracing::debug!("Using the schema file, as the database schema is still loading");
            }
        }
        Self::Ready(schema_file)
    }

    /// The catalog, or none without a database. A database that failed recently counts as none:
    /// the request that found it reported the error.
    pub(super) fn skipping_backoff(self) -> Result<Option<Arc<Snapshot>>, WorkspaceError> {
        match self {
            #[cfg(feature = "db")]
            Self::BackedOff(_) => Ok(None),
            acquired => acquired.reporting_backoff(),
        }
    }

    /// Like [`Self::skipping_backoff`], but fails if the database failed recently, for requests
    /// whose client asks again once the database works.
    pub(super) fn reporting_backoff(self) -> Result<Option<Arc<Snapshot>>, WorkspaceError> {
        match self {
            Self::Ready(catalog) => Ok(Some(catalog)),
            Self::Disabled => Ok(None),
            #[cfg(feature = "db")]
            Self::BackedOff(error) => Err(WorkspaceError::DatabaseConnectionError(error)),
            #[cfg(feature = "db")]
            Self::Failed(error) => Err(error),
            #[cfg(feature = "db")]
            Self::Loading => Err(WorkspaceError::DatabaseConnectionError(
                DatabaseConnectionError {
                    message: "The database schema is still loading.".to_string(),
                    code: None,
                    connection_failure: false,
                    refused: false,
                },
            )),
        }
    }
}
