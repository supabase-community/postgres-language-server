use crate::cli_options::CliOptions;
use crate::commands::{Targets, enforce_exit_codes, print_diagnostics, read_stdin_payload};
use crate::execute::{run_files, run_stdin};
use crate::reporter::{Report, ReportConfig};
use crate::{CliDiagnostic, CliSession, VcsIntegration};
use crate::{ExecutionConfig, ExecutionMode};
use pgls_configuration::PartialConfiguration;
use pgls_diagnostics::category;

pub(crate) struct FormatArgs {
    pub configuration: Option<PartialConfiguration>,
    pub targets: Targets,
    pub write: bool,
}

pub(crate) fn format(
    mut session: CliSession,
    cli_options: &CliOptions,
    args: FormatArgs,
) -> Result<(), CliDiagnostic> {
    if args.write && args.targets.stdin_file_path().is_some() {
        return Err(CliDiagnostic::incompatible_arguments(
            "stdin-file-path",
            "write",
        ));
    }

    let configuration = session.configure_workspace(
        cli_options,
        args.configuration.clone(),
        VcsIntegration::Enabled,
    )?;

    // Like `check`, the terminal reporter prints at most `--max-diagnostics` diffs; the others
    // still count towards the summary and the exit code.
    let max_diagnostics = if cli_options.reporter.is_default() {
        cli_options.max_diagnostics.into()
    } else {
        u32::MAX
    };

    let mode = ExecutionMode::Format { write: args.write };
    let execution = ExecutionConfig::new(mode, max_diagnostics, &args.targets)
        .with_skip_errors(cli_options.skip_errors)
        .with_report_config(ReportConfig::from_cli_options(cli_options));

    let paths = args.targets.resolve_paths(session.fs(), &configuration)?;
    let configuration_errors = session.apply_nested_configurations(
        cli_options,
        &args.targets.nested_configuration_paths(&paths),
    )?;

    if let Some(stdin_path) = args.targets.stdin_file_path() {
        print_diagnostics(session.console(), &configuration_errors);
        let payload = read_stdin_payload(stdin_path, session.console(), "format")?;
        let mut report = run_stdin(&mut session, &execution, payload)?;
        for error in configuration_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }
        return enforce_exit_codes(cli_options, &report, category!("format"));
    }

    let mut report: Report = run_files(&mut session, &execution, paths)?;
    for error in configuration_errors.into_iter().rev() {
        report.prepend_diagnostic(error);
    }

    let exit_result = enforce_exit_codes(cli_options, &report, category!("format"));
    session.report("format", cli_options, &report)?;
    exit_result
}
