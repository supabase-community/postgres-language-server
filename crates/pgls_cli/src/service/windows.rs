use std::{
    convert::Infallible,
    env,
    ffi::OsString,
    fs,
    io::{self, ErrorKind},
    mem::swap,
    os::windows::process::CommandExt,
    path::PathBuf,
    pin::Pin,
    process::{Command, Stdio},
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use super::key::DaemonKey;
use super::{DAEMONS_MAX, socket_file_name, socket_file_prefix};
use crate::commands::LogOptions;
use pgls_lsp::{ServerConnection, ServerFactory};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    time,
};
use tracing::{Instrument, warn};

/// The folder of all named pipes of the machine
const PIPES: &str = r"\\.\pipe\";

/// Returns the name of the named pipe used to communicate with the server
/// daemon of `key`
fn get_pipe_name(key: &DaemonKey) -> String {
    format!("{PIPES}{}", socket_file_name(key))
}

/// The keys of the pipes of this version, also those of other users
pub(crate) fn daemon_keys() -> io::Result<Vec<DaemonKey>> {
    let mut keys = Vec::new();
    for entry in fs::read_dir(PIPES)? {
        let name = entry?.file_name();
        let key = name.to_str().and_then(|name| {
            let (prefix, key) = name.rsplit_once('-')?;
            (prefix == socket_file_prefix(pgls_env::VERSION)).then(|| key.parse().ok())?
        });
        let Some(key) = key else { continue };
        if keys.len() == DAEMONS_MAX {
            warn!("More than {DAEMONS_MAX} pipes of daemons");
            break;
        }
        // Each instance of a pipe can be an entry.
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Error code from the Win32 API
const ERROR_PIPE_BUSY: i32 = 231;

/// Try to connect to the pipe of `key` and wait for the connection to become ready
async fn try_connect(key: &DaemonKey) -> io::Result<NamedPipeClient> {
    loop {
        match ClientOptions::new().open(get_pipe_name(key)) {
            Ok(client) => return Ok(client),
            // If the connection failed with ERROR_PIPE_BUSY, wait a few
            // milliseconds then retry the connection (we should be using
            // WaitNamedPipe here but that's not exposed by tokio / mio)
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {}
            Err(e) => return Err(e),
        }

        time::sleep(Duration::from_millis(50)).await;
    }
}

/// Process creation flag from the Win32 API, ensures the process is created
/// in its own group and will not be killed when the parent process exits
const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

/// Spawn the daemon server process in the background
fn spawn_daemon(
    key: &DaemonKey,
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: Option<&LogOptions>,
) -> io::Result<()> {
    let binary = env::current_exe()?;

    let mut cmd = Command::new(binary);
    cmd.arg("__run_server").arg(format!("--key={key}"));

    if stop_on_disconnect {
        cmd.arg("--stop-on-disconnect");
    }

    if let Some(config_path) = config_path {
        let mut arg = OsString::from("--config-path=");
        arg.push(config_path);
        cmd.arg(arg);
    }
    if let Some(log_options) = log_options {
        cmd.args(log_options.args());
    }
    // The daemon outlives the command that starts it, so it doesn't hold the command's input and
    // output: a reader of the output would wait for the daemon to stop. It logs to files.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);

    cmd.spawn()?;

    Ok(())
}

/// Open a connection to the daemon server process, returning [None] if the
/// server is not running
pub(crate) async fn open_socket(
    key: &DaemonKey,
) -> io::Result<Option<(ClientReadHalf, ClientWriteHalf)>> {
    match try_connect(key).await {
        Ok(socket) => {
            let inner = Arc::new(socket);
            Ok(Some((
                ClientReadHalf {
                    inner: inner.clone(),
                },
                ClientWriteHalf { inner },
            )))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) struct ClientReadHalf {
    inner: Arc<NamedPipeClient>,
}

impl AsyncRead for ClientReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            match self.inner.poll_read_ready(cx) {
                Poll::Ready(Ok(())) => match self.inner.try_read(buf.initialize_unfilled()) {
                    Ok(count) => {
                        buf.advance(count);
                        return Poll::Ready(Ok(()));
                    }

                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Poll::Ready(Err(err)),
                },

                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            };
        }
    }
}

pub(crate) struct ClientWriteHalf {
    inner: Arc<NamedPipeClient>,
}

impl AsyncWrite for ClientWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        loop {
            match self.inner.poll_write_ready(cx) {
                Poll::Ready(Ok(())) => match self.inner.try_write(buf) {
                    Ok(count) => return Poll::Ready(Ok(count)),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Poll::Ready(Err(err)),
                },

                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        self.poll_flush(cx)
    }
}

/// Ensure the server daemon is running and ready to receive connections
///
/// Returns false if the daemon process was already running or true if it had
/// to be started
pub(crate) async fn ensure_daemon(
    key: &DaemonKey,
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: Option<&LogOptions>,
) -> io::Result<bool> {
    let mut did_spawn = false;

    loop {
        match open_socket(key).await {
            Ok(Some(_)) => break,
            Ok(None) => {
                spawn_daemon(key, stop_on_disconnect, config_path.clone(), log_options)?;
                did_spawn = true;
                time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err),
        }
    }

    Ok(did_spawn)
}

/// Ensure the server daemon is running and ready to receive connections and
/// print the name of its pipe in the standard output
pub(crate) async fn print_socket(key: &DaemonKey, config_path: Option<PathBuf>) -> io::Result<()> {
    ensure_daemon(key, true, config_path, None).await?;
    println!("{}", get_pipe_name(key));
    Ok(())
}

/// Start listening on the pipe of `key` and accepting connections with the
/// provided [ServerFactory]
pub(crate) async fn run_daemon(
    key: &DaemonKey,
    factory: ServerFactory,
    config_path: Option<PathBuf>,
) -> io::Result<Infallible> {
    let mut prev_server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(get_pipe_name(key))?;

    loop {
        prev_server.connect().await?;
        let mut next_server = ServerOptions::new().create(get_pipe_name(key))?;
        swap(&mut prev_server, &mut next_server);

        let connection = factory.create(config_path.clone());
        if factory.is_closing() {
            // The client connects again, to a new daemon.
            continue;
        }
        let span = tracing::trace_span!("run_server");
        tokio::spawn(run_server(connection, next_server).instrument(span.or_current()));
    }
}

/// Async task driving a single client connection
async fn run_server(connection: ServerConnection, stream: NamedPipeServer) {
    let inner = Arc::new(stream);
    let read = ServerReadHalf {
        inner: inner.clone(),
    };
    let write = ServerWriteHalf { inner };
    connection.accept(read, write).await;
}

struct ServerReadHalf {
    inner: Arc<NamedPipeServer>,
}

impl AsyncRead for ServerReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            match self.inner.poll_read_ready(cx) {
                Poll::Ready(Ok(())) => match self.inner.try_read(buf.initialize_unfilled()) {
                    Ok(count) => {
                        buf.advance(count);
                        return Poll::Ready(Ok(()));
                    }

                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Poll::Ready(Err(err)),
                },

                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            };
        }
    }
}

struct ServerWriteHalf {
    inner: Arc<NamedPipeServer>,
}

impl AsyncWrite for ServerWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        loop {
            match self.inner.poll_write_ready(cx) {
                Poll::Ready(Ok(())) => match self.inner.try_write(buf) {
                    Ok(count) => return Poll::Ready(Ok(count)),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Poll::Ready(Err(err)),
                },

                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        self.poll_flush(cx)
    }
}
