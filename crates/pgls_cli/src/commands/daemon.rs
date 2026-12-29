use crate::{
    CliDiagnostic, CliSession, LoggingLevel,
    commands::LogOptions,
    logging::LoggingFilter,
    service::{self, DaemonKey, Launch, daemon_keys, ensure_daemon, open_transport_of, run_daemon},
};
use pgls_console::{ConsoleExt, markup};
use pgls_lsp::ServerFactory;
use pgls_workspace::{TransportError, WorkspaceError, workspace::WorkspaceClient};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::{Instrument, debug_span};
use tracing_appender::rolling::Rotation;
use tracing_bunyan_formatter::{BunyanFormattingLayer, JsonStorageLayer};
use tracing_subscriber::{fmt::MakeWriter, prelude::*, registry};
use tracing_tree::{HierarchicalLayer, time::UtcDateTime};

pub(crate) fn start(
    mut session: CliSession,
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
) -> Result<(), CliDiagnostic> {
    let launch = Launch::shared(config_path)?;
    let rt = crate::runtime()?;
    let did_spawn = rt.block_on(ensure_daemon(&launch, false, Some(log_options)))?;

    if did_spawn {
        session.console().log(markup! {
            "The server was successfully started"
        });
    } else {
        session.console().log(markup! {
            "The server was already running"
        });
    }

    Ok(())
}

/// Stops every daemon of the user, whatever project it was started for.
pub(crate) fn stop(mut session: CliSession) -> Result<(), CliDiagnostic> {
    let mut stopped = 0;
    let mut failed = None;
    for key in daemon_keys()? {
        match stop_daemon(&key) {
            Ok(true) => stopped += 1,
            Ok(false) => {}
            // The others are stopped nevertheless.
            Err(error) => failed = Some(error),
        }
    }

    match stopped {
        0 if failed.is_some() => {}
        0 => session.console().log(markup! {
            "The server was not running"
        }),
        1 => session.console().log(markup! {
            "The server was successfully stopped"
        }),
        _ => session.console().log(markup! {
            {stopped}" servers were successfully stopped"
        }),
    }
    failed.map_or(Ok(()), Err)
}

/// How long [stop_daemon] waits for a daemon that ends already. That takes milliseconds.
const STOP_DURATION_MAX: Duration = Duration::from_secs(5);

/// Stops the daemon of `key`. Returns false if none runs, or it belongs to another user.
fn stop_daemon(key: &DaemonKey) -> Result<bool, CliDiagnostic> {
    let error = match request_stop(key) {
        Ok(is_stopped) => return Ok(is_stopped),
        Err(error) => error,
    };
    // The daemon may be ending already, because of another `stop` or because its last editor left. It
    // then closes the connection at any point, which can be another error each time.
    let has_ended = crate::runtime()?.block_on(async {
        let start = Instant::now();
        while !matches!(service::open_socket(key).await, Ok(None)) {
            if start.elapsed() >= STOP_DURATION_MAX {
                return false;
            }
            tokio::time::sleep(service::poll_interval(start.elapsed())).await;
        }
        true
    });
    if has_ended { Ok(true) } else { Err(error) }
}

fn request_stop(key: &DaemonKey) -> Result<bool, CliDiagnostic> {
    let transport = match open_transport_of(crate::runtime()?, key) {
        Ok(Some(transport)) => transport,
        Ok(None) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match WorkspaceClient::new(transport)?.shutdown() {
        // The `ChannelClosed` error is expected since the server can
        // shutdown before sending a response
        Ok(()) | Err(WorkspaceError::TransportError(TransportError::ChannelClosed)) => Ok(true),
        Err(err) => Err(CliDiagnostic::from(err)),
    }
}

/// How long a daemon that an editor started runs without a session. The editor connects as soon as
/// the daemon listens, unless it is gone by then.
const UNUSED_DURATION_MAX: Duration = Duration::from_secs(60);

/// Runs the daemon of the context of this process, or the one with `own_key`.
pub(crate) fn run_server(
    own_key: Option<DaemonKey>,
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
    log_level: LoggingLevel,
    log_kind: &str,
) -> Result<(), CliDiagnostic> {
    setup_tracing_subscriber(log_options, log_level, log_kind);

    let launch = match own_key {
        Some(key) => Launch::own(key, config_path)?,
        None => Launch::shared(config_path)?,
    };
    let rt = crate::runtime()?;
    let factory = ServerFactory::new(stop_on_disconnect);
    let cancellation = factory.cancellation();
    let span = debug_span!("Running Server", pid = std::process::id());

    rt.block_on(async move {
        tokio::spawn(factory.stop_unless_used(UNUSED_DURATION_MAX));
        tokio::select! {
            res = run_daemon(&launch, factory).instrument(span) => {
                match res {
                    Ok(never) => match never {},
                    Err(err) => {
                        // The process that started the daemon doesn't read its output.
                        tracing::error!("The daemon failed: {err}");
                        Err(err.into())
                    }
                }
            }
            _ = cancellation.notified() => {
                tracing::info!("Received shutdown signal");
                Ok(())
            }
        }
    })
}

pub(crate) fn print_socket() -> Result<(), CliDiagnostic> {
    let config_path = std::env::var_os(pgls_env::PGLS_CONFIG_PATH.name()).map(PathBuf::from);
    let launch = Launch::shared_or_own(config_path)?;
    let rt = crate::runtime()?;
    rt.block_on(service::print_socket(&launch))?;
    Ok(())
}

/// Set up the [tracing]-based logging system for the server
/// The events received by the subscriber are filtered at the `info` level,
/// then printed using the [HierarchicalLayer] layer, and the resulting text
/// is written to log files rotated on a hourly basis (in
/// `pgls-logs/server.log.yyyy-MM-dd-HH` files inside the system temporary
/// directory)
fn setup_tracing_subscriber(log_options: &LogOptions, log_level: LoggingLevel, log_kind: &str) {
    if log_level == LoggingLevel::None {
        return;
    }

    let appender_builder = tracing_appender::rolling::RollingFileAppender::builder();

    // Without a log file the server runs without logs, rather than not at all.
    let file_appender = match appender_builder
        .filename_prefix(&log_options.log_prefix_name)
        .max_log_files(7)
        .rotation(Rotation::HOURLY)
        .build(&log_options.log_path)
    {
        Ok(file_appender) => file_appender,
        Err(error) => {
            eprintln!("Failed to start the logger for the daemon: {error}");
            return;
        }
    };

    let filter = LoggingFilter::new(log_level);

    match log_kind {
        "bunyan" => {
            registry()
                .with(JsonStorageLayer)
                .with(
                    BunyanFormattingLayer::new("pgls_logs".into(), file_appender)
                        .with_filter(filter),
                )
                .init();
        }

        _ => registry()
            .with(hierarchical_layer(file_appender).with_filter(filter))
            .init(),
    }
}

/// The layer of the default log format, which writes to `writer`.
fn hierarchical_layer<W>(writer: W) -> HierarchicalLayer<IgnoreWriteErrors<W>, UtcDateTime>
where
    W: for<'writer> MakeWriter<'writer> + 'static,
{
    HierarchicalLayer::default()
        .with_indent_lines(true)
        .with_indent_amount(2)
        .with_bracketed_fields(true)
        .with_targets(true)
        .with_ansi(false)
        .with_timer(UtcDateTime {
            higher_precision: false,
        })
        .with_writer(IgnoreWriteErrors(writer))
}

/// Drops the text that `W` fails to write, e.g. to a full disk.
///
/// [HierarchicalLayer] unwraps the result of a write while it holds the lock of its buffers: one
/// failed write would panic, and every later span and event would panic on the poisoned lock. The
/// loss isn't reported, as there is nowhere to: the layer ignores events logged during a write,
/// and the daemon's stderr is `/dev/null`.
struct IgnoreWriteErrors<W>(W);

impl<'writer, W: MakeWriter<'writer>> MakeWriter<'writer> for IgnoreWriteErrors<W> {
    type Writer = IgnoreWriteErrors<W::Writer>;

    fn make_writer(&'writer self) -> Self::Writer {
        IgnoreWriteErrors(self.0.make_writer())
    }
}

impl<W: std::io::Write> std::io::Write for IgnoreWriteErrors<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    /// A log file on a disk with `free_bytes` left.
    struct Disk {
        free_bytes: usize,
        file: Vec<u8>,
        writes_failed: usize,
    }

    #[derive(Clone)]
    struct LogFile(Arc<Mutex<Disk>>);

    impl LogFile {
        fn new(free_bytes: usize) -> Self {
            Self(Arc::new(Mutex::new(Disk {
                free_bytes,
                file: Vec::new(),
                writes_failed: 0,
            })))
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap().file).into_owned()
        }

        fn writes_failed(&self) -> usize {
            self.0.lock().unwrap().writes_failed
        }

        /// Runs `log` with the daemon's layer writing to this file.
        fn with_layer(&self, log: impl FnOnce()) {
            let file = self.clone();
            let layer = hierarchical_layer(move || file.clone());
            tracing::subscriber::with_default(registry().with(layer), log);
        }
    }

    impl Write for LogFile {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut disk = self.0.lock().unwrap();
            let written = buf.len().min(disk.free_bytes);
            if written == 0 {
                disk.writes_failed += 1;
                return Err(io::ErrorKind::StorageFull.into());
            }
            disk.free_bytes -= written;
            disk.file.extend_from_slice(&buf[..written]);
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::StorageFull.into())
        }
    }

    #[test]
    fn logging_survives_a_full_disk() {
        let file = LogFile::new(0);
        file.with_layer(|| {
            tracing::info!("first");
            tracing::info_span!("span").in_scope(|| tracing::info!("inside"));
            // Would panic on a lock that an earlier write poisoned.
            tracing::info!("last");
        });

        assert!(file.writes_failed() >= 4, "{}", file.writes_failed());
        assert_eq!(file.text(), "");
    }

    #[test]
    fn logging_survives_a_disk_that_fills_up_within_a_line() {
        let file = LogFile::new(10);
        file.with_layer(|| {
            tracing::info!("first");
            tracing::info!("last");
        });

        assert_eq!(file.writes_failed(), 2);
        assert_eq!(file.text().len(), 10);
    }

    #[test]
    fn logging_resumes_when_the_disk_has_space_again() {
        let file = LogFile::new(0);
        file.with_layer(|| {
            tracing::info!("lost");
            file.0.lock().unwrap().free_bytes = usize::MAX;
            tracing::info!("kept");
        });

        let text = file.text();
        assert_eq!(file.writes_failed(), 1);
        assert!(!text.contains("lost"), "{text}");
        assert!(text.contains("kept"), "{text}");
    }
}
