use crate::{
    CliDiagnostic, CliSession, LoggingLevel,
    commands::LogOptions,
    logging::LoggingFilter,
    service::{
        self, DaemonKey, absolute, daemon_keys, ensure_daemon, environment_config_path,
        open_socket, open_transport_of, run_daemon,
    },
};
use pgls_console::{ConsoleExt, markup};
use pgls_lsp::ServerFactory;
use pgls_workspace::{TransportError, WorkspaceError, workspace::WorkspaceClient};
use std::path::PathBuf;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::runtime::Runtime;
use tracing::{Instrument, debug_span, warn};
use tracing_appender::rolling::Rotation;
use tracing_bunyan_formatter::{BunyanFormattingLayer, JsonStorageLayer};
use tracing_subscriber::{fmt::MakeWriter, prelude::*, registry};
use tracing_tree::{HierarchicalLayer, time::UtcDateTime};

pub(crate) fn start(
    mut session: CliSession,
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
) -> Result<(), CliDiagnostic> {
    let config_path = config_path.map(absolute);
    let key = DaemonKey::new(config_path.as_deref(), false)?;
    let rt = crate::runtime()?;
    let did_spawn = rt.block_on(ensure_daemon(&key, false, config_path, Some(log_options)))?;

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

/// Stops every daemon of the user, whatever environment it was started in.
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

/// Stops the daemon of `key`. Returns false if none runs, or it belongs to another user.
fn stop_daemon(key: &DaemonKey) -> Result<bool, CliDiagnostic> {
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

pub(crate) fn run_server(
    key: Option<DaemonKey>,
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
    log_level: LoggingLevel,
    log_kind: &str,
) -> Result<(), CliDiagnostic> {
    setup_tracing_subscriber(log_options, log_level, log_kind);

    let config_path = config_path.map(absolute);
    let key = match key {
        Some(key) => key,
        None => DaemonKey::new(config_path.as_deref(), false)?,
    };
    let rt = crate::runtime()?;
    let factory = ServerFactory::new(stop_on_disconnect);
    let cancellation = factory.cancellation();
    let span = debug_span!("Running Server", pid = std::process::id());

    rt.block_on(async move {
        tokio::select! {
            res = run_daemon(&key, factory, config_path).instrument(span) => {
                match res {
                    Ok(never) => match never {},
                    Err(err) => Err(err.into()),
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
    let config_path = environment_config_path();
    let key = DaemonKey::new(config_path.as_deref(), false)?;
    let rt = crate::runtime()?;
    rt.block_on(service::print_socket(&key, config_path))?;
    Ok(())
}

pub(crate) fn lsp_proxy(
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
) -> Result<(), CliDiagnostic> {
    let rt = crate::runtime()?;
    rt.block_on(start_lsp_proxy(&rt, config_path, log_options))?;

    Ok(())
}

/// Start a proxy process.
/// Receives a process via `stdin` and then copy the content to the LSP socket.
/// Copy to the process on `stdout` when the LSP responds to a message
async fn start_lsp_proxy(
    rt: &Runtime,
    config_path: Option<PathBuf>,
    log_options: &LogOptions,
) -> Result<(), CliDiagnostic> {
    let mut stdin = io::stdin();
    let start = read_first_message(&mut stdin).await?;
    // Without a folder of the client, the server looks for the configuration in its working
    // directory, which has to be that of this process.
    let names_no_folder = start.message().is_none_or(pgls_lsp::uses_working_directory);
    let config_path = config_path.map(absolute);
    let key = DaemonKey::new(config_path.as_deref(), names_no_folder)?;
    ensure_daemon(&key, true, config_path, Some(log_options)).await?;

    match open_socket(&key).await? {
        Some((mut owned_read_half, mut owned_write_half)) => {
            owned_write_half.write_all(&start.bytes).await?;
            // forward stdin to socket
            let input_handle = rt.spawn(async move {
                loop {
                    match io::copy(&mut stdin, &mut owned_write_half).await {
                        Ok(b) => {
                            if b == 0 {
                                return Ok(());
                            }
                        }
                        Err(err) => return Err(err),
                    };
                }
            });

            // receive socket response to stdout
            let mut stdout = io::stdout();
            let out_put_handle = rt.spawn(async move {
                loop {
                    match io::copy(&mut owned_read_half, &mut stdout).await {
                        Ok(b) => {
                            if b == 0 {
                                return Ok(());
                            }
                        }
                        Err(err) => return Err(err),
                    };
                }
            });

            let _ = input_handle.await;
            let _ = out_put_handle.await;
            Ok(())
        }
        None => Ok(()),
    }
}

/// The most bytes that are read to find the first message of a client: `initialize`, which takes
/// kilobytes, with room for options of the client.
const FIRST_MESSAGE_BYTES_MAX: usize = 16 * 1024 * 1024;

/// What a client sent first: `bytes`, with the content of the first message in `content`.
#[derive(Default)]
struct ClientStart {
    bytes: Vec<u8>,
    content: Option<std::ops::Range<usize>>,
}

impl ClientStart {
    fn message(&self) -> Option<&[u8]> {
        self.bytes.get(self.content.clone()?)
    }
}

/// Reads until the first message of the client is complete. There is none if the client closes the
/// connection before, or sends something else or more than [FIRST_MESSAGE_BYTES_MAX].
async fn read_first_message(client: &mut (impl AsyncRead + Unpin)) -> io::Result<ClientStart> {
    const HEADER_END: &[u8] = b"\r\n\r\n";
    let mut start = ClientStart::default();
    // The content, once the header was read.
    let mut content = None;
    let mut searched_bytes = 0;
    loop {
        if content.is_none() {
            let unsearched = start.bytes.get(searched_bytes..).unwrap_or_default();
            let end = unsearched
                .windows(HEADER_END.len())
                .position(|bytes| bytes == HEADER_END)
                .map(|position| searched_bytes + position);
            if let Some(end) = end {
                let Some(length) = content_length(start.bytes.get(..end).unwrap_or_default())
                else {
                    warn!("The first message of the client has no length");
                    return Ok(start);
                };
                let begin = end + HEADER_END.len();
                content = Some(begin..begin.saturating_add(length));
            }
            // The end of the header may be split between two reads.
            searched_bytes = start.bytes.len().saturating_sub(HEADER_END.len() - 1);
        }
        if let Some(content) = &content
            && content.end <= start.bytes.len()
        {
            start.content = Some(content.clone());
            return Ok(start);
        }
        let expected_bytes = content
            .as_ref()
            .map_or(start.bytes.len(), |content| content.end);
        if expected_bytes >= FIRST_MESSAGE_BYTES_MAX {
            warn!("The first message of the client is longer than {FIRST_MESSAGE_BYTES_MAX} bytes");
            return Ok(start);
        }
        if client.read_buf(&mut start.bytes).await? == 0 {
            return Ok(start);
        }
    }
}

/// The `Content-Length` of the header of a message.
fn content_length(header: &[u8]) -> Option<usize> {
    std::str::from_utf8(header).ok()?.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())?
    })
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

    async fn first_message(chunks: &[&[u8]]) -> ClientStart {
        let (mut client, mut server) = io::duplex(1024);
        let chunks: Vec<_> = chunks.iter().map(|chunk| chunk.to_vec()).collect();
        tokio::spawn(async move {
            for chunk in chunks {
                client.write_all(&chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        read_first_message(&mut server).await.unwrap()
    }

    #[tokio::test]
    async fn reads_the_first_message_however_it_is_split() {
        let sent = b"Content-Type: a\r\ncontent-length: 2\r\n\r\n{}";
        for split in 0..=sent.len() {
            let start = first_message(&[&sent[..split], &sent[split..]]).await;
            assert_eq!(start.message(), Some(&b"{}"[..]), "split at {split}");
            assert_eq!(start.bytes, sent);
        }
    }

    /// Whatever was read is forwarded, also the start of the next message.
    #[tokio::test]
    async fn keeps_what_follows_the_first_message() {
        let sent = b"Content-Length: 2\r\n\r\n{}Content-Le";
        let start = first_message(&[sent]).await;
        assert_eq!(start.message(), Some(&b"{}"[..]));
        assert_eq!(start.bytes, sent);
    }

    #[tokio::test]
    async fn a_client_that_sends_no_message_has_none() {
        for sent in [
            &b""[..],
            b"Content-Length: 9\r\n\r\n{}",
            b"Content-Length: a\r\n\r\n{}",
            b"Content-Length: 99999999999\r\n\r\n{}",
        ] {
            let start = first_message(&[sent]).await;
            assert_eq!(start.message(), None);
            assert_eq!(start.bytes, sent);
        }
    }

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
