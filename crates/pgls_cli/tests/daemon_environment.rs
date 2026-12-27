//! Editors and commands with different environments, which must not share a daemon: it would use the
//! database of the first one for all of them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::PgPool;

/// How long a test waits for something that takes milliseconds before it fails.
const WAIT_DURATION_MAX: Duration = Duration::from_secs(60);

const CONFIG_FILE_NAME: &str = "postgres-language-server.jsonc";

/// The folders of a test, whose daemons are stopped when it ends.
struct Sandbox {
    folder: tempfile::TempDir,
    /// The base of the cache folder: `XDG_CACHE_HOME` on Linux, `HOME` on macOS. Windows doesn't take
    /// it from the environment.
    cache: PathBuf,
    /// `stop` ends the daemons of every test on Windows, where all pipes are in one place.
    #[cfg(windows)]
    _turn: fs::File,
}

impl Sandbox {
    fn new() -> Self {
        // In the temporary folder of macOS, the path of a socket would be longer than it can be.
        #[cfg(unix)]
        let folder = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let folder = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            fs::create_dir(folder.path().join(name)).unwrap();
        }
        Self {
            cache: folder.path().to_owned(),
            folder,
            #[cfg(windows)]
            _turn: {
                let path = std::env::temp_dir().join("pgls-daemon-tests.lock");
                let file = fs::File::create(path).unwrap();
                file.lock().unwrap();
                file
            },
        }
    }

    /// The folder of the project `name`: `a` or `b`.
    fn project(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// A command in the folder of `project` with only `variables` of those that the server reads.
    fn command(&self, project: &str, args: &[&str], variables: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_postgres-language-server"));
        for (name, _) in std::env::vars_os() {
            let is_read = name.to_str().is_some_and(|name| {
                name == "DATABASE_URL" || name.starts_with("PG") || name == "XDG_CONFIG_HOME"
            });
            if is_read {
                command.env_remove(name);
            }
        }
        for name in ["XDG_CACHE_HOME", "HOME", "USERPROFILE", "APPDATA"] {
            command.env(name, &self.cache);
        }
        command
            .args(args)
            .current_dir(self.project(project))
            .env("PGLS_LOG_PATH", self.folder.path().join("logs"))
            .envs(variables.iter().copied())
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Runs a command to its end.
    fn run(&self, project: &str, args: &[&str], variables: &[(&str, &str)]) -> Output {
        self.command(project, args, variables)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }

    fn start(&self, variables: &[(&str, &str)]) {
        // Not `run`: on Windows, the daemon may inherit the pipe of the output and keep it open.
        let status = self
            .command("a", &["start"], variables)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// An editor with the folder of `project` open.
    fn open_editor(&self, project: &str, args: &[&str], variables: &[(&str, &str)]) -> Editor {
        let uri = uri(&self.project(project));
        let folders = json!([{ "uri": uri, "name": project }]);
        self.open_editor_with(
            project,
            args,
            variables,
            &json!({ "workspaceFolders": folders }),
        )
    }

    fn open_editor_with(
        &self,
        project: &str,
        args: &[&str],
        variables: &[(&str, &str)],
        params: &Value,
    ) -> Editor {
        let args = [&["lsp-proxy"], args].concat();
        let mut process = self
            .command(project, &args, variables)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Some(message) = read_message(&mut stdout) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut editor = Editor {
            stdin: process.stdin.take().unwrap(),
            process,
            messages,
            pid: 0,
        };
        let mut params = params.clone();
        params["capabilities"] = json!({});
        editor.request("initialize", params);
        editor.notify("initialized", json!({}));
        // `Server initialized with PID: 1`, once the configuration is loaded.
        let message = editor.wait_for(|message| {
            let text = message["params"]["message"].as_str()?;
            text.strip_prefix("Server initialized with PID: ")?
                .parse()
                .ok()
        });
        editor.pid = message;
        editor
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self
            .command("a", &["stop"], &[])
            .stdout(Stdio::null())
            .status();
    }
}

fn read_message(output: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if output.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    output.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn uri(path: &Path) -> String {
    url::Url::from_file_path(path).unwrap().to_string()
}

struct Editor {
    process: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    /// The daemon that serves it.
    pid: u32,
}

impl Editor {
    fn send(&mut self, mut message: Value) {
        message["jsonrpc"] = json!("2.0");
        let body = message.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({ "id": 1, "method": method, "params": params }));
        self.wait_for(|message| {
            let is_reply = message["id"] == 1 && message.get("method").is_none();
            is_reply.then(|| message["result"].clone())
        })
    }

    /// Waits for a message that `find` finds something in.
    fn wait_for<T>(&mut self, find: impl Fn(&Value) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            let left = WAIT_DURATION_MAX.saturating_sub(start.elapsed());
            let message = self.messages.recv_timeout(left).expect("no such message");
            if let Some(found) = find(&message) {
                return found;
            }
            if message.get("method").is_some() && message.get("id").is_some() {
                self.send(json!({ "id": message["id"], "result": null }));
            }
        }
    }

    /// Opens a file, which makes the server connect to the database.
    fn open_file(&mut self, path: &Path, text: &str) -> String {
        let uri = uri(path);
        let document = json!({ "uri": uri, "languageId": "sql", "version": 1, "text": text });
        self.notify("textDocument/didOpen", json!({ "textDocument": document }));
        uri
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// In place of a database: shows who connects.
struct Database(TcpListener);

impl Database {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }

    fn port(&self) -> u16 {
        self.0.local_addr().unwrap().port()
    }

    fn url(&self) -> String {
        format!("postgres://user:hunter2@127.0.0.1:{}/db", self.port())
    }

    fn has_connection(&self) -> bool {
        match self.0.accept() {
            Ok(_) => true,
            Err(error) if error.kind() == ErrorKind::WouldBlock => false,
            Err(error) => panic!("{error}"),
        }
    }

    fn wait_for_connection(&self) {
        let start = Instant::now();
        while !self.has_connection() {
            assert!(start.elapsed() < WAIT_DURATION_MAX, "no connection");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn each_editor_uses_the_database_of_its_environment() {
    let sandbox = Sandbox::new();
    let databases = [Database::new(), Database::new()];
    let [url_a, url_b] = [databases[0].url(), databases[1].url()];

    let mut a = sandbox.open_editor("a", &[], &[("DATABASE_URL", &url_a)]);
    let mut b = sandbox.open_editor("b", &[], &[("DATABASE_URL", &url_b)]);
    let without = sandbox.open_editor("b", &[], &[]);

    a.open_file(&sandbox.project("a").join("a.sql"), "select 1;");
    databases[0].wait_for_connection();
    assert!(!databases[1].has_connection());
    b.open_file(&sandbox.project("b").join("b.sql"), "select 1;");
    databases[1].wait_for_connection();
    assert_eq!(BTreeSet::from([a.pid, b.pid, without.pid]).len(), 3);
}

/// The other order: the daemon of an editor without a database has none for the next one.
#[test]
fn an_editor_without_a_database_leaves_the_next_one_its_own() {
    let sandbox = Sandbox::new();
    let database = Database::new();

    let _without = sandbox.open_editor("a", &[], &[]);
    let mut with = sandbox.open_editor("b", &[], &[("DATABASE_URL", &database.url())]);

    with.open_file(&sandbox.project("b").join("b.sql"), "select 1;");
    database.wait_for_connection();
}

#[test]
fn each_editor_uses_its_configuration_path() {
    let sandbox = Sandbox::new();
    let databases = [Database::new(), Database::new()];
    for (name, database) in ["a", "b"].iter().zip(&databases) {
        let configuration = json!({ "db": { "connectionString": database.url() } });
        let path = sandbox.project(name).join("custom.jsonc");
        fs::write(path, configuration.to_string()).unwrap();
    }

    // The same argument, relative to different folders, and once as a variable.
    let mut a = sandbox.open_editor("a", &["--config-path=custom.jsonc"], &[]);
    let mut b = sandbox.open_editor("b", &[], &[("PGLS_CONFIG_PATH", "custom.jsonc")]);

    a.open_file(&sandbox.project("a").join("a.sql"), "select 1;");
    databases[0].wait_for_connection();
    assert!(!databases[1].has_connection());
    b.open_file(&sandbox.project("b").join("b.sql"), "select 1;");
    databases[1].wait_for_connection();
}

#[test]
fn editors_with_the_same_environment_share_a_daemon() {
    let sandbox = Sandbox::new();
    let url = Database::new().url();
    let variables = [("DATABASE_URL", url.as_str())];

    let editors = [("a", "1"), ("b", "2"), ("a", "3")].map(|(project, unrelated)| {
        let variables = [variables[0], ("SOME_OTHER_VARIABLE", unrelated)];
        sandbox.open_editor(project, &[], &variables)
    });

    let pids = BTreeSet::from(editors.each_ref().map(|editor| editor.pid));
    assert_eq!(pids.len(), 1, "{pids:?}");
}

#[test]
fn editors_that_open_at_once_start_a_daemon_per_environment() {
    let sandbox = Sandbox::new();
    let urls = [Database::new().url(), Database::new().url()];

    let pids: Vec<BTreeSet<u32>> = thread::scope(|scope| {
        let editors = urls.each_ref().map(|url| {
            [(); 3]
                .map(|()| scope.spawn(|| sandbox.open_editor("a", &[], &[("DATABASE_URL", url)])))
        });
        // All editors stay open until the last one has its daemon.
        let editors = editors.map(|editors| editors.map(|editor| editor.join().unwrap()));
        editors
            .iter()
            .map(|editors| editors.iter().map(|editor| editor.pid).collect())
            .collect()
    });

    assert!(pids.iter().all(|pids| pids.len() == 1), "{pids:?}");
    assert_ne!(pids[0], pids[1]);
}

/// The server looks for the configuration of such an editor in its working directory.
#[test]
fn editors_without_a_folder_use_the_configuration_of_their_working_directory() {
    let sandbox = Sandbox::new();
    let databases = [Database::new(), Database::new()];
    for (name, database) in ["a", "b"].iter().zip(&databases) {
        let configuration = json!({ "db": { "connectionString": database.url() } });
        let path = sandbox.project(name).join(CONFIG_FILE_NAME);
        fs::write(path, configuration.to_string()).unwrap();
    }

    let mut a = sandbox.open_editor_with("a", &[], &[], &json!({}));
    let mut b = sandbox.open_editor_with("b", &[], &[], &json!({}));
    let same = sandbox.open_editor_with("a", &[], &[], &json!({}));

    assert_eq!(a.pid, same.pid);
    a.open_file(&sandbox.project("a").join("a.sql"), "select 1;");
    databases[0].wait_for_connection();
    assert!(!databases[1].has_connection());
    b.open_file(&sandbox.project("b").join("b.sql"), "select 1;");
    databases[1].wait_for_connection();
}

#[test]
fn commands_only_use_the_server_of_their_environment() {
    let sandbox = Sandbox::new();
    let variables = [("PGOPTIONS", "-c search_path=a")];
    fs::write(sandbox.project("b").join("b.sql"), "select 1;").unwrap();
    let args = ["check", "--use-server", "--disable-db", "b.sql"];
    let stderr = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();

    let output = sandbox.run("b", &args, &variables);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("No running instance"), "{error}");
    assert!(!error.contains("One is running"), "{error}");

    sandbox.start(&variables);

    // From another folder, and with a configuration path, which the command reads itself.
    let output = sandbox.run("b", &args, &variables);
    assert!(output.status.success(), "{}", stderr(&output));
    fs::write(sandbox.project("b").join("custom.jsonc"), "{}").unwrap();
    let with_path = [&args[..], &["--config-path=custom.jsonc"]].concat();
    let output = sandbox.run("b", &with_path, &variables);
    assert!(output.status.success(), "{}", stderr(&output));

    let output = sandbox.run("b", &args, &[]);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("One is running"), "{error}");
}

#[test]
fn an_editor_uses_the_daemon_that_was_started_for_its_environment() {
    let sandbox = Sandbox::new();
    let url = Database::new().url();
    let variables = [("DATABASE_URL", url.as_str())];
    sandbox.start(&variables);

    let first = sandbox.open_editor("a", &[], &variables);
    let pid = first.pid;
    drop(first);

    // Unlike the daemon of an editor, it doesn't end with its last client.
    thread::sleep(Duration::from_millis(500));
    assert_eq!(sandbox.open_editor("b", &[], &variables).pid, pid);
}

#[test]
fn stop_ends_the_daemons_of_every_environment() {
    let sandbox = Sandbox::new();
    let stop = || {
        let output = sandbox.run("b", &["stop"], &[]);
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    sandbox.start(&[]);
    sandbox.start(&[("PGHOST", "a")]);
    sandbox.start(&[("PGHOST", "b")]);

    let output = stop();
    assert!(output.contains("3 servers were"), "{output}");

    // They end shortly after they answered.
    let start = Instant::now();
    while !stop().contains("The server was not running") {
        assert!(start.elapsed() < WAIT_DURATION_MAX, "a daemon still runs");
        thread::sleep(Duration::from_millis(50));
    }
}

/// The CLI sends the server its configuration, so only the environment has to match.
#[test]
fn commands_use_a_server_with_any_configuration_path() {
    let sandbox = Sandbox::new();
    let path = sandbox.project("a").join("custom.jsonc");
    fs::write(&path, "{}").unwrap();
    let variables = [("PGLS_CONFIG_PATH", path.to_str().unwrap())];
    fs::write(sandbox.project("b").join("b.sql"), "select 1;").unwrap();
    sandbox.start(&variables);

    for variables in [&variables[..], &[]] {
        let args = ["check", "--use-server", "--disable-db", "b.sql"];
        let output = sandbox.run("b", &args, variables);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{error}");
    }
}

/// Why the working directory is part of the key with a configuration path: the packages that the
/// file extends are those of the project.
#[test]
fn a_shared_configuration_file_extends_the_package_of_each_project() {
    let sandbox = Sandbox::new();
    let databases = [Database::new(), Database::new()];
    let shared = sandbox.folder.path().join("shared.jsonc");
    fs::write(&shared, r#"{ "extends": ["database/config"] }"#).unwrap();
    for (name, database) in ["a", "b"].iter().zip(&databases) {
        let package = sandbox.project(name).join("node_modules").join("database");
        fs::create_dir_all(&package).unwrap();
        let configuration = json!({ "db": { "connectionString": database.url() } });
        fs::write(package.join("config.jsonc"), configuration.to_string()).unwrap();
        fs::write(
            package.join("package.json"),
            r#"{ "name": "database", "exports": { "./config": "./config.jsonc" } }"#,
        )
        .unwrap();
    }

    let argument = format!("--config-path={}", shared.display());
    let mut a = sandbox.open_editor("a", &[&argument], &[]);
    let mut b = sandbox.open_editor("b", &[&argument], &[]);

    a.open_file(&sandbox.project("a").join("a.sql"), "select 1;");
    databases[0].wait_for_connection();
    b.open_file(&sandbox.project("b").join("b.sql"), "select 1;");
    databases[1].wait_for_connection();
}

/// How many times the reload tests replace the editor. More with `PGLS_RELOAD_ROUNDS`.
fn reload_rounds() -> u64 {
    std::env::var("PGLS_RELOAD_ROUNDS").map_or(20, |rounds| rounds.parse().unwrap())
}

/// Replaces an editor by a new one that starts shortly before the old one ends. The daemon may stop
/// just then, as its last client leaves.
fn reload_editor(sandbox: &Sandbox) {
    let mut editor = sandbox.open_editor("a", &[], &[]);
    for round in 0..reload_rounds() {
        let gap = Duration::from_millis([0, 1, 2, 4, 8, 15, 30, 50][(round % 8) as usize]);
        editor = thread::scope(|scope| {
            // Fails if the server doesn't answer, or closes before the session is initialized.
            let next = scope.spawn(|| sandbox.open_editor("a", &[], &[]));
            thread::sleep(gap);
            drop(editor);
            next.join()
                .unwrap_or_else(|_| panic!("round {round}, {gap:?}"))
        });
    }
}

#[test]
fn an_editor_can_be_replaced_quickly() {
    reload_editor(&Sandbox::new());
}

#[test]
fn an_editor_can_be_replaced_quickly_next_to_another_project() {
    let sandbox = Sandbox::new();
    let mut other = sandbox.open_editor("b", &[], &[("PGHOST", "other")]);
    reload_editor(&sandbox);
    // It still has its server.
    other.request("shutdown", json!(null));
}

/// So that the editor can start the server again.
#[test]
fn an_editor_ends_with_its_daemon() {
    let sandbox = Sandbox::new();
    let mut editor = sandbox.open_editor("a", &[], &[]);

    assert!(sandbox.run("a", &["stop"], &[]).status.success());

    let start = Instant::now();
    while editor.process.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < WAIT_DURATION_MAX, "it still runs");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Such a daemon would never get a session, and so never stop.
#[test]
fn a_client_that_sends_nothing_starts_no_daemon() {
    let sandbox = Sandbox::new();
    for input in ["", "Content-Length: 100\r\n\r\n{"] {
        let mut process = sandbox
            .command("a", &["lsp-proxy"], &[])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = process.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        assert!(process.wait().unwrap().success());
    }

    let output = sandbox.run("a", &["stop"], &[]);
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("The server was not running"), "{output}");
}

/// The file with the secret of the user. The folder it is in exists.
#[cfg(unix)]
fn secret_path(sandbox: &Sandbox) -> PathBuf {
    let folder = sandbox.cache.join(if cfg!(target_os = "macos") {
        "Library/Caches/dev.supabase-community.pgls"
    } else {
        "pgls"
    });
    fs::create_dir_all(&folder).unwrap();
    folder.join("pgls-daemon-secret")
}

/// Editors still work, but share no daemon: they can't tell whether their environments are equal.
#[cfg(unix)]
#[test]
fn an_editor_without_a_usable_secret_has_its_own_daemon() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let with_mode = |path: &Path, mode| {
        fs::write(path, [1; 32]).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    type Prepare<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Prepare); 4] = [
        ("a directory", &|path| fs::create_dir(path).unwrap()),
        ("a dangling link", &|path| {
            symlink("/missing/secret", path).unwrap()
        }),
        ("mode 000", &|path| with_mode(path, 0o000)),
        ("mode 444", &|path| with_mode(path, 0o444)),
    ];
    // SAFETY: takes no arguments and can't fail.
    let is_root = unsafe { libc::geteuid() } == 0;
    for (name, prepare) in cases {
        // Root can use such files.
        if is_root && name.starts_with("mode") {
            continue;
        }
        let sandbox = Sandbox::new();
        prepare(&secret_path(&sandbox));

        let editors = [("a", "x"), ("a", "x"), ("b", "y")]
            .map(|(project, host)| sandbox.open_editor(project, &[], &[("PGHOST", host)]));

        let pids = BTreeSet::from(editors.each_ref().map(|editor| editor.pid));
        assert_eq!(pids.len(), 3, "{name}");
    }
}

/// The path of a socket has a limited length.
#[cfg(unix)]
#[test]
fn a_long_cache_folder_works() {
    let mut sandbox = Sandbox::new();
    sandbox.cache = sandbox.folder.path().join("long".repeat(30));
    fs::create_dir(&sandbox.cache).unwrap();
    let variables = [("PGHOST", "a")];
    fs::write(sandbox.project("a").join("a.sql"), "select 1;").unwrap();

    let editors = [(); 2].map(|()| sandbox.open_editor("a", &[], &variables));
    assert_eq!(editors[0].pid, editors[1].pid);
    let args = ["check", "--use-server", "--disable-db", "a.sql"];
    assert!(sandbox.run("a", &args, &variables).status.success());

    let output = sandbox.run("a", &["stop"], &[]);
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("successfully stopped"), "{output}");
}

/// Everybody can list the sockets in a shared folder, or the pipes.
#[test]
fn the_name_of_the_socket_shows_no_variable() {
    let sandbox = Sandbox::new();
    let url = Database::new().url();
    let output_path = sandbox.folder.path().join("output");

    let status = sandbox
        .command("a", &["__print_socket"], &[("DATABASE_URL", &url)])
        .stdout(fs::File::create(&output_path).unwrap())
        .status()
        .unwrap();

    assert!(status.success());
    let socket = fs::read_to_string(output_path).unwrap();
    assert!(socket.contains(pgls_env::VERSION), "{socket}");
    assert!(!socket.contains("hunter2"), "{socket}");
}

/// Each environment has its own socket, so those of daemons that ended would add up.
#[cfg(unix)]
#[test]
fn a_new_daemon_removes_the_sockets_of_ended_ones() {
    let sandbox = Sandbox::new();
    let cache = sandbox.folder.path().join(if cfg!(target_os = "macos") {
        "Library/Caches/dev.supabase-community.pgls"
    } else {
        "pgls"
    });
    let prefix = format!("pgls-{}-", pgls_env::VERSION);
    let files = || -> BTreeSet<_> {
        fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(&prefix))
            .collect()
    };
    sandbox.start(&[("PGHOST", "ended")]);
    let ended = files();
    assert_eq!(ended.len(), 2, "{ended:?}");
    assert!(sandbox.run("a", &["stop"], &[]).status.success());
    thread::sleep(Duration::from_millis(500));

    sandbox.start(&[("PGHOST", "a")]);
    sandbox.start(&[("PGHOST", "b")]);

    let start = Instant::now();
    while !files().is_disjoint(&ended) {
        assert!(start.elapsed() < WAIT_DURATION_MAX, "{:?}", files());
        thread::sleep(Duration::from_millis(10));
    }
    // Those that run keep theirs.
    assert_eq!(files().len(), 4, "{:?}", files());
}

/// Two connections to one database that differ in the schema that new tables are created in.
#[pgls_test_utils::db_test]
async fn an_executed_statement_runs_with_the_database_of_the_editor(test_db: PgPool) {
    for schema in ["a", "b"] {
        let statement = format!("create schema {schema}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
            .execute(&test_db)
            .await
            .unwrap();
    }
    let mut url = url::Url::parse(&pgls_test_utils::db::database_url().unwrap()).unwrap();
    url.set_path(test_db.connect_options().get_database().unwrap());

    tokio::task::spawn_blocking(move || {
        let sandbox = Sandbox::new();
        let mut editors = ["a", "b"].map(|name| {
            let configuration = json!({ "db": { "allowStatementExecutionsAgainst": ["*"] } });
            let path = sandbox.project(name).join(CONFIG_FILE_NAME);
            fs::write(path, configuration.to_string()).unwrap();
            let options = format!("-c search_path={name}");
            let variables = [("DATABASE_URL", url.as_str()), ("PGOPTIONS", &options)];
            sandbox.open_editor(name, &[], &variables)
        });

        let path = sandbox.project("b").join("b.sql");
        let uri = editors[1].open_file(&path, "create table made_by_b();");
        let position = json!({ "line": 0, "character": 3 });
        let actions = editors[1].request(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": uri },
                "range": { "start": position, "end": position },
                "context": { "diagnostics": [] },
            }),
        );
        let command = (actions.as_array().unwrap().iter())
            .map(|action| action["command"].clone())
            .find(|command| command["command"] == "pgls.executeStatement")
            .unwrap_or_else(|| panic!("{actions}"));
        editors[1].request("workspace/executeCommand", command);
    })
    .await
    .unwrap();

    let schemas: Vec<String> =
        sqlx::query_scalar("select schemaname::text from pg_tables where tablename = 'made_by_b'")
            .fetch_all(&test_db)
            .await
            .unwrap();
    assert_eq!(schemas, ["b"]);
}
