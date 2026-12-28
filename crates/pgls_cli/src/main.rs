//! This is the main binary

use pgls_cli::{
    CliDiagnostic, CliSession, PgLSCommand, WORKER_STACK_SIZE_BYTES, is_any_daemon_running,
    open_transport, pg_l_s_command, setup_panic_handler, to_color_mode,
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

#[cfg(any(
    all(
        any(target_os = "macos", target_os = "linux"),
        not(target_env = "musl")
    ),
    all(target_os = "linux", target_env = "musl", target_arch = "x86_64")
))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// jemalloc's options on musl, a C string that jemalloc reads by this symbol name.
///
/// One arena instead of four per core: the musl binary runs in small containers, and with an arena
/// per thread a language server peaked at 480 MB instead of 390 MB on a 3 MB schema. The threads'
/// own caches serve most allocations, so 8 threads are as fast with one arena as with 32.
#[cfg(all(target_os = "linux", target_env = "musl", target_arch = "x86_64"))]
#[unsafe(export_name = "malloc_conf")]
static MALLOC_CONF: &[u8; 10] = b"narenas:1\0";

// Jemallocator does not work on aarch64 with musl, so we'll use the system allocator instead
#[cfg(all(target_env = "musl", target_os = "linux", target_arch = "aarch64"))]
#[global_allocator]
static GLOBAL: std::alloc::System = std::alloc::System;

/// Runs the CLI on a thread with a stack of [`WORKER_STACK_SIZE_BYTES`], like the threads of the
/// workspace: `parse`, `check` and `format` of stdin, and `migrate` run on this one. The stack of
/// the process' main thread depends on the platform. It is 1 MiB on Windows, where a debug build
/// overflows it while it decodes the parse tree of 60 terms of `select 1 + 1 + ...`.
fn main() -> ExitCode {
    setup_panic_handler();

    let cli = std::thread::Builder::new()
        .name("pgls::main".to_owned())
        .stack_size(WORKER_STACK_SIZE_BYTES)
        .spawn(run_cli);
    match cli {
        // The panic handler already printed a panic. 101 is the exit code of a Rust program whose
        // main thread panics.
        Ok(cli) => cli.join().unwrap_or(ExitCode::from(101)),
        Err(error) => {
            eprintln!("Failed to start the main thread: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_cli() -> ExitCode {
    set_bottom_frame(run_cli as *const () as usize);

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
