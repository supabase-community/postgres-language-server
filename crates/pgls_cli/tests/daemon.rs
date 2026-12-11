//! The daemon that `__print_socket` starts, with a cache folder of the test, so that its socket
//! is the test's own.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

/// Starts `__print_socket` with `cache` as the cache folder (`XDG_CACHE_HOME` on Linux, `HOME`
/// on macOS).
fn print_socket(cache: &Path) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_postgres-language-server"));
    cmd.arg("__print_socket")
        .env("XDG_CACHE_HOME", cache)
        .env("HOME", cache)
        // The daemon inherits the command's stdout and keeps it open, so only the command's exit
        // says that it is done.
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().unwrap()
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

    let mut starts = [print_socket(cache.path()), print_socket(cache.path())];
    for start in &mut starts {
        assert!(start.wait().unwrap().success());
    }
    // A second daemon logs its start before it takes the socket.
    thread::sleep(Duration::from_millis(500));
    let pids = daemon_pids(cache.path());

    // No client connected, so the daemons wouldn't stop.
    for &pid in &pids {
        // SAFETY: `kill` takes no pointer; the pid is a daemon of this test.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    // Two daemons on one socket: the one whose socket the other took ran forever.
    assert_eq!(pids.len(), 1, "daemons {pids:?}");
}
