use pgls_configuration::removed::RemovedFlag;
use pgls_console::markup;
use pgls_diagnostics::adapters::IoError;
use pgls_diagnostics::{
    Advices, Category, Diagnostic, Error, LogCategory, MessageAndDescription, Severity, Visit,
    category,
};
use pgls_line_index::LineIndex;
use pgls_text_edit::TextEdit;
use pgls_text_size::TextRange;
use pgls_workspace::WorkspaceError;
use pgls_workspace::features::format::PullFormattingResult;
use std::fmt::{self, Formatter};
use std::path::Path;
use std::process::{ExitCode, Termination};
use std::{env::current_exe, fmt::Debug};

fn command_name() -> String {
    current_exe()
        .ok()
        .and_then(|path| Some(path.file_name()?.to_str()?.to_string()))
        .unwrap_or_else(|| String::from("postgres-language-server"))
}

/// A diagnostic that is emitted when running Postgres Language Server via CLI.
///
/// When displaying the diagnostic,
#[derive(Debug, Diagnostic)]
pub enum CliDiagnostic {
    /// Returned when the value of a command line argument could not be parsed
    ParseError(ParseDiagnostic),
    /// Returned when a required argument is not present in the command line
    MissingArgument(MissingArgument),
    /// Returned when a subcommand is called with an unsupported combination of arguments
    IncompatibleArguments(IncompatibleArguments),
    /// Returned when an argument is used without the one it needs
    RequiredArgument(RequiredArgument),
    /// Returned when `--staged` or `--changed` is used outside a git repository
    GitRepositoryRequired(GitRepositoryRequired),
    /// Returned by a traversal command when error diagnostics were emitted
    CheckError(CheckError),
    /// Wrapper for an underlying pglt-service error
    WorkspaceError(WorkspaceError),
    /// Wrapper for an underlying `std::io` error
    IoError(IoDiagnostic),
    /// The daemon is not running
    ServerNotRunning(ServerNotRunning),
    /// The end configuration (`postgres-language-server.jsonc` + other options) is incompatible with the command
    IncompatibleEndConfiguration(IncompatibleEndConfiguration),
    /// No files processed during the file system traversal
    NoFilesWereProcessed(NoFilesWereProcessed),
    /// Emitted when there's an error emitted when using stdin mode
    Stdin(StdinDiagnostic),
    /// An environment variable is set under the name it had before 1.0
    RemovedEnvVariable(RemovedEnvVariable),
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
)]
pub struct ParseDiagnostic {
    #[message]
    #[description]
    message: MessageAndDescription,
    #[source]
    source: Option<Error>,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
    message(
        description = "Unrecognized option {argument}",
        message("Missing argument "<Emphasis>{self.argument}</Emphasis>)
    ),
)]
pub struct MissingArgument {
    argument: String,
    #[advice]
    advice: CliAdvice,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
    message(
        description = "The argument {argument} needs {required_argument}",
        message("The argument "<Emphasis>{self.argument}</Emphasis>" needs "<Emphasis>{self.required_argument}</Emphasis>)
    )
)]
pub struct RequiredArgument {
    argument: String,
    required_argument: String,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
    message(
        description = "Incompatible arguments {first_argument} and {second_argument}",
        message("Incompatible arguments "<Emphasis>{self.first_argument}</Emphasis>" and "<Emphasis>{self.second_argument}</Emphasis>)
    )
)]
pub struct IncompatibleArguments {
    first_argument: String,
    second_argument: String,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
    message(
        description = "{argument} needs a git repository, but {directory} is not inside one.",
        message(<Emphasis>{self.argument}</Emphasis>" needs a git repository, but "{self.directory}" is not inside one.")
    )
)]
pub struct GitRepositoryRequired {
    argument: String,
    directory: String,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    severity = Error,
)]
pub struct CheckError {
    #[category]
    category: &'static Category,

    #[message]
    message: MessageAndDescription,
}

/// The configured database could not be used, so the checks that need it did not run.
#[derive(Debug, Diagnostic)]
#[diagnostic(category = "database/connection", severity = Error)]
pub(crate) struct DatabaseUnavailable {
    #[message]
    #[description]
    message: MessageAndDescription,

    #[advice]
    advice: DatabaseUnavailableAdvice,
}

impl DatabaseUnavailable {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: MessageAndDescription::from(message.into()),
            advice: DatabaseUnavailableAdvice,
        }
    }
}

#[derive(Debug)]
struct DatabaseUnavailableAdvice;

impl Advices for DatabaseUnavailableAdvice {
    fn record(&self, visitor: &mut dyn Visit) -> std::io::Result<()> {
        visitor.record_log(
            LogCategory::Info,
            &markup! {
                "The checks that need the database were skipped. Fix the connection settings, or pass "<Emphasis>"--disable-db"</Emphasis>" or set "<Emphasis>"db.disableConnection"</Emphasis>" to check without a database."
            },
        )
    }
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "internalError/io",
    severity = Error,
    message = "Errors occurred while executing I/O operations."
)]
pub struct IoDiagnostic {
    #[source]
    source: Option<Error>,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "internalError/io",
    severity = Error,
    message(
        description = "No running instance of the daemon server was found.{hint}",
        message("No running instance of the daemon server was found."{self.hint})
    )
)]
pub struct ServerNotRunning {
    hint: &'static str,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "flags/invalid",
    severity = Error,
    message(
        description = "The environment variable {removed} was removed in 1.0. Set {replacement} instead.",
        message("The environment variable "<Emphasis>{self.removed}</Emphasis>" was removed in 1.0. Set "<Emphasis>{self.replacement}</Emphasis>" instead.")
    )
)]
pub struct RemovedEnvVariable {
    removed: &'static str,
    replacement: &'static str,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "internalError/io",
    severity = Error,
    message(
        description = "The combination of configuration and arguments is invalid: \n{reason}",
        message("The combination of configuration and arguments is invalid: \n"{{&self.reason}})
    )
)]
pub struct IncompatibleEndConfiguration {
    reason: String,
}

#[derive(Debug, Diagnostic)]
#[diagnostic(
    category = "internalError/io",
    severity = Error,
    message = "No files were processed in the specified paths."
)]
pub struct NoFilesWereProcessed;

/// Advices for the [CliDiagnostic]
#[derive(Debug, Default)]
struct CliAdvice {
    /// Used to print the help command
    sub_command: String,
}

impl CliAdvice {
    fn new_with_help(sub_command: impl Into<String>) -> Self {
        Self {
            sub_command: sub_command.into(),
        }
    }
}

impl Advices for CliAdvice {
    fn record(&self, visitor: &mut dyn Visit) -> std::io::Result<()> {
        let command_name = command_name();
        let help_sub_command = format!("{} {} --help", command_name, self.sub_command);
        visitor.record_log(
            LogCategory::Info,
            &markup! { "Type the following command for more information" },
        )?;
        visitor.record_command(&help_sub_command)?;

        Ok(())
    }
}

impl CliDiagnostic {
    /// Returned when a subcommand is called with an unsupported combination of arguments
    pub fn incompatible_arguments(
        first_argument: impl Into<String>,
        second_argument: impl Into<String>,
    ) -> Self {
        Self::IncompatibleArguments(IncompatibleArguments {
            first_argument: first_argument.into(),
            second_argument: second_argument.into(),
        })
    }

    /// Emitted when `argument` was given without `required_argument`
    pub fn required_argument(
        argument: impl Into<String>,
        required_argument: impl Into<String>,
    ) -> Self {
        Self::RequiredArgument(RequiredArgument {
            argument: argument.into(),
            required_argument: required_argument.into(),
        })
    }

    /// Emitted when `argument` asks git for files, but `directory` is not inside a git repository
    pub fn git_repository_required(argument: impl Into<String>, directory: &Path) -> Self {
        Self::GitRepositoryRequired(GitRepositoryRequired {
            argument: argument.into(),
            directory: directory.display().to_string(),
        })
    }

    /// To throw when there's been an error while parsing an argument
    pub fn parse_sql_error(message: String) -> Self {
        Self::ParseError(ParseDiagnostic {
            source: None,
            message: MessageAndDescription::from(message),
        })
    }

    /// Returned when the command line uses a flag that was removed, see [`RemovedFlag`]
    pub fn removed_flag(flag: &RemovedFlag) -> Self {
        Self::ParseError(ParseDiagnostic {
            source: None,
            message: MessageAndDescription::from(flag.message()),
        })
    }

    /// Returned when a required argument is not present in the command line
    pub fn missing_argument(argument: impl Into<String>, subcommand: impl Into<String>) -> Self {
        Self::MissingArgument(MissingArgument {
            argument: argument.into(),
            advice: CliAdvice::new_with_help(subcommand),
        })
    }

    /// When no files were processed while traversing the file system
    pub fn no_files_processed() -> Self {
        Self::NoFilesWereProcessed(NoFilesWereProcessed)
    }

    /// When there's been error inside the workspace
    pub fn workspace_error(error: WorkspaceError) -> Self {
        Self::WorkspaceError(error)
    }

    /// An I/O error
    pub fn io_error(error: std::io::Error) -> Self {
        Self::IoError(IoDiagnostic {
            source: Some(Error::from(IoError::from(error))),
        })
    }

    /// Emitted when errors were emitted while running `check` command
    pub fn check_error(category: &'static Category) -> Self {
        Self::CheckError(CheckError {
            category,
            message: MessageAndDescription::from(
                markup! {
                    "Some "<Emphasis>"errors"</Emphasis>" were emitted while "<Emphasis>"running checks"</Emphasis>"."
                }
                .to_owned(),
            ),
        })
    }

    /// Emitted when warnings were emitted while running `check` command
    pub fn check_warnings(category: &'static Category) -> Self {
        Self::CheckError(CheckError {
            category,
            message: MessageAndDescription::from(
                markup! {
                    "Some "<Emphasis>"warnings"</Emphasis>" were emitted while "<Emphasis>"running checks"</Emphasis>"."
                }
                .to_owned(),
            ),
        })
    }

    pub fn stdin() -> Self {
        Self::Stdin(StdinDiagnostic::default())
    }

    /// Emitted when no server is running that the command can use. `is_other_running` if one is
    /// that was started in another context.
    pub fn server_not_running(is_other_running: bool) -> Self {
        let hint = if is_other_running {
            " One is running, but it was started in another folder, with another configuration path or \
             with other environment variables (`DATABASE_URL`, `PGHOST`, ...), so it could use another \
             database. Run `start` with the same ones, or the command without `--use-server`."
        } else {
            ""
        };
        Self::ServerNotRunning(ServerNotRunning { hint })
    }

    /// Emitted when the environment variable `removed`, the name of `replacement` before 1.0,
    /// is set
    pub fn removed_env_variable(removed: &'static str, replacement: &'static str) -> Self {
        Self::RemovedEnvVariable(RemovedEnvVariable {
            removed,
            replacement,
        })
    }

    /// Emitted when the end configuration (`postgres-language-server.jsonc` file + CLI arguments + LSP configuration)
    /// results in a combination of options that doesn't allow to run the command correctly.
    ///
    /// A reason needs to be provided
    pub fn incompatible_end_configuration(reason: impl Into<String>) -> Self {
        Self::IncompatibleEndConfiguration(IncompatibleEndConfiguration {
            reason: reason.into(),
        })
    }
}

impl From<WorkspaceError> for CliDiagnostic {
    fn from(error: WorkspaceError) -> Self {
        CliDiagnostic::workspace_error(error)
    }
}

impl From<std::io::Error> for CliDiagnostic {
    fn from(error: std::io::Error) -> Self {
        CliDiagnostic::io_error(error)
    }
}

impl Termination for CliDiagnostic {
    fn report(self) -> ExitCode {
        let severity = self.severity();
        if severity >= Severity::Error {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }
}

#[derive(Debug, Default, Diagnostic)]
#[diagnostic(
    severity = Error,
    category = "stdin",
    message = "The contents aren't fixed. Use the `--fix` flag to fix them."
)]
pub struct StdinDiagnostic {}

#[derive(Debug)]
pub(crate) struct FormatDiffDiagnostic {
    pub file_name: String,
    pub diff: TextEdit,
    /// The zero-based line the diff starts at.
    pub start_line: u32,
    /// Whether the diff covers one statement rather than the whole file.
    pub statement: bool,
}

impl FormatDiffDiagnostic {
    /// The diffs that `format` shows for a file without `--write`: one per changed statement, or
    /// one of the whole file when only the blank lines between statements change.
    pub(crate) fn of_file(file_name: &str, result: &PullFormattingResult) -> Vec<Self> {
        // Lines end at `\n`, `\r\n` and a lone `\r`, like in the diagnostics' line numbers. One
        // index for all the statements: counting the lines before each one is quadratic.
        let line_index = LineIndex::new(&result.original);
        let mut diffs: Vec<Self> = result
            .statements
            .iter()
            .map(|stmt| {
                let start_line = line_index
                    .line_col(stmt.range.start())
                    .map_or(0, |line_col| line_col.line);
                Self {
                    file_name: file_name.to_string(),
                    diff: TextEdit::from_unicode_words(&stmt.original, &stmt.formatted),
                    start_line,
                    statement: true,
                }
            })
            .collect();

        // Only the blank lines between statements change: show the whole file.
        if result.statements.is_empty() && result.original != result.formatted {
            diffs.push(Self {
                file_name: file_name.to_string(),
                diff: TextEdit::from_unicode_words(&result.original, &result.formatted),
                start_line: 0,
                statement: false,
            });
        }
        diffs
    }

    /// The header names the line, because a diff of a single line is printed without line
    /// numbers, and in a large file it couldn't be found otherwise.
    fn message_text(&self) -> String {
        if self.statement {
            format!(
                "Statement at line {} could be formatted using `--write`",
                self.start_line + 1
            )
        } else {
            "File could be formatted using `--write`".to_string()
        }
    }
}

impl Diagnostic for FormatDiffDiagnostic {
    fn category(&self) -> Option<&'static Category> {
        Some(category!("format"))
    }

    fn severity(&self) -> Severity {
        Severity::Error
    }

    fn location(&self) -> pgls_diagnostics::Location<'_> {
        pgls_diagnostics::Location::builder()
            .resource(&self.file_name)
            .build()
    }

    fn description(&self, fmt: &mut Formatter<'_>) -> fmt::Result {
        fmt.write_str(&self.message_text())
    }

    fn message(&self, fmt: &mut pgls_console::fmt::Formatter<'_>) -> std::io::Result<()> {
        fmt.write_str(&self.message_text())
    }

    fn advices(&self, visitor: &mut dyn Visit) -> std::io::Result<()> {
        visitor.record_diff_with_offset(&self.diff, self.start_line)
    }
}

/// What `migrate` reports about a file: a change that `--write` makes, or something it doesn't
/// rewrite.
#[derive(Debug)]
pub(crate) struct MigrateDiagnostic {
    pub file_name: Option<String>,
    pub span: Option<TextRange>,
    pub message: String,
    pub severity: Severity,
    /// The change of the file without `--write`.
    pub diff: Option<TextEdit>,
}

impl MigrateDiagnostic {
    /// The change that `--write` makes to the file.
    pub(crate) fn diff(file_name: &str, message: impl Into<String>, old: &str, new: &str) -> Self {
        Self {
            file_name: Some(file_name.to_string()),
            span: None,
            message: message.into(),
            severity: Severity::Error,
            diff: (old != new).then(|| TextEdit::from_unicode_words(old, new)),
        }
    }

    /// Something that `migrate` doesn't rewrite, which the user has to change.
    pub(crate) fn manual(file_name: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            file_name: file_name.map(str::to_string),
            span: None,
            message: message.into(),
            severity: Severity::Warning,
            diff: None,
        }
    }

    /// What the user should know about a change.
    pub(crate) fn note(file_name: &str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Information,
            ..Self::manual(Some(file_name), message)
        }
    }
}

impl Diagnostic for MigrateDiagnostic {
    fn category(&self) -> Option<&'static Category> {
        Some(category!("migrate"))
    }

    fn severity(&self) -> Severity {
        self.severity
    }

    fn location(&self) -> pgls_diagnostics::Location<'_> {
        pgls_diagnostics::Location::builder()
            .resource(&self.file_name)
            .span(&self.span)
            .build()
    }

    fn description(&self, fmt: &mut Formatter<'_>) -> fmt::Result {
        fmt.write_str(&self.message)
    }

    fn message(&self, fmt: &mut pgls_console::fmt::Formatter<'_>) -> std::io::Result<()> {
        fmt.write_str(&self.message)
    }

    fn advices(&self, visitor: &mut dyn Visit) -> std::io::Result<()> {
        match &self.diff {
            Some(diff) => visitor.record_diff_with_offset(diff, 0),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod test {
    use crate::CliDiagnostic;
    use crate::diagnostics::FormatDiffDiagnostic;
    use pgls_test_utils::scaling::{CpuTime, LinearTime};
    use pgls_text_size::{TextRange, TextSize};
    use pgls_workspace::features::format::{PullFormattingResult, StatementFormatResult};

    #[test]
    fn the_diffs_of_a_file_take_linear_time() {
        // A file where `format` changes every statement, as the workspace returns it.
        let original = "select   1;";
        let formatted = "select 1;";
        LinearTime::new(
            "the diffs of a file where every statement changes",
            |repeats| {
                let line = original.len() + "\n".len();
                PullFormattingResult {
                    original: format!("{original}\n").repeat(repeats),
                    formatted: format!("{formatted}\n").repeat(repeats),
                    statements: (0..repeats)
                        .map(|i| StatementFormatResult {
                            original: original.to_string(),
                            formatted: formatted.to_string(),
                            range: TextRange::at(
                                TextSize::try_from(i * line).unwrap_or_default(),
                                TextSize::of(original),
                            ),
                            formatted_range: TextRange::at(
                                TextSize::try_from(i * (formatted.len() + 1)).unwrap_or_default(),
                                TextSize::of(formatted),
                            ),
                        })
                        .collect(),
                    diagnostics: Vec::new(),
                }
            },
            |result| {
                let start = CpuTime::now();
                let diffs = FormatDiffDiagnostic::of_file("file.sql", result);
                let elapsed = start.elapsed();
                assert_eq!(diffs.len(), result.statements.len());
                assert_eq!(
                    diffs.last().map(|diff| diff.start_line as usize + 1),
                    Some(result.statements.len()),
                );
                elapsed
            },
        )
        .assert();
    }

    #[test]
    fn termination_diagnostic_size() {
        assert_eq!(
            std::mem::size_of::<CliDiagnostic>(),
            96,
            "you successfully decreased the size of the diagnostic!"
        )
    }
}
