use pgls_configuration::ConfigurationDiagnostic;
use pgls_configuration::diagnostics::CantLoadExtendFile;
use pgls_console::fmt::Bytes;
use pgls_console::markup;
use pgls_diagnostics::{
    Advices, Category, Diagnostic, DiagnosticTags, LogCategory, Severity, Visit, category,
};
use pgls_fs::FileSystemDiagnostic;
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt;
use std::fmt::{Debug, Display, Formatter};
use std::process::{ExitCode, Termination};
#[cfg(feature = "db")]
use tokio::task::JoinError;

/// Generic errors thrown during operations
#[derive(Deserialize, Diagnostic, Serialize)]
pub enum WorkspaceError {
    /// Error thrown when validating the configuration. Once deserialized, further checks have to be done.
    Configuration(ConfigurationDiagnostic),
    /// Error when trying to access the database
    DatabaseConnectionError(DatabaseConnectionError),
    /// Diagnostics emitted when querying the file system
    FileSystem(FileSystemDiagnostic),
    /// Thrown when we can't read a generic file
    CantReadFile(CantReadFile),
    /// The file does not exist in the [crate::Workspace]
    NotFound(NotFound),
    /// A request names a generation of the file's content that the [crate::Workspace] no longer
    /// has: the file was changed or closed since
    DocumentChanged(DocumentChanged),
    /// The project is not registered in the [crate::Workspace]
    NoProject(NoProject),
    /// Error emitted by the underlying transport layer for a remote Workspace
    TransportError(TransportError),
    /// Diagnostic raised when a file is protected
    ProtectedFile(ProtectedFile),
    /// Raised when there's an issue around the VCS integration
    Vcs(VcsDiagnostic),
    /// An internal error, e.g. a task that panicked or a schema that doesn't parse
    RuntimeError(RuntimeError),
    /// Error during formatting
    FormatError(FormatError),
}

impl WorkspaceError {
    pub fn cant_read_file(path: String) -> Self {
        Self::CantReadFile(CantReadFile { path })
    }

    pub fn not_found() -> Self {
        Self::NotFound(NotFound)
    }

    pub fn document_changed() -> Self {
        Self::DocumentChanged(DocumentChanged)
    }

    pub fn no_project() -> Self {
        Self::NoProject(NoProject)
    }

    pub fn protected_file(file_path: impl Into<String>) -> Self {
        Self::ProtectedFile(ProtectedFile {
            file_path: file_path.into(),
            verbose_advice: ProtectedFileAdvice,
        })
    }

    pub fn vcs_disabled() -> Self {
        Self::Vcs(VcsDiagnostic::DisabledVcs(DisabledVcs {}))
    }

    pub fn runtime(msg: &str) -> Self {
        Self::RuntimeError(RuntimeError {
            message: msg.into(),
        })
    }

    pub fn format_error(msg: impl Into<String>) -> Self {
        Self::FormatError(FormatError {
            message: msg.into(),
        })
    }
}

impl Error for WorkspaceError {}

impl Debug for WorkspaceError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl Display for WorkspaceError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Diagnostic::description(self, f)
    }
}

impl From<TransportError> for WorkspaceError {
    fn from(err: TransportError) -> Self {
        Self::TransportError(err)
    }
}

impl Termination for WorkspaceError {
    fn report(self) -> ExitCode {
        ExitCode::FAILURE
    }
}

impl From<FileSystemDiagnostic> for WorkspaceError {
    fn from(err: FileSystemDiagnostic) -> Self {
        Self::FileSystem(err)
    }
}

impl From<ConfigurationDiagnostic> for WorkspaceError {
    fn from(err: ConfigurationDiagnostic) -> Self {
        Self::Configuration(err)
    }
}

#[derive(Debug, Serialize, Deserialize)]
/// Error emitted by the underlying transport layer for a remote Workspace
pub enum TransportError {
    /// Error emitted by the transport layer if the connection was lost due to an I/O error
    ChannelClosed,
    /// Error emitted by the transport layer if a request timed out
    Timeout,
    /// Error caused by a serialization or deserialization issue
    SerdeError(String),
    /// Generic error type for RPC errors that can't be deserialized into RomeError
    RPCError(String),
}

impl Display for TransportError {
    fn fmt(&self, fmt: &mut Formatter) -> fmt::Result {
        self.description(fmt)
    }
}

impl Diagnostic for TransportError {
    fn category(&self) -> Option<&'static Category> {
        Some(category!("internalError/io"))
    }

    fn severity(&self) -> Severity {
        Severity::Error
    }

    fn description(&self, fmt: &mut Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::SerdeError(err) => write!(fmt, "serialization error: {err}"),
            TransportError::ChannelClosed => fmt.write_str(
                "a request to the remote workspace failed because the connection was interrupted",
            ),
            TransportError::Timeout => {
                fmt.write_str("the request to the remote workspace timed out")
            }
            TransportError::RPCError(err) => fmt.write_str(err),
        }
    }

    fn message(&self, fmt: &mut pgls_console::fmt::Formatter<'_>) -> std::io::Result<()> {
        match self {
            TransportError::SerdeError(err) => write!(fmt, "serialization error: {err}"),
            TransportError::ChannelClosed => fmt.write_str(
                "a request to the remote workspace failed because the connection was interrupted",
            ),
            TransportError::Timeout => {
                fmt.write_str("the request to the remote workspace timed out")
            }
            TransportError::RPCError(err) => fmt.write_str(err),
        }
    }
    fn tags(&self) -> DiagnosticTags {
        DiagnosticTags::INTERNAL
    }
}

#[derive(Debug, Deserialize, Diagnostic, Serialize)]
pub enum VcsDiagnostic {
    /// VCS is disabled
    DisabledVcs(DisabledVcs),
}

#[derive(Debug, Diagnostic, Serialize, Deserialize)]
#[diagnostic(
    category = "internalError/fs",
    severity = Warning,
    message = "Couldn't determine a directory for the VCS integration. VCS integration will be disabled."
)]
pub struct DisabledVcs {}

#[derive(Debug, Diagnostic, Serialize, Deserialize)]
#[diagnostic(
    category = "internalError/runtime",
    severity = Error,
    message(
        message({self.message}),
        description = "{message}"
    )
)]
pub struct RuntimeError {
    message: String,
}

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "format",
    severity = Error,
    message(
        message("Format error: "{self.message}),
        description = "Format error: {message}"
    )
)]
pub struct FormatError {
    pub message: String,
}

/// A PL/pgSQL body that the formatter leaves as written, and why. An information: the rest of the
/// statement is formatted.
#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "format",
    severity = Information,
    message(
        message("The PL/pgSQL body is left as written: "{self.reason}"."),
        description = "The PL/pgSQL body is left as written: {reason}."
    )
)]
pub struct PlpgsqlBodyLeftAsWritten {
    pub reason: String,
}

/// A `COPY … FROM STDIN` after which the formatter leaves the rest of the file as written, and
/// why. An information, like [`PlpgsqlBodyLeftAsWritten`].
#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "format",
    severity = Information,
    message(
        message("The rest of the file is left as written: "{self.reason}"."),
        description = "The rest of the file is left as written: {reason}."
    )
)]
pub struct RestOfFileLeftAsWritten {
    pub reason: String,
}

#[cfg(feature = "db")]
impl From<JoinError> for WorkspaceError {
    fn from(err: JoinError) -> Self {
        Self::RuntimeError(RuntimeError {
            message: err.to_string(),
        })
    }
}

impl From<VcsDiagnostic> for WorkspaceError {
    fn from(value: VcsDiagnostic) -> Self {
        Self::Vcs(value)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "database/connection",
    message(
        message("Database error: "{self.message}),
        description = "Database error: {message}"
    )
)]
pub struct DatabaseConnectionError {
    pub(crate) message: String,
    pub(crate) code: Option<String>,
    /// Whether the database could not be reached or refused the connection, as opposed to a
    /// query failing on a working connection. Only a connection failure puts the connection into
    /// the reconnect backoff.
    #[serde(default)]
    pub(crate) connection_failure: bool,
    /// Whether the connection failure is a refused connection: nothing listens at the address, which
    /// says so at once. It is tried again sooner than after other failures.
    #[serde(default)]
    pub(crate) refused: bool,
}

impl DatabaseConnectionError {
    /// The error message, e.g. the one Postgres sent.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether the database could not be reached or refused the connection, as opposed to a query
    /// failing on a working connection, e.g. for a missing permission.
    pub fn is_connection_failure(&self) -> bool {
        self.connection_failure
    }

    /// Whether the server rejected the login: 28P01 is a wrong password, 28000 e.g. a role that may
    /// not log in or an address that `pg_hba.conf` doesn't allow.
    #[cfg(feature = "db")]
    pub(crate) fn is_rejected_login(&self) -> bool {
        self.connection_failure && matches!(self.code.as_deref(), Some("28P01" | "28000"))
    }
}

#[cfg(feature = "db")]
impl From<sqlx::Error> for WorkspaceError {
    fn from(err: sqlx::Error) -> Self {
        let connection_failure = is_connection_failure(&err);
        let refused = matches!(
            &err,
            sqlx::Error::Io(error) if error.kind() == std::io::ErrorKind::ConnectionRefused
        );
        let db_err = err.as_database_error();
        if let Some(db_err) = db_err {
            Self::DatabaseConnectionError(DatabaseConnectionError {
                message: db_err.message().to_string(),
                code: db_err.code().map(|c| c.to_string()),
                connection_failure,
                refused,
            })
        } else {
            Self::DatabaseConnectionError(DatabaseConnectionError {
                message: err.to_string(),
                code: None,
                connection_failure,
                refused,
            })
        }
    }
}

/// Whether `err` means that the database could not be reached or refused the connection.
///
/// Any other error, such as a syntax error, a division by zero, or a missing permission, comes
/// from a query on a working connection.
#[cfg(feature = "db")]
pub(crate) fn is_connection_failure(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Configuration(_)
        | sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::Protocol(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => true,
        sqlx::Error::Database(err) => err.code().is_some_and(|code| {
            // Class 08 is a connection exception and class 28 a failed authentication. 3D000:
            // the database does not exist, 53300: too many connections, 57P03: the server is
            // starting up or shutting down.
            code.starts_with("08")
                || code.starts_with("28")
                || matches!(code.as_ref(), "3D000" | "53300" | "57P03")
        }),
        _ => false,
    }
}

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "internalError/fs",
    message = "The file does not exist in the workspace.",
    tags(INTERNAL)
)]
pub struct NotFound;

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "internalError/fs",
    message = "The file changed since the content the request is for.",
    tags(INTERNAL)
)]
pub struct DocumentChanged;

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "project",
    message = "The project is not registered in the workspace.",
    tags(INTERNAL)
)]
pub struct NoProject;

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "project",
    severity = Information,
    message(
        message("The file "<Emphasis>{self.file_path}</Emphasis>" is protected because is handled by another tool. We won't process it."),
        description = "The file {file_path} is protected because is handled by another tool. We won't process it.",
    ),
    tags(VERBOSE)
)]
pub struct ProtectedFile {
    #[location(resource)]
    pub file_path: String,

    #[verbose_advice]
    pub verbose_advice: ProtectedFileAdvice,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProtectedFileAdvice;

impl Advices for ProtectedFileAdvice {
    fn record(&self, visitor: &mut dyn Visit) -> std::io::Result<()> {
        visitor.record_log(LogCategory::Info, &markup! { "You can hide this diagnostic by using "<Emphasis>"--diagnostic-level=warn"</Emphasis>" to increase the diagnostic level shown by CLI." })
    }
}

#[derive(Debug, Serialize, Deserialize, Diagnostic)]
#[diagnostic(
    category = "internalError/fs",
    message(
        message("We couldn't read the following file, maybe for permissions reasons or it doesn't exist: "{self.path}),
        description = "We couldn't read the following file, maybe for permissions reasons or it doesn't exist: {path}"
    )
)]
pub struct CantReadFile {
    #[location(resource)]
    path: String,
}

/// The diagnostic of a file larger than `files.maxSize`, which is neither split nor parsed.
#[derive(Debug, Serialize, Deserialize)]
pub struct FileTooLarge {
    pub(crate) size: usize,
    pub(crate) limit: usize,
}

impl Diagnostic for FileTooLarge {
    fn category(&self) -> Option<&'static Category> {
        Some(category!("internalError/fs"))
    }

    fn severity(&self) -> Severity {
        Severity::Warning
    }

    fn message(&self, fmt: &mut pgls_console::fmt::Formatter<'_>) -> std::io::Result<()> {
        fmt.write_markup(
            markup!{
                "The size of the file is "{Bytes(self.size)}", which exceeds the configured maximum of "{Bytes(self.limit)}" for this project. The file is not checked.
Use the `files.maxSize` configuration to change the maximum size of files processed, or `files.ignore` to ignore the file."
            }
        )
    }

    fn description(&self, fmt: &mut Formatter<'_>) -> fmt::Result {
        write!(
            fmt,
            "The size of the file is {}, which exceeds the configured maximum of {} for this project. The file is not checked.\n\
             Use the `files.maxSize` configuration to change the maximum size of files processed, or `files.ignore` to ignore the file.",
            Bytes(self.size),
            Bytes(self.limit)
        )
    }
}

impl From<CantLoadExtendFile> for WorkspaceError {
    fn from(value: CantLoadExtendFile) -> Self {
        WorkspaceError::Configuration(ConfigurationDiagnostic::CantLoadExtendFile(value))
    }
}

#[cfg(test)]
mod tests {
    use pgls_console::StdDisplay;
    use pgls_diagnostics::PrintDiagnostic;

    use super::WorkspaceError;

    /// The CLI prints the message and the WASM build shows the description, so both carry the
    /// cause the caller passed.
    #[test]
    fn a_runtime_error_shows_its_message() {
        let error = WorkspaceError::runtime("Invalid schema JSON: expected value at line 1");

        let printed = StdDisplay(PrintDiagnostic::simple(&error)).to_string();
        assert!(
            printed.contains("Invalid schema JSON: expected value at line 1"),
            "{printed}"
        );
        assert_eq!(
            error.to_string(),
            "Invalid schema JSON: expected value at line 1"
        );
    }
}
