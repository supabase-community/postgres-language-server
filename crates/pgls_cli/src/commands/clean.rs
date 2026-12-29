use crate::CliDiagnostic;
use std::fs::{create_dir_all, remove_dir_all};
use std::io::ErrorKind;
use std::path::PathBuf;

/// Runs the clean command: empties the log folder, which may not exist yet.
pub(crate) fn clean() -> Result<(), CliDiagnostic> {
    let logs_path = pgls_env::PGLS_LOG_PATH.value().map_or_else(
        || pgls_fs::ensure_cache_dir().join("pgls-logs"),
        PathBuf::from,
    );
    match remove_dir_all(&logs_path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => create_dir_all(&logs_path)?,
    }
    Ok(())
}
