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
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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
    let cache = tempfile::tempdir().unwrap();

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
