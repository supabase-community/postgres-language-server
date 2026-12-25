use crate::cli_options::CliOptions;
use crate::commands::{Targets, enforce_exit_codes, print_diagnostics, read_stdin_payload};
use crate::diagnostics::DatabaseUnavailable;
use crate::execute::{run_files, run_stdin};
use crate::reporter::{Report, ReportConfig};
use crate::{CliDiagnostic, CliSession, VcsIntegration};
use crate::{ExecutionConfig, ExecutionMode};
use pgls_configuration::{PartialConfiguration, RuleSelector};
use pgls_diagnostics::{Error, category};
use pgls_workspace::features::code_actions::FixFileMode;
use pgls_workspace::features::diagnostics::CheckDatabaseConnectionParams;

pub(crate) struct CheckArgs {
    pub configuration: Option<PartialConfiguration>,
    pub targets: Targets,
    pub fix: bool,
    pub unsafe_: bool,
    pub only: Vec<RuleSelector>,
    pub skip: Vec<RuleSelector>,
}

pub(crate) fn check(
    mut session: CliSession,
    cli_options: &CliOptions,
    args: CheckArgs,
) -> Result<(), CliDiagnostic> {
    let configuration = session.configure_workspace(
        cli_options,
        args.configuration.clone(),
        VcsIntegration::Enabled,
    )?;

    let paths = args.targets.resolve_paths(session.fs(), &configuration)?;
    let configuration_errors = session.apply_nested_configurations(
        cli_options,
        &args.targets.nested_configuration_paths(&paths),
    )?;

    let max_diagnostics = if cli_options.reporter.is_default() {
        cli_options.max_diagnostics.into()
    } else {
        u32::MAX
    };

    let fix = match (args.fix, args.unsafe_) {
        (_, true) => Some(FixFileMode::SafeAndUnsafeFixes),
        (true, false) => Some(FixFileMode::SafeFixes),
        (false, false) => None,
    };
    let mode = ExecutionMode::Check {
        fix,
        only: args.only.clone(),
        skip: args.skip.clone(),
    };
    let execution = ExecutionConfig::new(mode, max_diagnostics, &args.targets)
        .with_skip_errors(cli_options.skip_errors)
        .with_report_config(ReportConfig::from_cli_options(cli_options));

    let database_errors = check_database_connection(&session)?;
    if let Some(stdin_path) = args.targets.stdin_file_path() {
        // Stdout gets the checked code, so the diagnostics go to stderr. The errors of nested
        // configuration files and of the database also fail the command.
        print_diagnostics(session.console(), &configuration_errors);
        print_diagnostics(session.console(), &database_errors);
        let payload = read_stdin_payload(stdin_path, session.console(), "check")?;
        let mut report = run_stdin(&mut session, &execution, payload)?;
        for error in database_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }
        for error in configuration_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }
        enforce_exit_codes(cli_options, &report, category!("check"))
    } else {
        let mut report: Report = run_files(&mut session, &execution, paths)?;
        for error in database_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }
        for error in configuration_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }

        let exit_result = enforce_exit_codes(cli_options, &report, category!("check"));
        session.report("check", cli_options, &report)?;
        exit_result
    }
}

/// A configured database that cannot be reached is an error: the checks that need it would
/// otherwise be skipped silently.
fn check_database_connection(session: &CliSession) -> Result<Vec<Error>, CliDiagnostic> {
    let result = session
        .workspace()
        .check_database_connection(CheckDatabaseConnectionParams {
            project_key: session.project_key(),
            path: None,
        })?;
    Ok(result
        .errors
        .into_iter()
        .map(|message| Error::from(DatabaseUnavailable::new(message)))
        .collect())
}
