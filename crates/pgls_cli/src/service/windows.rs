use std::{
    convert::Infallible,
    fs,
    io::{self, ErrorKind},
    mem::swap,
    os::windows::{io::AsRawHandle, process::CommandExt},
    pin::Pin,
    process::Child,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use super::launch::{DaemonKey, Launch};
use super::{
    DAEMON_START_DURATION_MAX, DAEMONS_MAX, daemon_exited, daemon_not_ready, poll_interval,
    socket_file_name, socket_file_prefix,
};
use crate::commands::LogOptions;
use pgls_lsp::{ServerConnection, ServerFactory};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    time,
};
use tracing::{Instrument, debug, warn};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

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

/// How long [try_connect] waits for a busy pipe. The daemon serves a new instance of the pipe as soon
/// as a client took the last one, so it is only busy for longer if the daemon is stuck.
const PIPE_BUSY_DURATION_MAX: Duration = Duration::from_secs(30);

/// Try to connect to the pipe and wait for the connection to become ready
async fn try_connect(pipe_name: &str) -> io::Result<NamedPipeClient> {
    let start = time::Instant::now();
    loop {
        let error = match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(client),
            // If the connection failed with ERROR_PIPE_BUSY, wait a few
            // milliseconds then retry the connection (we should be using
            // WaitNamedPipe here but that's not exposed by tokio / mio)
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => e,
            Err(e) => return Err(e),
        };
        let waited = start.elapsed();
        if waited >= PIPE_BUSY_DURATION_MAX {
            warn!("The pipe of the daemon was busy for {PIPE_BUSY_DURATION_MAX:?}");
            return Err(error);
        }
        time::sleep(poll_interval(waited)).await;
    }
}

/// Process creation flag from the Win32 API, ensures the process is created
/// in its own group and will not be killed when the parent process exits
const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

/// Keeps the daemon from inheriting the input and output of this process. A new process inherits
/// every inheritable handle, not only those it is given as its own input and output, and those that
/// this process got from its parent are inheritable.
fn keep_standard_handles() {
    for handle in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        // SAFETY: takes no pointer. A process without the handle has a null one, for which this
        // fails.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            debug!(
                "The daemon may inherit a standard handle: {}",
                io::Error::last_os_error()
            );
        }
    }
}

/// Spawn the daemon server process in the background
fn spawn_daemon(
    launch: &Launch,
    stop_on_disconnect: bool,
    log_options: Option<&LogOptions>,
) -> io::Result<Child> {
    let mut cmd = launch.command(stop_on_disconnect, log_options)?;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    keep_standard_handles();

    cmd.spawn()
}

/// Open a connection to the daemon server process, returning [None] if the
/// server is not running
pub(crate) async fn open_socket(
    key: &DaemonKey,
) -> io::Result<Option<(ClientReadHalf, ClientWriteHalf)>> {
    match try_connect(&get_pipe_name(key)).await {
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

/// Waits until `daemon`, which was just started, accepts connections on the pipe.
///
/// Fails at once if it exits, and stops it if it isn't ready after [DAEMON_START_DURATION_MAX].
///
/// Two processes that both find no daemon both start one. Only one of the two can create the pipe
/// (`first_pipe_instance` in [run_daemon]), the other exits. So this checks whether the daemon
/// exited before it connects: if it did because of the other one, the pipe exists by then.
async fn wait_for_daemon(daemon: &mut Child, pipe_name: &str) -> io::Result<()> {
    let start = time::Instant::now();
    loop {
        let exited = daemon.try_wait()?;
        let error = match try_connect(pipe_name).await {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => error,
            Err(error) => return Err(error),
        };
        if let Some(status) = exited {
            return Err(daemon_exited(status));
        }
        let waited = start.elapsed();
        if waited >= DAEMON_START_DURATION_MAX {
            warn!("The daemon wasn't ready after {DAEMON_START_DURATION_MAX:?}");
            daemon.kill()?;
            return Err(daemon_not_ready(&error));
        }
        time::sleep(poll_interval(waited)).await;
    }
}

/// Ensure the server daemon is running and ready to receive connections
///
/// Returns false if the daemon process was already running or true if it had
/// to be started
pub(crate) async fn ensure_daemon(
    launch: &Launch,
    stop_on_disconnect: bool,
    log_options: Option<&LogOptions>,
) -> io::Result<bool> {
    if open_socket(launch.key()).await?.is_some() {
        return Ok(false);
    }

    let mut daemon = spawn_daemon(launch, stop_on_disconnect, log_options)?;
    wait_for_daemon(&mut daemon, &get_pipe_name(launch.key())).await?;
    Ok(true)
}

/// Ensure the server daemon is running and ready to receive connections and
/// print the name of its pipe in the standard output
pub(crate) async fn print_socket(launch: &Launch) -> io::Result<()> {
    ensure_daemon(launch, true, None).await?;
    println!("{}", get_pipe_name(launch.key()));
    Ok(())
}

/// Start listening on the pipe of `launch` and accepting connections with the
/// provided [ServerFactory]
pub(crate) async fn run_daemon(launch: &Launch, factory: ServerFactory) -> io::Result<Infallible> {
    let pipe_name = get_pipe_name(launch.key());
    let mut prev_server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_name)?;

    loop {
        prev_server.connect().await?;
        let mut next_server = ServerOptions::new().create(&pipe_name)?;
        swap(&mut prev_server, &mut next_server);

        // Closes the connection of a client that comes too late: it connects again, to a new daemon.
        let Some(connection) = factory.try_create(launch.config_path()) else {
            continue;
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// A process that runs until the test ends, in place of a daemon.
    struct RunningProcess(Child);

    impl RunningProcess {
        fn start() -> Self {
            let child = Command::new("ping")
                .args(["-n", "600", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            Self(child)
        }
    }

    impl Drop for RunningProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A pipe of the test `name` of this process.
    fn test_pipe_name(name: &str) -> String {
        format!(r"\\.\pipe\pgls-test-{}-{name}", std::process::id())
    }

    /// How long [wait_for_daemon] waits, in the paused time of the test, for a daemon that listens
    /// after `start_duration`.
    async fn wait_for_start(start_duration: Duration) -> Duration {
        let pipe_name = test_pipe_name(&format!("start-{}", start_duration.as_millis()));
        let server = tokio::spawn({
            let pipe_name = pipe_name.clone();
            async move {
                time::sleep(start_duration).await;
                ServerOptions::new()
                    .first_pipe_instance(true)
                    .create(pipe_name)
                    .unwrap()
            }
        });

        let start = time::Instant::now();
        wait_for_daemon(&mut RunningProcess::start().0, &pipe_name)
            .await
            .unwrap();
        let waited = start.elapsed();
        drop(server.await.unwrap());
        waited
    }

    #[tokio::test(start_paused = true)]
    async fn connects_soon_after_the_daemon_listens() {
        for start_ms in [1, 20, 100, 400] {
            let start_duration = Duration::from_millis(start_ms);
            let waited = wait_for_start(start_duration).await;
            // A tenth of the wait, the shortest pause, and tokio's timer, which rounds up to a
            // millisecond. Not taken from `poll_interval`, which this tests.
            let late_max = start_duration / 10 + Duration::from_millis(4);
            assert!(
                waited <= start_duration + late_max,
                "waited {waited:?} for a start of {start_duration:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_a_slow_daemon() {
        wait_for_start(Duration::from_secs(20)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn stops_a_daemon_that_never_listens() {
        let mut daemon = RunningProcess::start();

        let error = wait_for_daemon(&mut daemon.0, &test_pipe_name("never"))
            .await
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
        assert!(!daemon.0.wait().unwrap().success());
    }

    /// The only instance of the pipe is taken until the daemon serves the next one.
    #[tokio::test(start_paused = true)]
    async fn connects_soon_after_the_pipe_is_free() {
        let pipe_name = test_pipe_name("busy");
        let _first = ServerOptions::new().create(&pipe_name).unwrap();
        let _client = try_connect(&pipe_name).await.unwrap();
        let next = tokio::spawn({
            let pipe_name = pipe_name.clone();
            async move {
                time::sleep(Duration::from_millis(1)).await;
                ServerOptions::new().create(pipe_name).unwrap()
            }
        });

        let start = time::Instant::now();
        let _second = try_connect(&pipe_name).await.unwrap();
        let waited = start.elapsed();

        drop(next.await.unwrap());
        assert!(waited <= Duration::from_millis(5), "waited {waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pipe_that_stays_busy_fails() {
        let pipe_name = test_pipe_name("stuck");
        let _server = ServerOptions::new().create(&pipe_name).unwrap();
        let _client = try_connect(&pipe_name).await.unwrap();

        let error = try_connect(&pipe_name).await.unwrap_err();

        assert_eq!(error.raw_os_error(), Some(ERROR_PIPE_BUSY), "{error}");
    }
}
