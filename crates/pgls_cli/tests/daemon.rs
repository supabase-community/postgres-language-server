//! The daemon that `__print_socket`, `start` and `lsp-proxy` start.
//!
//! Its socket is that of the folder of the test. On Windows, where all pipes are in one place, `stop`
//! ends the daemons of every test, so the tests take turns.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// How long a test waits for something that takes milliseconds before it fails. Longer than the 30
/// seconds that a start waits for its daemon, so that the error of the start is seen.
const WAIT_DURATION_MAX: Duration = Duration::from_secs(60);

#[cfg(unix)]
mod platform {
    pub(crate) fn is_running(pid: u32) -> bool {
        // SAFETY: `kill` takes no pointer; signal 0 only checks that the process exists.
        unsafe { libc::kill(pid.cast_signed(), 0) == 0 }
    }

    pub(crate) fn kill(pid: u32) {
        // SAFETY: `kill` takes no pointer; the pid is a daemon of this test.
        unsafe { libc::kill(pid.cast_signed(), libc::SIGKILL) };
    }
}

#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::io;
    use std::mem::size_of_val;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
        JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOBOBJECTINFOCLASS, JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    fn open(pid: u32, access: u32) -> Option<OwnedHandle> {
        // SAFETY: takes no pointer. The handle is new, so it has no other owner.
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            (!handle.is_null()).then(|| OwnedHandle::from_raw_handle(handle))
        }
    }

    pub(crate) fn is_running(pid: u32) -> bool {
        open(pid, PROCESS_SYNCHRONIZE).is_some_and(|process| {
            // SAFETY: the handle is open.
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT }
        })
    }

    pub(crate) fn kill(pid: u32) {
        if let Some(process) = open(pid, PROCESS_TERMINATE) {
            // SAFETY: the handle is open.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
        }
    }

    /// The lock that lets one test at a time use the pipe, also across the processes of nextest.
    pub(crate) fn take_turn() -> File {
        let path = std::env::temp_dir().join("pgls-daemon-tests.lock");
        let file = File::create(path).unwrap();
        file.lock().unwrap();
        file
    }

    /// The processes of a test and those they start. Windows ends them all when the job is closed,
    /// also when the test is killed.
    pub(crate) struct Job(OwnedHandle);

    impl Job {
        pub(crate) fn new() -> Self {
            // SAFETY: both pointers may be null. The handle is new, so it has no other owner.
            let job = unsafe {
                let handle = CreateJobObjectW(null(), null());
                assert!(!handle.is_null(), "{}", io::Error::last_os_error());
                Self(OwnedHandle::from_raw_handle(handle))
            };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            job.set(JobObjectExtendedLimitInformation, &limits);
            job
        }

        /// Lets the processes use `rate` hundredths of a percent of the machine's CPU time together.
        pub(crate) fn limit_cpu(&self, rate: u32) {
            let mut limit = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                    | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                ..Default::default()
            };
            limit.Anonymous.CpuRate = rate;
            self.set(JobObjectCpuRateControlInformation, &limit);
        }

        fn set<T>(&self, class: JOBOBJECTINFOCLASS, information: &T) {
            // SAFETY: the callers pass the structure of `class`, which lives until the call returns.
            let result = unsafe {
                SetInformationJobObject(
                    self.0.as_raw_handle(),
                    class,
                    std::ptr::from_ref(information).cast(),
                    size_of_val(information).try_into().unwrap(),
                )
            };
            assert!(result != 0, "{}", io::Error::last_os_error());
        }

        /// Adds `child`, which was just spawned: it takes milliseconds until it starts a daemon.
        pub(crate) fn add(&self, child: &Child) {
            // SAFETY: both handles are open.
            let result =
                unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) };
            assert!(result != 0, "{}", io::Error::last_os_error());
        }
    }
}

/// A process that is killed when the test ends, also when it fails.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The folders of a test, and the daemons that started in them, which are killed when it ends.
struct Sandbox {
    #[cfg(windows)]
    job: platform::Job,
    cache: tempfile::TempDir,
    /// Dropped last: the next test starts when nothing of this one runs.
    #[cfg(windows)]
    _turn: fs::File,
}

impl Sandbox {
    fn new() -> Self {
        #[cfg(windows)]
        let turn = platform::take_turn();
        // In the temporary folder of macOS, the path of the socket would be longer than a socket's
        // path can be.
        #[cfg(unix)]
        let cache = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let cache = tempfile::tempdir().unwrap();
        Self {
            #[cfg(windows)]
            job: platform::Job::new(),
            cache,
            #[cfg(windows)]
            _turn: turn,
        }
    }

    /// `command` with the cache folder of the test (`XDG_CACHE_HOME` on Linux, `HOME` on macOS), and
    /// without a database.
    fn command(&self, command: &str) -> Command {
        let mut result = Command::new(env!("CARGO_BIN_EXE_postgres-language-server"));
        result
            .arg(command)
            .current_dir(self.cache.path())
            .env("XDG_CACHE_HOME", self.cache.path())
            .env("HOME", self.cache.path())
            .env("PGLS_LOG_PATH", self.cache.path().join("logs"))
            .env_remove("DATABASE_URL")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        result
    }

    fn spawn(&self, command: &mut Command) -> Process {
        let child = Process(command.spawn().unwrap());
        #[cfg(windows)]
        self.job.add(&child.0);
        child
    }

    /// Runs `command` until it ends, and returns whether it succeeded.
    fn run(&self, command: &str) -> bool {
        let mut process = self.spawn(&mut self.command(command));
        process.0.wait().unwrap().success()
    }

    /// An editor that starts the language server, and sends `initialize`.
    fn open_editor(&self) -> Editor {
        let start = Instant::now();
        let mut process = self.spawn(
            self.command("lsp-proxy")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        );
        let request =
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#;
        let mut stdin = process.0.stdin.take().unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n{request}", request.len()).unwrap();
        stdin.flush().unwrap();

        let mut stdout = process.0.stdout.take().unwrap();
        let (sender, reply) = mpsc::channel();
        thread::spawn(move || {
            let mut header = [0; "Content-Length: ".len()];
            let is_reply = stdout.read_exact(&mut header).is_ok();
            let _ = sender.send(is_reply.then(|| start.elapsed()));
            // Until the editor is closed, so that the server can write.
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        });
        Editor {
            process,
            _stdin: stdin,
            reply,
        }
    }

    /// The logs of the daemons.
    fn logs(&self) -> String {
        let Ok(entries) = fs::read_dir(self.cache.path().join("logs")) else {
            return String::new();
        };
        entries
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect()
    }

    /// The pids of the daemons that started: each logs its pid when it starts.
    fn daemon_pids(&self) -> BTreeSet<u32> {
        self.logs()
            .split("Running Server{pid=")
            .skip(1)
            .map(|rest| {
                let pid: String = rest.chars().take_while(char::is_ascii_digit).collect();
                pid.parse().unwrap()
            })
            .collect()
    }

    fn running_daemons(&self) -> BTreeSet<u32> {
        let mut pids = self.daemon_pids();
        pids.retain(|&pid| platform::is_running(pid));
        pids
    }

    /// The one daemon that runs after several starts at once.
    fn assert_one_daemon(&self) {
        // A second daemon logs its start before it takes the socket.
        thread::sleep(Duration::from_millis(500));
        // On Windows, each of the starts may start one, but only one gets the pipe.
        let daemons = if cfg!(windows) {
            self.running_daemons()
        } else {
            self.daemon_pids()
        };
        // Two daemons on one socket: the one whose socket the other took ran forever.
        assert_eq!(daemons.len(), 1, "daemons {daemons:?}\n{}", self.logs());
    }

    /// Kills the daemons that run, and waits until they ended.
    fn kill_daemons(&self) {
        for pid in self.running_daemons() {
            platform::kill(pid);
        }
        self.wait_until_no_daemon_runs();
    }

    fn wait_until_no_daemon_runs(&self) {
        let start = Instant::now();
        while !self.running_daemons().is_empty() {
            assert!(
                start.elapsed() < WAIT_DURATION_MAX,
                "daemons still run: {:?}",
                self.running_daemons()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // A second panic would abort the test, and hide the first.
        if thread::panicking() {
            for pid in self.running_daemons() {
                platform::kill(pid);
            }
        } else {
            self.kill_daemons();
        }
    }
}

struct Editor {
    process: Process,
    _stdin: std::process::ChildStdin,
    reply: Receiver<Option<Duration>>,
}

impl Editor {
    /// How long it took from the start until the server replied to `initialize`.
    fn wait_for_reply(&self) -> Duration {
        self.reply
            .recv_timeout(WAIT_DURATION_MAX)
            .expect("no reply to `initialize` in time")
            .expect("the server closed the connection without a reply")
    }
}

/// The socket of a daemon that was started and killed. The file stays when its listener is gone.
#[cfg(unix)]
fn socket_of_a_killed_daemon(sandbox: &Sandbox) -> PathBuf {
    let output_path = sandbox.cache.path().join("output");
    let mut command = sandbox.command("__print_socket");
    command.stdout(fs::File::create(&output_path).unwrap());
    assert!(sandbox.spawn(&mut command).0.wait().unwrap().success());
    sandbox.kill_daemons();
    let socket = PathBuf::from(fs::read_to_string(output_path).unwrap().trim_end());
    assert!(socket.exists());
    socket
}

#[test]
fn concurrent_starts_start_one_daemon() {
    let sandbox = Sandbox::new();

    let mut starts = [
        sandbox.spawn(&mut sandbox.command("__print_socket")),
        sandbox.spawn(&mut sandbox.command("__print_socket")),
    ];
    for start in &mut starts {
        assert!(start.0.wait().unwrap().success());
    }

    sandbox.assert_one_daemon();
}

#[test]
fn editors_that_open_at_once_share_one_daemon() {
    // Several times: the starts don't race each time.
    for _ in 0..5 {
        let sandbox = Sandbox::new();

        let editors = [sandbox.open_editor(), sandbox.open_editor()];
        for editor in &editors {
            editor.wait_for_reply();
        }

        sandbox.assert_one_daemon();
    }
}

/// Prints the time of a start, which CI shows for each platform (`.config/nextest.toml`).
#[test]
fn measures_the_start() {
    let sandbox = Sandbox::new();
    let mut durations = Vec::new();
    for _ in 0..9 {
        let editor = sandbox.open_editor();
        durations.push(editor.wait_for_reply());
        drop(editor);
        sandbox.kill_daemons();
    }
    durations.sort();
    println!(
        "from starting `lsp-proxy` without a daemon to the reply to `initialize`: median {:?} of {durations:?}",
        durations[durations.len() / 2]
    );
}

/// How many times the reload test replaces the editor. More with `PGLS_RELOAD_ROUNDS`.
fn reload_rounds() -> u64 {
    std::env::var("PGLS_RELOAD_ROUNDS").map_or(20, |rounds| rounds.parse().unwrap())
}

/// A new editor starts shortly before the old one ends. The daemon may stop just then, as its last
/// client leaves.
#[test]
fn an_editor_can_be_replaced_quickly() {
    let sandbox = Sandbox::new();
    let mut editor = sandbox.open_editor();
    editor.wait_for_reply();
    for round in 0..reload_rounds() {
        let gap = Duration::from_millis([0, 1, 2, 4, 8, 15, 30, 50][(round % 8) as usize]);
        let next = sandbox.open_editor();
        thread::sleep(gap);
        drop(editor);
        let reply = next.reply.recv_timeout(WAIT_DURATION_MAX);
        assert!(
            matches!(reply, Ok(Some(_))),
            "round {round}, {gap:?}: {reply:?}"
        );
        // The daemon that answered goes on: it doesn't end with the old editor.
        thread::sleep(Duration::from_millis(20));
        editor = next;
        assert!(
            editor.process.0.try_wait().unwrap().is_none(),
            "round {round}, {gap:?}: the server ended after its answer"
        );
    }
}

/// So that the editor can start the server again.
#[test]
fn an_editor_ends_with_its_daemon() {
    let sandbox = Sandbox::new();
    let mut editor = sandbox.open_editor();
    editor.wait_for_reply();

    assert!(sandbox.run("stop"));

    let start = Instant::now();
    while editor.process.0.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < WAIT_DURATION_MAX, "it still runs");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn stop_ends_the_daemon() {
    let sandbox = Sandbox::new();
    assert!(sandbox.run("start"));
    assert_eq!(sandbox.running_daemons().len(), 1, "{}", sandbox.logs());

    assert!(sandbox.run("stop"));

    sandbox.wait_until_no_daemon_runs();
}

#[test]
fn start_ends_its_output() {
    let sandbox = Sandbox::new();

    let mut start = sandbox.spawn(sandbox.command("start").stdout(Stdio::piped()));
    let mut stdout = start.0.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut output = String::new();
        let _ = stdout.read_to_string(&mut output);
        let _ = sender.send(output);
    });
    // Its output ends when every process that holds it does, the daemon too.
    let output = receiver.recv_timeout(Duration::from_secs(10));
    assert!(start.0.wait().unwrap().success());

    let output = output.expect("the output of `start` didn't end: the daemon holds it");
    assert!(
        output.contains("The server was successfully started"),
        "{output}"
    );
}

/// Runs `start`, whose daemon exits, and asserts that it fails with the exit status, at once.
fn assert_start_fails(sandbox: &Sandbox, command: &mut Command) {
    let start = Instant::now();
    let mut process = sandbox.spawn(command.stderr(Stdio::piped()));
    let mut stderr = String::new();
    let mut output = process.0.stderr.take().unwrap();
    output.read_to_string(&mut stderr).unwrap();
    let status = process.0.wait().unwrap();
    let duration = start.elapsed();

    assert!(!status.success());
    assert!(stderr.contains("the server process exited"), "{stderr}");
    let exit = if cfg!(windows) {
        "exit code: 1"
    } else {
        "exit status: 1"
    };
    assert!(stderr.contains(exit), "{stderr}");
    // Long before the limit of 30 seconds.
    assert!(duration < Duration::from_secs(15), "{duration:?}");
}

#[test]
fn start_fails_when_the_daemon_exits() {
    let sandbox = Sandbox::new();
    // Only the daemon reads the log level.
    let mut start = sandbox.command("start");
    start.env("PGLS_LOG_LEVEL", "not-a-level");

    assert_start_fails(&sandbox, &mut start);
}

#[cfg(unix)]
#[test]
fn start_fails_when_the_daemon_cannot_listen() {
    let sandbox = Sandbox::new();
    // A link into a missing folder: connecting finds no socket, so a daemon is started, which can't
    // create its socket there, and exits. A folder in place of the socket doesn't do on macOS, where
    // connecting to it fails with `ENOTSOCK` before a daemon is started.
    let socket = socket_of_a_killed_daemon(&sandbox);
    fs::remove_file(&socket).unwrap();
    std::os::unix::fs::symlink(sandbox.cache.path().join("missing/socket"), socket).unwrap();

    assert_start_fails(&sandbox, &mut sandbox.command("start"));

    let logs = sandbox.logs();
    assert!(logs.contains("The daemon failed: "), "{logs}");
}

#[cfg(unix)]
#[test]
fn start_replaces_the_socket_of_a_crashed_daemon() {
    let sandbox = Sandbox::new();
    socket_of_a_killed_daemon(&sandbox);

    assert!(sandbox.run("start"));

    let pids = sandbox.running_daemons();
    assert_eq!(pids.len(), 1, "daemons {pids:?}");
}

/// A machine that is short of CPU time. Each retry used to start another daemon.
#[cfg(windows)]
#[test]
fn a_slow_start_waits_for_its_one_daemon() {
    let sandbox = Sandbox::new();
    // A tenth of a percent, 0.8% of a core on a machine with eight.
    sandbox.job.limit_cpu(10);

    let duration = sandbox.open_editor().wait_for_reply();

    let pids = sandbox.daemon_pids();
    println!("a slow start took {duration:?}");
    assert!(duration > Duration::from_millis(500), "{duration:?}");
    assert_eq!(pids.len(), 1, "daemons {pids:?}");
}
