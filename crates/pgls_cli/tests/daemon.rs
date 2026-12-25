//! The daemon that `__print_socket` and `start` start, with a cache folder of the test, so that
//! its socket is the test's own.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Runs `command` with `cache` as the cache folder (`XDG_CACHE_HOME` on Linux, `HOME` on macOS),
/// and `stdout` as its standard output.
fn run(command: &str, cache: &Path, stdout: Stdio) -> Child {
    Command::new(env!("CARGO_BIN_EXE_postgres-language-server"))
        .arg(command)
        .env("XDG_CACHE_HOME", cache)
        .env("HOME", cache)
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Creates the folder of the socket and the logs below `cache`, and returns the path of the socket.
fn socket(cache: &Path) -> PathBuf {
    let folder = cache.join(if cfg!(target_os = "macos") {
        "Library/Caches/dev.supabase-community.pgls"
    } else {
        "pgls"
    });
    fs::create_dir_all(&folder).unwrap();
    folder.join(format!("pgls-socket-{}", pgls_env::VERSION))
}

/// The pids of the daemons that started with `cache`, from their logs: each logs its pid when it
/// starts.
fn daemon_pids(cache: &Path) -> BTreeSet<i32> {
    let mut pids = BTreeSet::new();
    for logs in [
        "pgls/pgls-logs",
        "Library/Caches/dev.supabase-community.pgls/pgls-logs",
    ] {
        let Ok(entries) = fs::read_dir(cache.join(logs)) else {
            continue;
        };
        for entry in entries {
            let log = fs::read_to_string(entry.unwrap().path()).unwrap();
            for rest in log.split("Running Server{pid=").skip(1) {
                let pid: String = rest.chars().take_while(char::is_ascii_digit).collect();
                pids.insert(pid.parse().unwrap());
            }
        }
    }
    pids
}

/// A cache folder in `/tmp`: in the temporary folder of macOS, the path of the socket would be
/// longer than a socket's path can be.
fn cache() -> tempfile::TempDir {
    tempfile::tempdir_in("/tmp").unwrap()
}

#[test]
fn concurrent_starts_start_one_daemon() {
    let cache = cache();

    let mut starts = [
        run("__print_socket", cache.path(), Stdio::null()),
        run("__print_socket", cache.path(), Stdio::null()),
    ];
    for start in &mut starts {
        assert!(start.wait().unwrap().success());
    }
    // A second daemon logs its start before it takes the socket.
    thread::sleep(Duration::from_millis(500));
    let pids = daemon_pids(cache.path());

    stop(&pids);
    // Two daemons on one socket: the one whose socket the other took ran forever.
    assert_eq!(pids.len(), 1, "daemons {pids:?}");
}

/// Stops the daemons: no client connected, so they wouldn't stop.
fn stop(pids: &BTreeSet<i32>) {
    for &pid in pids {
        // SAFETY: `kill` takes no pointer; the pid is a daemon of this test.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

#[test]
fn start_ends_its_output() {
    let cache = cache();

    let mut start = run("start", cache.path(), Stdio::piped());
    let mut stdout = start.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        let _ = sender.send(output);
    });
    // Its output ends when every process that holds it does, the daemon too.
    let output = receiver.recv_timeout(Duration::from_secs(10));
    assert!(start.wait().unwrap().success());
    stop(&daemon_pids(cache.path()));

    let output = output.expect("the output of `start` didn't end: the daemon holds it");
    assert!(
        output.contains("The server was successfully started"),
        "{output}"
    );
}

#[test]
fn start_replaces_the_socket_of_a_crashed_daemon() {
    let cache = cache();
    let socket = socket(cache.path());
    // The file stays when its listener is gone.
    drop(UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());

    let status = run("start", cache.path(), Stdio::null()).wait().unwrap();
    let pids = daemon_pids(cache.path());
    stop(&pids);

    assert!(status.success());
    assert_eq!(pids.len(), 1, "daemons {pids:?}");
}

#[test]
fn start_fails_when_the_daemon_exits() {
    let cache = cache();
    // A link into a missing folder: connecting finds no socket, so a daemon is started, which can't
    // create its socket there, and exits. A folder in place of the socket doesn't do on macOS, where
    // connecting to it fails with `ENOTSOCK` before a daemon is started.
    symlink(cache.path().join("missing/socket"), socket(cache.path())).unwrap();

    let start = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_postgres-language-server"))
        .arg("start")
        .env("XDG_CACHE_HOME", cache.path())
        .env("HOME", cache.path())
        .output()
        .unwrap();
    let duration = start.elapsed();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("the server process exited"), "{stderr}");
    assert!(stderr.contains("exit status: 1"), "{stderr}");
    // Long before the limit of 30 seconds.
    assert!(duration < Duration::from_secs(15), "{duration:?}");
}
