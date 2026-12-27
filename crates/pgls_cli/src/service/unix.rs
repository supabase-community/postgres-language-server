use std::{
    convert::Infallible,
    env,
    ffi::OsString,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, ErrorKind},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use super::key::{DaemonKey, KEY_LENGTH_CHARS};
use super::{DAEMONS_MAX, socket_file_name, socket_file_prefix};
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

/// Try to connect to the socket of `key` and wait for the connection to become ready
async fn try_connect(key: &DaemonKey) -> io::Result<UnixStream> {
    let socket_name = get_socket_name(key)?;
    info!("Trying to connect to socket {}", socket_name.display());
    let stream = UnixStream::connect(socket_name).await?;
    stream
        .ready(Interest::READABLE | Interest::WRITABLE)
        .await?;
    Ok(stream)
}

/// Spawn the daemon server process in the background
fn spawn_daemon(
    key: &DaemonKey,
    stop_on_disconnect: bool,
    config_path: Option<PathBuf>,
    log_options: Option<&LogOptions>,
) -> io::Result<Child> {
    let binary = env::current_exe()?;

    let mut cmd = Command::new(binary);
    debug!("command {:?}", &cmd);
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
/// `ConnectionReset` if the process stopped listening before it accepted the connection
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
    match try_connect(key).await {
        Ok(socket) => Ok(Some(socket.into_split())),
        Err(err) if is_not_running(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// How many times [lock_daemon_start] tries to take the lock while another process holds it,
/// 50 ms apart.
const START_LOCK_ATTEMPTS_MAX: usize = 100;

/// Takes the lock that lets one process at a time start the daemon. Two processes that both find
/// no daemon would otherwise both start one, and the second would take the socket of the first,
/// which then runs without clients forever.
///
/// The lock is held until the returned file is dropped, or the process ends.
async fn lock_daemon_start(key: &DaemonKey) -> io::Result<fs::File> {
    let path = lock_path(key)?;
    for _ in 0..START_LOCK_ATTEMPTS_MAX {
        if let Some(file) = try_lock(&path)? {
            return Ok(file);
        }
        time::sleep(Duration::from_millis(50)).await;
    }
    warn!(
        "Another process held {} for {START_LOCK_ATTEMPTS_MAX} attempts",
        path.display()
    );
    Err(io::Error::new(
        ErrorKind::TimedOut,
        "another process is starting the daemon",
    ))
}

/// The file of [lock_daemon_start].
fn lock_path(key: &DaemonKey) -> io::Result<PathBuf> {
    let mut path = get_socket_name(key)?.into_os_string();
    path.push(LOCK_SUFFIX);
    Ok(path.into())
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

/// Removes the sockets, and their locks, that daemons left when they ended. Each environment has a
/// socket of its own, so with a password that changes every day they would add up.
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
    let mut lock_path = socket.as_os_str().to_owned();
    lock_path.push(LOCK_SUFFIX);
    // Without the lock, a daemon that starts right now could lose its new socket.
    let Some(_lock) = try_lock(Path::new(&lock_path))? else {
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

/// How often [ensure_daemon] tries to connect to a daemon that it started, and how long it waits in
/// between: 4 seconds in total, less than another process waits in [lock_daemon_start]. A daemon
/// usually listens after some 20 ms, but on a machine that is short of CPU it takes far longer, and
/// one that fails exits, which ends the wait at once.
const CONNECT_ATTEMPTS_MAX: usize = 200;
const CONNECT_INTERVAL: Duration = Duration::from_millis(20);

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
    let _lock = lock_daemon_start(key).await?;
    let mut current_child: Option<Child> = None;
    let mut last_error = None;

    // Try to initialize the connection a few times
    for _ in 0..CONNECT_ATTEMPTS_MAX {
        // Try to open a connection on the global socket
        match try_connect(key).await {
            // The connection is open and ready
            Ok(_) => {
                return Ok(current_child.is_some());
            }

            // There's no process listening on the global socket
            Err(err) if is_not_running(&err) => {
                last_error = Some(err);

                match &mut current_child {
                    Some(current_child) => {
                        // If we have a handle to the daemon process, wait for a few
                        // milliseconds for it to exit, or retry the connection
                        tokio::select! {
                            result = current_child.wait() => {
                                let _status = result?;
                                return Err(io::Error::new(
                                    io::ErrorKind::ConnectionReset,
                                    "the server process exited before the connection could be established",
                                ));
                            }
                            _ = time::sleep(CONNECT_INTERVAL) => {}
                        }
                    }
                    _ => {
                        // Spawn the daemon process and wait a few milliseconds for
                        // it to become ready then retry the connection
                        current_child = Some(spawn_daemon(
                            key,
                            stop_on_disconnect,
                            config_path.clone(),
                            log_options,
                        )?);
                        time::sleep(CONNECT_INTERVAL).await;
                    }
                }
            }

            Err(err) => return Err(err),
        }
    }

    // If the connection couldn't be opened after all tries fail with the last
    // error message from the OS, or a generic error message otherwise
    Err(last_error.unwrap_or_else(|| io::Error::other("could not connect to the daemon socket")))
}

/// Ensure the server daemon is running and ready to receive connections and
/// print the name of its socket in the standard output
pub(crate) async fn print_socket(key: &DaemonKey, config_path: Option<PathBuf>) -> io::Result<()> {
    ensure_daemon(key, true, config_path, None).await?;
    println!("{}", get_socket_name(key)?.display());
    Ok(())
}

/// Start listening on the socket of `key` and accepting connections with the
/// provided [ServerFactory]
pub(crate) async fn run_daemon(
    key: &DaemonKey,
    factory: ServerFactory,
    config_path: Option<PathBuf>,
) -> io::Result<Infallible> {
    let path = get_socket_name(key)?;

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
        let connection = factory.create(config_path.clone());
        if factory.is_closing() {
            // The client connects again, to a new daemon.
            continue;
        }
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
