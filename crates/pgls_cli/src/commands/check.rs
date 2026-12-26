use crate::cli_options::CliOptions;
use crate::commands::{Targets, enforce_exit_codes, print_diagnostics, read_stdin_payload};
use crate::diagnostics::DatabaseUnavailable;
use crate::execute::{ConnectionCheck, absolute_stdin_path, run_files, run_stdin};
use crate::reporter::{Report, ReportConfig};
use crate::{CliDiagnostic, CliSession, VcsIntegration};
use crate::{ExecutionConfig, ExecutionMode};
use pgls_configuration::{PartialConfiguration, RuleSelector};
use pgls_diagnostics::{Error, category};
use pgls_fs::PgLSPath;
use pgls_workspace::Workspace;
use pgls_workspace::features::code_actions::FixFileMode;
use pgls_workspace::features::diagnostics::CheckDatabaseConnectionParams;
use pgls_workspace::workspace::ProjectKey;
use std::path::Path;

pub(crate) struct CheckArgs {
    pub configuration: Option<PartialConfiguration>,
    pub targets: Targets,
    /// Whether paths were given, also those that `--staged` and `--changed` ignore.
    pub has_paths: bool,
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
    // Most commits stage no SQL, so a pre-commit hook only loads the schema if there is a file to
    // check.
    let connection_check = if args.targets.is_vcs() && !args.has_paths {
        ConnectionCheck::WithFiles
    } else {
        ConnectionCheck::Always
    };
    let execution = ExecutionConfig::new(mode, max_diagnostics, &args.targets)
        .with_skip_errors(cli_options.skip_errors)
        .with_report_config(ReportConfig::from_cli_options(cli_options))
        .with_connection_check(connection_check);

    if let Some(stdin_path) = args.targets.stdin_file_path() {
        // Stdout gets the checked code, so the diagnostics go to stderr. The errors of nested
        // configuration files and of the database also fail the command.
        let path = absolute_stdin_path(&session, Path::new(stdin_path));
        let database_errors = check_database_connection(
            session.workspace(),
            session.project_key(),
            Some(vec![PgLSPath::new(path)]),
        )?;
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
        for error in configuration_errors.into_iter().rev() {
            report.prepend_diagnostic(error);
        }

        let exit_result = enforce_exit_codes(cli_options, &report, category!("check"));
        session.report("check", cli_options, &report)?;
        exit_result
    }
}

/// A configured database that cannot be reached is an error: the checks that need it would
/// otherwise be skipped silently. Only the databases that `paths` use are checked, or every
/// database of the project without `paths`.
pub(crate) fn check_database_connection(
    workspace: &dyn Workspace,
    project_key: ProjectKey,
    paths: Option<Vec<PgLSPath>>,
) -> Result<Vec<Error>, CliDiagnostic> {
    let result = workspace.check_database_connection(CheckDatabaseConnectionParams {
        project_key,
        path: None,
        paths,
    })?;
    Ok(result
        .errors
        .into_iter()
        .map(|message| Error::from(DatabaseUnavailable::new(message)))
        .collect())
}

#[cfg(test)]
mod tests {
    use crate::{CliSession, pg_l_s_command};
    use pgls_console::BufferConsole;
    use pgls_workspace::TransportError;
    use pgls_workspace::workspace::{
        ProjectKey, TransportRequest, WorkspaceClient, WorkspaceTransport,
    };
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::json;
    use std::ffi::OsString;
    use std::sync::{Arc, Mutex};

    /// A server that is gone once the database connection is checked. Records the requests.
    struct LostServer {
        methods: Arc<Mutex<Vec<&'static str>>>,
    }

    impl WorkspaceTransport for LostServer {
        fn request<P, R>(&self, request: TransportRequest<P>) -> Result<R, TransportError>
        where
            P: Serialize,
            R: DeserializeOwned,
        {
            self.methods.lock().unwrap().push(request.method);
            let response = match request.method {
                "initialize" => json!({}),
                "pgls/register_project_folder" => json!(ProjectKey::default()),
                "pgls/update_settings" => json!(null),
                "pgls/update_nested_settings" => json!({ "applied": [], "errors": [] }),
                "pgls/is_path_ignored" => json!(false),
                _ => return Err(TransportError::ChannelClosed),
            };
            serde_json::from_value(response)
                .map_err(|error| TransportError::SerdeError(error.to_string()))
        }
    }

    /// When the check of the connection itself fails, `check` stops before it opens or fixes a
    /// file.
    #[test]
    fn a_failed_connection_check_stops_before_the_files() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("postgres-language-server.jsonc");
        std::fs::write(&config, "{}").unwrap();
        let file = root.path().join("a.sql");
        std::fs::write(&file, "select 1;\n").unwrap();

        let methods = Arc::new(Mutex::new(Vec::new()));
        let workspace = WorkspaceClient::new(LostServer {
            methods: Arc::clone(&methods),
        })
        .unwrap();
        let args = [
            OsString::from("check"),
            "--fix".into(),
            "--config-path".into(),
            config.into(),
            file.into(),
        ];
        let command = pg_l_s_command().run_inner(&args[..]).unwrap();
        let mut console = BufferConsole::default();
        let result = CliSession::new(&workspace, &mut console).run(command);

        assert!(result.is_err());
        let methods = methods.lock().unwrap();
        assert_eq!(
            methods.last(),
            Some(&"pgls/check_database_connection"),
            "{methods:?}"
        );
        assert!(!methods.contains(&"pgls/open_file"), "{methods:?}");
    }
}
