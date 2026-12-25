use crate::changed::{get_changed_files, get_staged_files};
use crate::cli_options::{CliOptions, CliReporter, ColorsArg, cli_options};
use crate::execute::StdinPayload;
use crate::reporter::Report;
use crate::{CliDiagnostic, LoggingLevel, VERSION};
use bpaf::Bpaf;
use pgls_configuration::{
    PartialConfiguration, RuleSelector, partial_configuration,
    templating::{PartialTemplatingConfiguration, partial_templating_configuration},
};
use pgls_console::{Console, ConsoleExt, markup};
use pgls_diagnostics::{Category, Error, PrintDiagnostic};
use pgls_fs::{FileSystem, normalize_path};
use pgls_workspace::DynRef;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
pub(crate) mod check;
pub(crate) mod clean;
pub(crate) mod daemon;
pub(crate) mod dblint;
pub(crate) mod format;
pub(crate) mod init;
pub(crate) mod migrate;
pub(crate) mod parse;
pub(crate) mod schema_export;
pub(crate) mod version;

#[derive(Debug, Clone, Bpaf)]
#[bpaf(options, version(VERSION))]
#[allow(
    clippy::large_enum_variant,
    reason = "parsed once per run, so boxing the large commands saves nothing"
)]
/// Postgres Language Server official CLI. Use it to check the health of your project or run it to check single files.
pub enum PgLSCommand {
    /// Shows the version information and quit.
    #[bpaf(command)]
    Version(#[bpaf(external(cli_options), hide_usage)] CliOptions),

    /// Lints your database schema.
    #[bpaf(command)]
    Dblint {
        #[bpaf(external(partial_configuration), hide_usage, optional)]
        configuration: Option<PartialConfiguration>,

        #[bpaf(external, hide_usage)]
        cli_options: CliOptions,
    },

    /// Runs everything to the requested files.
    #[bpaf(command)]
    Check {
        #[bpaf(external(partial_configuration), hide_usage, optional)]
        configuration: Option<PartialConfiguration>,

        #[bpaf(external, hide_usage)]
        cli_options: CliOptions,

        /// Use this option when you want to check code piped from `stdin`. The code is printed to
        /// `stdout`, with the fixes applied if `--fix` is set, and the diagnostics to `stderr`.
        ///
        /// The file doesn't need to exist on disk. Its path is used to apply the configuration and
        /// to label the diagnostics.
        ///
        /// Example: `echo 'drop table users;' | postgres-language-server check --stdin-file-path=test.sql`
        #[bpaf(long("stdin-file-path"), argument("PATH"), hide_usage)]
        stdin_file_path: Option<String>,

        /// When set to true, only the files that have been staged (the ones prepared to be committed)
        /// will be linted. This option should be used when working locally.
        #[bpaf(long("staged"), switch)]
        staged: bool,

        /// When set to true, only the files that have been changed compared to your `defaultBranch`
        /// configuration will be linted. This option should be used in CI environments.
        #[bpaf(long("changed"), switch)]
        changed: bool,

        /// Use this to specify the base branch to compare against when you're using the --changed
        /// flag and the `defaultBranch` is not set in your `postgres-language-server.jsonc`
        #[bpaf(long("since"), argument("REF"))]
        since: Option<String>,

        /// Apply the safe fixes of the lint rules and write the files.
        #[bpaf(long("fix"), switch)]
        fix: bool,

        /// Also apply the unsafe fixes, which may change what a statement does. Implies `--fix`.
        #[bpaf(long("unsafe"), switch)]
        unsafe_: bool,

        /// Only run the given lint rule or group, e.g. `--only=requireConcurrentIndexCreation` or
        /// `--only=style`, or every lint rule with `--only=lint`, also if the configuration
        /// disables it. Can be repeated. With `--fix`, only its fixes are applied.
        #[bpaf(long("only"), argument("GROUP|RULE"))]
        only: Vec<RuleSelector>,

        /// Skip the given lint rule or group, e.g. `--skip=preferRobustStmts`. Can be repeated.
        #[bpaf(long("skip"), argument("GROUP|RULE"))]
        skip: Vec<RuleSelector>,

        /// Single file, single path or list of paths
        #[bpaf(positional("PATH"), many)]
        paths: Vec<OsString>,
    },

    /// Formats the requested files.
    #[bpaf(command)]
    Format {
        #[bpaf(external(partial_configuration), hide_usage, optional)]
        configuration: Option<PartialConfiguration>,

        #[bpaf(external, hide_usage)]
        cli_options: CliOptions,

        /// Write formatted output back to files
        #[bpaf(long("write"), switch)]
        write: bool,

        /// Use this option when you want to format code piped from `stdin`, and print the output to `stdout`.
        ///
        /// The file doesn't need to exist on disk. The path is used to resolve the configuration
        /// (e.g. ignored files) and to label diagnostics, which are printed to `stderr`.
        ///
        /// Example: `echo 'select 1' | postgres-language-server format --stdin-file-path=test.sql`
        #[bpaf(long("stdin-file-path"), argument("PATH"), hide_usage)]
        stdin_file_path: Option<String>,

        /// When set to true, only the files that have been staged (the ones prepared to be committed)
        /// will be formatted. This option should be used when working locally.
        #[bpaf(long("staged"), switch)]
        staged: bool,

        /// When set to true, only the files that have been changed compared to your `defaultBranch`
        /// configuration will be formatted. This option should be used in CI environments.
        #[bpaf(long("changed"), switch)]
        changed: bool,

        /// Use this to specify the base branch to compare against when you're using the --changed
        /// flag and the `defaultBranch` is not set in your `postgres-language-server.jsonc`
        #[bpaf(long("since"), argument("REF"))]
        since: Option<String>,

        /// Single file, single path or list of paths
        #[bpaf(positional("PATH"), many)]
        paths: Vec<OsString>,
    },

    /// Migrates the configuration and suppression comments to 1.0. Without `--write`, shows the diff.
    #[bpaf(command)]
    Migrate {
        #[bpaf(external, hide_usage)]
        cli_options: CliOptions,

        /// Write the changes to the files.
        #[bpaf(long("write"), switch)]
        write: bool,

        /// Single file, single path or list of paths
        #[bpaf(positional("PATH"), many)]
        paths: Vec<OsString>,
    },

    /// Starts the daemon server process.
    #[bpaf(command)]
    Start {
        #[bpaf(external(log_options), hide_usage)]
        log_options: LogOptions,

        /// Allows to set a custom file path to the configuration file,
        /// or a custom directory path to find `postgres-language-server.jsonc`
        #[bpaf(env("PGLS_CONFIG_PATH"), long("config-path"), argument("PATH"))]
        config_path: Option<PathBuf>,
    },

    /// Stops the daemon server process.
    #[bpaf(command)]
    Stop,

    /// Bootstraps a new project. Creates a configuration file with some defaults.
    #[bpaf(command)]
    Init,

    /// Acts as a server for the Language Server Protocol over stdin/stdout.
    #[bpaf(command("lsp-proxy"))]
    LspProxy {
        #[bpaf(external(log_options), hide_usage)]
        log_options: LogOptions,

        /// Allows to set a custom file path to the configuration file,
        /// or a custom directory path to find `postgres-language-server.jsonc`
        #[bpaf(env("PGLS_CONFIG_PATH"), long("config-path"), argument("PATH"))]
        config_path: Option<PathBuf>,
        /// Bogus argument to make the command work with vscode-languageclient
        #[bpaf(long("stdio"), hide, hide_usage, switch)]
        stdio: bool,
    },

    /// Parses a SQL file (or standard input) and writes the parse tree as a protobuf `ParseResult` message.
    #[bpaf(command)]
    Parse {
        #[bpaf(external(partial_templating_configuration), hide_usage, optional)]
        templating: Option<PartialTemplatingConfiguration>,

        /// Set the file path to the configuration file, or the directory path to find
        /// `postgres-language-server.jsonc`. By default, the configuration of the folder of the
        /// file applies, or of the working directory for standard input.
        #[bpaf(long("config-path"), argument("PATH"), optional)]
        config_path: Option<PathBuf>,

        /// Path to the SQL file to parse. When omitted, the SQL is read from standard input.
        #[bpaf(long("file"), argument("PATH"), optional)]
        file: Option<PathBuf>,

        /// Alias of --file, mirroring the format command.
        #[bpaf(long("stdin-file-path"), argument("PATH"), optional, hide_usage)]
        stdin_file_path: Option<String>,
    },

    /// Cleans the logs emitted by the daemon.
    Clean,

    /// Exports the database schema to JSON, for `db.schemaFile` and the WASM bindings.
    /// Writes to stdout by default, or to a file if --output is specified.
    #[bpaf(command("schema-export"))]
    SchemaExport {
        /// PostgreSQL connection string (e.g., postgres://user:pass@host/db).
        /// Can also be set via the `DATABASE_URL` environment variable.
        #[bpaf(long("connection-string"), short('c'), argument("URL"), optional)]
        connection_string: Option<String>,

        /// Output file path for the JSON schema (defaults to stdout if not specified)
        #[bpaf(long("output"), short('o'), argument("PATH"))]
        output: Option<PathBuf>,
    },

    #[bpaf(command("__run_server"), hide)]
    RunServer {
        #[bpaf(external(log_options), hide_usage)]
        log_options: LogOptions,

        /// Allows to change the log level. Default is debug. This will only affect "pgls*" crates. All others are logged with info level.
        #[bpaf(
            env("PGLS_LOG_LEVEL"),
            long("log-level"),
            argument("none|trace|debug|info|warn|error"),
            fallback(LoggingLevel::Debug),
            display_fallback
        )]
        log_level: LoggingLevel,

        /// Allows to change the logging format kind. Default is hierarchical.
        #[bpaf(
            env("PGLS_LOG_KIND"),
            long("log-kind"),
            argument("hierarchical|bunyan"),
            fallback(String::from("hierarchical"))
        )]
        log_kind: String,

        #[bpaf(long("stop-on-disconnect"), hide_usage)]
        stop_on_disconnect: bool,
        /// Allows to set a custom file path to the configuration file,
        /// or a custom directory path to find `postgres-language-server.jsonc`
        #[bpaf(env("PGLS_CONFIG_PATH"), long("config-path"), argument("PATH"))]
        config_path: Option<PathBuf>,
    },
    #[bpaf(command("__print_socket"), hide)]
    PrintSocket,
}

// Where the language server writes its logs. Not a doc comment: bpaf would print it as a
// heading above the options.
#[derive(Debug, Clone, Bpaf)]
pub struct LogOptions {
    /// Allows to change the prefix applied to the file name of the logs.
    #[bpaf(
        env("PGLS_LOG_PREFIX_NAME"),
        long("log-prefix-name"),
        argument("STRING"),
        fallback(String::from("server.log")),
        display_fallback
    )]
    pub(crate) log_prefix_name: String,

    /// Allows to change the folder where logs are stored.
    #[bpaf(
        env("PGLS_LOG_PATH"),
        long("log-path"),
        argument("PATH"),
        fallback(pgls_fs::ensure_cache_dir().join("pgls-logs")),
    )]
    pub(crate) log_path: PathBuf,
}

impl LogOptions {
    /// The arguments that pass the options on to the language server process.
    pub(crate) fn args(&self) -> [String; 2] {
        [
            format!("--log-path={}", self.log_path.display()),
            format!("--log-prefix-name={}", self.log_prefix_name),
        ]
    }
}

impl PgLSCommand {
    const fn cli_options(&self) -> Option<&CliOptions> {
        match self {
            PgLSCommand::Version(cli_options)
            | PgLSCommand::Check { cli_options, .. }
            | PgLSCommand::Dblint { cli_options, .. }
            | PgLSCommand::Format { cli_options, .. }
            | PgLSCommand::Migrate { cli_options, .. } => Some(cli_options),
            PgLSCommand::LspProxy { .. }
            | PgLSCommand::Start { .. }
            | PgLSCommand::Stop
            | PgLSCommand::Init
            | PgLSCommand::RunServer { .. }
            | PgLSCommand::Clean
            | PgLSCommand::SchemaExport { .. }
            | PgLSCommand::Parse { .. }
            | PgLSCommand::PrintSocket => None,
        }
    }

    pub const fn get_color(&self) -> Option<&ColorsArg> {
        match self.cli_options() {
            Some(cli_options) => {
                // To properly display GitHub annotations we need to disable colors
                if matches!(cli_options.reporter, CliReporter::GitHub) {
                    return Some(&ColorsArg::Off);
                }
                cli_options.colors.as_ref()
            }
            None => None,
        }
    }

    pub const fn should_use_server(&self) -> bool {
        match self.cli_options() {
            Some(cli_options) => cli_options.use_server,
            None => false,
        }
    }

    pub fn is_verbose(&self) -> bool {
        self.cli_options()
            .is_some_and(|cli_options| cli_options.verbose)
    }
}

/// The files that `check` and `format` process: the given paths, the files changed or staged in
/// git, or the code piped to `stdin`.
#[derive(Debug)]
pub(crate) enum Targets {
    /// The given paths, or the working directory without any.
    Paths(Vec<OsString>),
    /// The code piped to `stdin`, with the virtual path of the file it is.
    Stdin(String),
    /// The files staged in git.
    Staged,
    /// The files changed in git compared to `since`, or else the default branch.
    Changed { since: Option<String> },
}

impl Targets {
    /// The targets of the arguments. Rejects the arguments that can't be combined, before the
    /// workspace is set up. With `--staged` or `--changed`, the paths are ignored.
    pub(crate) fn new(
        paths: Vec<OsString>,
        stdin_file_path: Option<String>,
        staged: bool,
        changed: bool,
        since: Option<String>,
    ) -> Result<Self, CliDiagnostic> {
        if stdin_file_path.is_some() {
            let incompatible = [
                ("PATH", !paths.is_empty()),
                ("staged", staged),
                ("changed", changed),
            ];
            if let Some((argument, _)) = incompatible.iter().find(|(_, is_set)| *is_set) {
                return Err(CliDiagnostic::incompatible_arguments(
                    "stdin-file-path",
                    *argument,
                ));
            }
        }

        if since.is_some() {
            if !changed {
                return Err(CliDiagnostic::incompatible_arguments("since", "changed"));
            }
            if staged {
                return Err(CliDiagnostic::incompatible_arguments("since", "staged"));
            }
        }

        if changed && staged {
            return Err(CliDiagnostic::incompatible_arguments("changed", "staged"));
        }

        Ok(match (stdin_file_path, staged, changed) {
            (Some(path), _, _) => Self::Stdin(path),
            (None, true, _) => Self::Staged,
            (None, false, true) => Self::Changed { since },
            (None, false, false) => Self::Paths(paths),
        })
    }

    /// The virtual path of the code piped to `stdin`.
    pub(crate) fn stdin_file_path(&self) -> Option<&str> {
        match self {
            Self::Stdin(path) => Some(path),
            Self::Paths(_) | Self::Staged | Self::Changed { .. } => None,
        }
    }

    /// Whether the files come from git, with `--staged` or `--changed`.
    pub(crate) fn is_vcs(&self) -> bool {
        matches!(self, Self::Staged | Self::Changed { .. })
    }

    /// The paths to process: the changed or staged files, else the given paths, else the working
    /// directory. Empty for the code piped to `stdin`, and when no file is changed or staged.
    pub(crate) fn resolve_paths(
        &self,
        fs: &DynRef<'_, dyn FileSystem>,
        configuration: &PartialConfiguration,
    ) -> Result<Vec<OsString>, CliDiagnostic> {
        match self {
            Self::Stdin(_) => Ok(Vec::new()),
            Self::Changed { since } => get_changed_files(fs, configuration, since.as_deref()),
            Self::Staged => get_staged_files(fs),
            Self::Paths(paths) => {
                let Some(working_directory) = fs.working_directory() else {
                    return Ok(paths.clone());
                };
                if paths.is_empty() {
                    return Ok(vec![working_directory.into_os_string()]);
                }
                let below = |path| path_below_working_directory(fs, &working_directory, path);
                Ok(paths.iter().map(below).collect())
            }
        }
    }

    /// The paths whose nested configuration files apply: the virtual path of the code piped to
    /// `stdin`, or else the paths to process.
    pub(crate) fn nested_configuration_paths(&self, paths: &[OsString]) -> Vec<OsString> {
        match self {
            Self::Stdin(path) => vec![OsString::from(path)],
            Self::Paths(_) | Self::Staged | Self::Changed { .. } => paths.to_vec(),
        }
    }
}

/// `path`, or its path below the working directory if it leads there through a symbolic link from
/// outside, e.g. `/tmp/project` on macOS, where the working directory is `/private/tmp/project`.
/// The settings of a file are found by its path below the working directory.
fn path_below_working_directory(
    fs: &DynRef<'_, dyn FileSystem>,
    working_directory: &Path,
    path: &OsString,
) -> OsString {
    let absolute = working_directory.join(path);
    if normalize_path(&absolute).starts_with(working_directory) {
        return path.clone();
    }
    let real = |path| fs.canonicalize(path).ok();
    real(&absolute)
        .zip(real(working_directory))
        .and_then(|(path, folder)| Some(working_directory.join(path.strip_prefix(folder).ok()?)))
        .map_or_else(|| path.clone(), PathBuf::into_os_string)
}

/// Fails the command if the report has errors, warnings with `--error-on-warnings`, or, for the
/// commands that process files, no successfully processed file without
/// `--no-errors-on-unmatched`. With `--staged` or `--changed`, selecting no file is not an error:
/// a commit can stage only files of other languages. Selected files that all fail still are.
pub(crate) fn enforce_exit_codes(
    cli_options: &CliOptions,
    report: &Report,
    category: &'static Category,
) -> Result<(), CliDiagnostic> {
    if let Some(traversal) = &report.traversal {
        let processed = traversal.changed + traversal.unchanged;
        let nothing_selected = traversal.vcs_targeted && processed == 0;
        if processed.saturating_sub(traversal.skipped) == 0
            && !nothing_selected
            && !cli_options.no_errors_on_unmatched
        {
            return Err(CliDiagnostic::no_files_processed());
        }
    }

    if report.errors > 0 {
        return Err(CliDiagnostic::check_error(category));
    }

    if report.warnings > 0 && cli_options.error_on_warnings {
        return Err(CliDiagnostic::check_warnings(category));
    }

    Ok(())
}

/// Prints diagnostics to stderr, for the commands that write their result to stdout.
pub(crate) fn print_diagnostics(console: &mut dyn Console, diagnostics: &[Error]) {
    for diagnostic in diagnostics {
        console.error(markup! {{PrintDiagnostic::simple(diagnostic)}});
    }
}

/// Reads the code piped to `stdin` for the given virtual file path.
pub(crate) fn read_stdin_payload(
    path: &str,
    console: &mut dyn Console,
    subcommand: &str,
) -> Result<StdinPayload, CliDiagnostic> {
    match console.read()? {
        Some(content) => Ok(StdinPayload {
            path: path.into(),
            content,
        }),
        None => Err(CliDiagnostic::missing_argument("stdin", subcommand)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reporter::TraversalData;
    use pgls_diagnostics::{Diagnostic, category};
    use std::collections::BTreeSet;
    use std::time::Duration;

    #[derive(Debug, Diagnostic)]
    #[diagnostic(category = "format", severity = Warning, message = "A warning")]
    struct TestWarning;

    fn cli_options(args: &[&str]) -> CliOptions {
        bpaf::Parser::to_options(super::cli_options())
            .run_inner(args)
            .unwrap()
    }

    fn traversal(unchanged: usize) -> TraversalData {
        TraversalData {
            evaluated_paths: BTreeSet::new(),
            changed: 0,
            unchanged,
            skipped: 0,
            suggested_fixes_skipped: 0,
            fixable_diagnostics: 0,
            writes: false,
            workspace_root: None,
            vcs_targeted: false,
        }
    }

    #[test]
    fn stdin_file_path_rejects_the_other_targets() {
        let stdin = Some(String::from("virtual.sql"));
        assert!(matches!(
            Targets::new(Vec::new(), stdin.clone(), false, false, None),
            Ok(Targets::Stdin(_))
        ));
        for (paths, staged, changed) in [
            (vec![OsString::from("file.sql")], false, false),
            (Vec::new(), true, false),
            (Vec::new(), false, true),
        ] {
            assert!(matches!(
                Targets::new(paths, stdin.clone(), staged, changed, None),
                Err(CliDiagnostic::IncompatibleArguments(_))
            ));
        }
    }

    #[test]
    fn since_needs_changed() {
        let since = || Some(String::from("main"));
        assert!(matches!(
            Targets::new(Vec::new(), None, false, true, since()),
            Ok(Targets::Changed { since: Some(_) })
        ));
        for (staged, changed) in [(false, false), (true, false), (true, true)] {
            assert!(matches!(
                Targets::new(Vec::new(), None, staged, changed, since()),
                Err(CliDiagnostic::IncompatibleArguments(_))
            ));
        }
    }

    #[test]
    fn warnings_fail_every_command_with_error_on_warnings() {
        let report = Report::new(
            vec![TestWarning.into()],
            Duration::ZERO,
            0,
            Some(traversal(1)),
        );
        let format = category!("format");

        assert!(enforce_exit_codes(&cli_options(&[]), &report, format).is_ok());
        assert!(matches!(
            enforce_exit_codes(&cli_options(&["--error-on-warnings"]), &report, format),
            Err(CliDiagnostic::CheckError(_))
        ));
    }

    #[test]
    fn only_commands_that_process_files_fail_without_files() {
        let without_traversal = Report::new(Vec::new(), Duration::ZERO, 0, None);
        let without_files = Report::new(Vec::new(), Duration::ZERO, 0, Some(traversal(0)));
        let check = category!("check");

        assert!(enforce_exit_codes(&cli_options(&[]), &without_traversal, check).is_ok());
        assert!(matches!(
            enforce_exit_codes(&cli_options(&[]), &without_files, check),
            Err(CliDiagnostic::NoFilesWereProcessed(_))
        ));
        assert!(
            enforce_exit_codes(
                &cli_options(&["--no-errors-on-unmatched"]),
                &without_files,
                check
            )
            .is_ok()
        );
    }

    /// With `--staged` or `--changed`, selecting no file passes, but selected files that all
    /// failed to process don't.
    #[test]
    fn vcs_targeted_runs_fail_only_when_every_selected_file_failed() {
        let vcs_targeted = |unchanged, skipped| {
            let traversal = TraversalData {
                skipped,
                vcs_targeted: true,
                ..traversal(unchanged)
            };
            Report::new(Vec::new(), Duration::ZERO, 0, Some(traversal))
        };
        let check = category!("check");

        assert!(enforce_exit_codes(&cli_options(&[]), &vcs_targeted(0, 0), check).is_ok());
        assert!(matches!(
            enforce_exit_codes(&cli_options(&[]), &vcs_targeted(1, 1), check),
            Err(CliDiagnostic::NoFilesWereProcessed(_))
        ));
        assert!(enforce_exit_codes(&cli_options(&[]), &vcs_targeted(2, 1), check).is_ok());
    }

    /// Tests that all CLI options adhere to the invariants expected by `bpaf`.
    #[test]
    fn check_options() {
        pg_l_s_command().check_invariants(false);
    }
}
