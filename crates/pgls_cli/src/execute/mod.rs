mod config;
mod diagnostics;
mod process_file;
mod stdin;
mod walk;

pub(crate) use config::{ConnectionCheck, ExecutionConfig, ExecutionMode};
pub(crate) use stdin::absolute_stdin_path;

use crate::reporter::Report;
use crate::{CliDiagnostic, CliSession};
use std::ffi::OsString;
use std::path::PathBuf;

pub(crate) fn run_files(
    session: &mut CliSession,
    config: &ExecutionConfig,
    paths: Vec<OsString>,
) -> Result<Report, CliDiagnostic> {
    walk::traverse(session, config, paths)
}

pub(crate) struct StdinPayload {
    pub path: PathBuf,
    pub content: String,
}

/// Checks or formats the code piped to stdin and prints the result to stdout. Its diagnostics
/// are printed to stderr; the report counts them for the exit code of the command.
pub(crate) fn run_stdin(
    session: &mut CliSession,
    config: &ExecutionConfig,
    payload: StdinPayload,
) -> Result<Report, CliDiagnostic> {
    stdin::process(session, config, payload)
}
