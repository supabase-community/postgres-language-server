use std::{
    convert::Infallible,
    env, fs,
    io::{self, ErrorKind},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use super::{DAEMON_START_DURATION_MAX, poll_interval};
use crate::commands::LogOptions;
use pgls_lsp::{ServerConnection, ServerFactory};
use tokio::{
    io::Interest,
    net::{
        UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    process::{Child, Command},
    time,
};
use tracing::{Instrument, debug, info, warn};

/// Returns the filesystem path of the global socket used to communicate with
/// the server daemon
fn get_socket_name() -> PathBuf {
    pgls_fs::ensure_cache_dir().join(format!("pgls-socket-{}", pgls_env::VERSION))
}

/// Try to connect to the global socket and wait for the connection to become ready
async fn try_connect(socket_name: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket_name).await?;
    stream
        .ready(Interest::READABLE | Interest::WRITABLE)
        .await?;
    Ok(stream)
}

/// Spawn the daemon server process in the background
fn spawn_daemon(
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: Option<&LogOptions>,
) -> io::Result<Child> {
    let binary = env::current_exe()?;

    let mut cmd = Command::new(binary);
    debug!("command {:?}", &cmd);
    cmd.arg("__run_server");

    if stop_on_disconnect {
        cmd.arg("--stop-on-disconnect");
    }
    if let Some(config_path) = config_path {
        cmd.arg(format!("--config-path={}", config_path.display()));
    }
    if let Some(log_options) = log_options {
        cmd.args(log_options.args());
    }
    // The daemon outlives the command that starts it, so it doesn't hold the command's input and
    // output: a reader of the output would wait for the daemon to stop. It logs to files.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Create a new session for the process and make it the leader, this will
    // ensures that the child process is fully detached from its parent and will
    // continue running in the background even after the parent process exits
    //
    // SAFETY: This closure runs in the forked child process before it starts
    // executing, this is a highly unsafe environment because the process isn't
    // running yet so seemingly innocuous operation like allocating memory may
    // hang indefinitely.
    // The only thing we do here is issuing a syscall, which is safe to do in
    // this state but still "unsafe" in Rust semantics because it's technically
    // mutating the shared global state of the process
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }

    let child = cmd.spawn()?;
    Ok(child)
}

/// Whether `error` of [try_connect] says that no daemon is running. The OS returns
/// `ConnectionRefused` if the socket file exists but no server process is listening on it
fn is_not_running(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

/// Open a connection to the daemon server process, returning [None] if the
/// server is not running
pub(crate) async fn open_socket() -> io::Result<Option<(OwnedReadHalf, OwnedWriteHalf)>> {
    let socket_name = get_socket_name();
    info!("Trying to connect to socket {}", socket_name.display());
    match try_connect(&socket_name).await {
        Ok(socket) => Ok(Some(socket.into_split())),
        Err(err) if is_not_running(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// How long [lock_daemon_start] waits for another process to release the lock: longer than that
/// process waits for its daemon.
const START_LOCK_DURATION_MAX: Duration =
    DAEMON_START_DURATION_MAX.saturating_add(Duration::from_secs(5));

/// Takes the lock that lets one process at a time start the daemon. Two processes that both find
/// no daemon would otherwise both start one, and the second would take the socket of the first,
/// which then runs without clients forever.
///
/// The lock is held until the returned file is dropped, or the process ends.
async fn lock_daemon_start(socket_name: &Path) -> io::Result<fs::File> {
    let mut path = socket_name.as_os_str().to_owned();
    path.push(".lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    let start = time::Instant::now();
    loop {
        // SAFETY: `flock` only takes the descriptor of `file`, which stays open.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::WouldBlock {
            return Err(error);
        }
        let waited = start.elapsed();
        if waited >= START_LOCK_DURATION_MAX {
            break;
        }
        time::sleep(poll_interval(waited)).await;
    }
    warn!(
        "Another process held {} for {START_LOCK_DURATION_MAX:?}",
        PathBuf::from(&path).display()
    );
    Err(io::Error::new(
        ErrorKind::TimedOut,
        "another process is starting the daemon",
    ))
}

/// Waits until `daemon`, which was just started, accepts connections on the socket.
///
/// Fails at once if it exits, and stops it if it isn't ready after [DAEMON_START_DURATION_MAX]:
/// the next start would otherwise start a second one next to it.
async fn wait_for_daemon(daemon: &mut Child, socket_name: &Path) -> io::Result<()> {
    let start = time::Instant::now();
    loop {
        let error = match try_connect(socket_name).await {
            Ok(_) => return Ok(()),
            Err(error) if is_not_running(&error) => error,
            Err(error) => return Err(error),
        };
        let waited = start.elapsed();
        if waited >= DAEMON_START_DURATION_MAX {
            warn!("The daemon wasn't ready after {DAEMON_START_DURATION_MAX:?}");
            daemon.start_kill()?;
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                format!("the daemon wasn't ready after {DAEMON_START_DURATION_MAX:?}: {error}"),
            ));
        }
        tokio::select! {
            status = daemon.wait() => {
                return Err(io::Error::new(
                    ErrorKind::ConnectionReset,
                    format!(
                        "the server process exited before the connection could be established ({}), its log has the reason",
                        status?
                    ),
                ));
            }
            () = time::sleep(poll_interval(waited)) => {}
        }
    }
}

/// Ensure the server daemon is running and ready to receive connections
///
/// Returns false if the daemon process was already running or true if it had
/// to be started
pub(crate) async fn ensure_daemon(
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: Option<&LogOptions>,
) -> io::Result<bool> {
    let socket_name = get_socket_name();
    let _lock = lock_daemon_start(&socket_name).await?;

    info!("Trying to connect to socket {}", socket_name.display());
    match try_connect(&socket_name).await {
        Ok(_) => return Ok(false),
        Err(error) if is_not_running(&error) => {}
        Err(error) => return Err(error),
    }

    let mut daemon = spawn_daemon(stop_on_disconnect, config_path, log_options)?;
    wait_for_daemon(&mut daemon, &socket_name).await?;
    Ok(true)
}

/// Ensure the server daemon is running and ready to receive connections and
/// print the global socket name in the standard output
pub(crate) async fn print_socket() -> io::Result<()> {
    ensure_daemon(true, None, None).await?;
    println!("{}", get_socket_name().display());
    Ok(())
}

/// Start listening on the global socket and accepting connections with the
/// provided [ServerFactory]
pub(crate) async fn run_daemon(
    factory: ServerFactory,
    config_path: Option<PathBuf>,
) -> io::Result<Infallible> {
    let path = get_socket_name();

    info!("Trying to connect to socket {}", path.display());

    // Try to remove the socket file if it already exists
    if path.exists() {
        info!("Remove socket folder {}", path.display());
        fs::remove_file(&path)?;
    }

    let listener = UnixListener::bind(path)?;

    loop {
        let (stream, _) = listener.accept().await?;
        let connection = factory.create(config_path.clone());
        let span = tracing::trace_span!("run_server");
        info!("Accepted connection");
        tokio::spawn(run_server(connection, stream).instrument(span.or_current()));
    }
}

/// Async task driving a single client connection
async fn run_server(connection: ServerConnection, stream: UnixStream) {
    let (read, write) = stream.into_split();
    connection.accept(read, write).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that runs until the test ends, in place of a daemon.
    fn running_process() -> Child {
        Command::new("sleep")
            .arg("600")
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// How long [wait_for_daemon] waits, in the paused time of the test, for a daemon that listens
    /// after `start_duration`.
    async fn wait_for_start(start_duration: Duration) -> Duration {
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let socket_name = folder.path().join("socket");
        let listener = tokio::spawn({
            let socket_name = socket_name.clone();
            async move {
                time::sleep(start_duration).await;
                UnixListener::bind(socket_name).unwrap()
            }
        });

        let start = time::Instant::now();
        wait_for_daemon(&mut running_process(), &socket_name)
            .await
            .unwrap();
        let waited = start.elapsed();
        drop(listener.await.unwrap());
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
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        let mut daemon = running_process();

        let error = wait_for_daemon(&mut daemon, &folder.path().join("socket"))
            .await
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
        assert!(!daemon.wait().await.unwrap().success());
    }

    #[test]
    fn long_waits_poll_rarely() {
        let mut waited = Duration::ZERO;
        let mut polls = 0;
        while waited < DAEMON_START_DURATION_MAX {
            waited += poll_interval(waited);
            polls += 1;
        }
        assert!(polls < 700, "{polls} polls");
    }
}
