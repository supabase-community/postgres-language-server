//! This is the main binary

use pgls_cli::{
    CliDiagnostic, CliSession, PgLSCommand, is_any_daemon_running, open_transport, pg_l_s_command,
    setup_panic_handler, to_color_mode,
};
use pgls_configuration::removed::RemovedFlag;
use pgls_console::{ConsoleExt, EnvConsole, markup};
use pgls_diagnostics::{Diagnostic, PrintDiagnostic, set_bottom_frame};
use pgls_workspace::workspace;
use std::process::{ExitCode, Termination};
use tokio::runtime::Runtime;

#[cfg(target_os = "windows")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    not(target_env = "musl")
))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

// Jemallocator does not work on aarch64 with musl, so we'll use the system allocator instead
#[cfg(all(target_env = "musl", target_os = "linux", target_arch = "aarch64"))]
#[global_allocator]
static GLOBAL: std::alloc::System = std::alloc::System;

fn main() -> ExitCode {
    setup_panic_handler();
    set_bottom_frame(main as *const () as usize);

    let mut console = EnvConsole::default();
    if let Some(flag) = RemovedFlag::find(std::env::args_os().skip(1)) {
        let diagnostic = CliDiagnostic::removed_flag(flag);
        console.error(markup! {{PrintDiagnostic::simple(&diagnostic)}});
        return diagnostic.report();
    }
    let command = pg_l_s_command().fallback_to_usage().run();

    console.set_color(to_color_mode(command.get_color()));

    let is_verbose = command.is_verbose();
    let result = run_workspace(&mut console, command);
    match result {
        Err(termination) => {
            if termination.tags().is_verbose() && is_verbose {
                console.error(markup! {{PrintDiagnostic::verbose(&termination)}})
            } else {
                console.error(markup! {{PrintDiagnostic::simple(&termination)}})
            }
            termination.report()
        }
        Ok(_) => ExitCode::SUCCESS,
    }
}

fn run_workspace(console: &mut EnvConsole, command: PgLSCommand) -> Result<(), CliDiagnostic> {
    // The names from before 1.0 aren't read anymore, so a set one would be ignored silently.
    // `migrate` reports them instead.
    if !matches!(command, PgLSCommand::Migrate { .. })
        && let Some((variable, removed)) = pgls_env::EnvVariable::removed_name_in_use()
    {
        return Err(CliDiagnostic::removed_env_variable(
            removed,
            variable.name(),
        ));
    }

    // If the `--use-server` CLI flag is set, try to open a connection to an
    // existing server socket
    let workspace = if command.should_use_server() {
        let runtime = Runtime::new()?;
        match open_transport(runtime, command.config_path())? {
            Some(transport) => workspace::client(transport)?,
            None => {
                let is_other_running = is_any_daemon_running(&Runtime::new()?)?;
                return Err(CliDiagnostic::server_not_running(is_other_running));
            }
        }
    } else {
        workspace::server()
    };

    CliSession::new(&*workspace, console).run(command)
}
