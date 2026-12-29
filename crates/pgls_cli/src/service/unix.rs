use std::{
    convert::Infallible,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, ErrorKind},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use super::launch::{DaemonKey, KEY_LENGTH_CHARS, Launch};
use super::{
    DAEMON_START_DURATION_MAX, DAEMONS_MAX, daemon_exited, daemon_not_ready, poll_interval,
    socket_file_name, socket_file_prefix,
};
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

/// The longest path of a socket: `sun_path` without its final NUL byte.
const SOCKET_PATH_BYTES_MAX: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

/// The folder of the sockets: the cache folder, or if their paths would be too long there, a folder
/// in `/tmp` for this cache folder, which only the user can access.
fn socket_folder() -> io::Result<PathBuf> {
    let cache = pgls_fs::ensure_cache_dir();
    let name_length = socket_file_prefix(pgls_env::VERSION).len() + 1 + KEY_LENGTH_CHARS;
    if cache.as_os_str().len() + 1 + name_length <= SOCKET_PATH_BYTES_MAX {
        return Ok(cache);
    }

    // SAFETY: takes no arguments and can't fail.
    let user = unsafe { libc::geteuid() };
    let mut hasher = DefaultHasher::new();
    cache.hash(&mut hasher);
    let folder = PathBuf::from(format!("/tmp/pgls-{user}-{:x}", hasher.finish()));
    match fs::DirBuilder::new().mode(0o700).create(&folder) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    // Another user could have created it, or a link in its place.
    let metadata = fs::symlink_metadata(&folder)?;
    if !metadata.is_dir() || metadata.uid() != user || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("other users can access {}", folder.display()),
        ));
    }
    Ok(folder)
}

/// Returns the filesystem path of the socket used to communicate with the
/// server daemon of `key`
fn get_socket_name(key: &DaemonKey) -> io::Result<PathBuf> {
    Ok(socket_folder()?.join(socket_file_name(key)))
}

/// Try to connect to the socket and wait for the connection to become ready
async fn try_connect(socket_name: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket_name).await?;
    stream
        .ready(Interest::READABLE | Interest::WRITABLE)
        .await?;
    Ok(stream)
}

/// Spawn the daemon server process in the background
fn spawn_daemon(
    launch: &Launch,
    stop_on_disconnect: bool,
    log_options: Option<&LogOptions>,
) -> io::Result<Child> {
    let mut cmd = Command::from(launch.command(stop_on_disconnect, log_options)?);
    debug!("command {:?}", &cmd);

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
/// `ConnectionRefused` if the socket file exists but no server process is listening on it, and
/// `ConnectionReset` if the daemon stopped before it accepted the connection
fn is_not_running(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
    )
}

/// Open a connection to the daemon server process, returning [None] if the
/// server is not running
pub(crate) async fn open_socket(
    key: &DaemonKey,
) -> io::Result<Option<(OwnedReadHalf, OwnedWriteHalf)>> {
    let socket_name = get_socket_name(key)?;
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
    let path = lock_path(socket_name);
    let start = time::Instant::now();
    loop {
        if let Some(file) = try_lock(&path)? {
            return Ok(file);
        }
        let waited = start.elapsed();
        if waited >= START_LOCK_DURATION_MAX {
            break;
        }
        time::sleep(poll_interval(waited)).await;
    }
    warn!(
        "Another process held {} for {START_LOCK_DURATION_MAX:?}",
        path.display()
    );
    Err(io::Error::new(
        ErrorKind::TimedOut,
        "another process is starting the daemon",
    ))
}

/// The file of [lock_daemon_start].
fn lock_path(socket_name: &Path) -> PathBuf {
    let mut path = socket_name.as_os_str().to_owned();
    path.push(LOCK_SUFFIX);
    path.into()
}

const LOCK_SUFFIX: &str = ".lock";

/// Takes the lock at `path`, unless another process holds it.
fn try_lock(path: &Path) -> io::Result<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: `flock` only takes the descriptor of `file`, which stays open.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // [remove_stale_sockets] may have removed the file since it was opened. Another process then
    // locks a new one.
    let locked = file.metadata()?;
    let is_current = fs::metadata(path)
        .is_ok_and(|current| (current.dev(), current.ino()) == (locked.dev(), locked.ino()));
    Ok(is_current.then_some(file))
}

/// The sockets in the [socket_folder]: those of `version`, or without one those of every version,
/// including sockets of which only the lock is left. Their daemons may have ended.
fn daemon_files(version: Option<&str>) -> io::Result<Vec<PathBuf>> {
    let folder = socket_folder()?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(&folder)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        let socket = match version {
            Some(_) => name,
            None => name.strip_suffix(LOCK_SUFFIX).unwrap_or(name),
        };
        let Some((prefix, key)) = socket.rsplit_once('-') else {
            continue;
        };
        let is_daemon = match version {
            Some(version) => prefix == socket_file_prefix(version),
            None => prefix.starts_with(&socket_file_prefix("")),
        };
        if !is_daemon || key.parse::<DaemonKey>().is_err() {
            continue;
        }
        if paths.len() == DAEMONS_MAX {
            warn!("More than {DAEMONS_MAX} sockets in {}", folder.display());
            break;
        }
        paths.push(folder.join(socket));
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The keys of the sockets of this version, whose daemons may have ended.
pub(crate) fn daemon_keys() -> io::Result<Vec<DaemonKey>> {
    let paths = daemon_files(Some(pgls_env::VERSION))?;
    Ok(paths
        .iter()
        .filter_map(|path| path.to_str()?.rsplit_once('-')?.1.parse().ok())
        .collect())
}

/// How long a daemon waits before [remove_stale_sockets]: until its first client has started.
const STALE_SOCKETS_DELAY: Duration = Duration::from_secs(5);

/// Removes the sockets, and their locks, that daemons left when they ended. Each project has a
/// socket of its own, and another one after a change of its variables, so they would add up.
async fn remove_stale_sockets(own_socket: &Path) -> io::Result<()> {
    for path in daemon_files(None)? {
        if path == own_socket {
            continue;
        }
        if let Err(error) = remove_if_stale(&path).await {
            warn!("Failed to remove {}: {error}", path.display());
        }
    }
    Ok(())
}

async fn remove_if_stale(socket: &Path) -> io::Result<()> {
    let lock_path = lock_path(socket);
    // Without the lock, a daemon that starts right now could lose its new socket.
    let Some(_lock) = try_lock(&lock_path)? else {
        return Ok(());
    };
    match UnixStream::connect(socket).await {
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => fs::remove_file(socket)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        // It runs, or belongs to another user.
        _ => return Ok(()),
    }
    fs::remove_file(&lock_path)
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
            return Err(daemon_not_ready(&error));
        }
        tokio::select! {
            status = daemon.wait() => return Err(daemon_exited(status?)),
            () = time::sleep(poll_interval(waited)) => {}
        }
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
    let socket_name = get_socket_name(launch.key())?;
    let _lock = lock_daemon_start(&socket_name).await?;

    info!("Trying to connect to socket {}", socket_name.display());
    match try_connect(&socket_name).await {
        Ok(_) => return Ok(false),
        Err(error) if is_not_running(&error) => {}
        Err(error) => return Err(error),
    }

    let mut daemon = spawn_daemon(launch, stop_on_disconnect, log_options)?;
    wait_for_daemon(&mut daemon, &socket_name).await?;
    Ok(true)
}

/// Ensure the server daemon is running and ready to receive connections and
/// print the name of its socket in the standard output
pub(crate) async fn print_socket(launch: &Launch) -> io::Result<()> {
    ensure_daemon(launch, true, None).await?;
    println!("{}", get_socket_name(launch.key())?.display());
    Ok(())
}

/// Start listening on the socket of `launch` and accepting connections with the
/// provided [ServerFactory]
pub(crate) async fn run_daemon(launch: &Launch, factory: ServerFactory) -> io::Result<Infallible> {
    let path = get_socket_name(launch.key())?;

    info!("Trying to connect to socket {}", path.display());

    // Try to remove the socket file if it already exists
    if path.exists() {
        info!("Remove socket folder {}", path.display());
        fs::remove_file(&path)?;
    }

    let listener = UnixListener::bind(&path)?;

    tokio::spawn(async move {
        time::sleep(STALE_SOCKETS_DELAY).await;
        if let Err(error) = remove_stale_sockets(&path).await {
            warn!("Failed to remove the sockets of daemons that ended: {error}");
        }
    });

    loop {
        let (stream, _) = listener.accept().await?;
        // Closes the connection of a client that comes too late: it connects again, to a new daemon.
        let Some(connection) = factory.try_create(launch.config_path()) else {
            continue;
        };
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
}
