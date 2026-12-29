#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use assert_cmd::cargo_bin_cmd;
use insta::assert_snapshot;
#[cfg(target_os = "linux")]
use sqlx::PgPool;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::ExitStatus;
const CONFIG_PATH: &str = "tests/fixtures/postgres-language-server.jsonc";

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_default_reporter_snapshot() {
    assert_snapshot!(run_check(&["tests/fixtures/test.sql"]));
}

/// `check . | head` closes stdout before the CLI is done printing. The CLI drops the rest of the
/// output instead of panicking, and exits as it would have otherwise.
#[cfg(unix)]
#[test]
fn check_into_a_closed_pipe_does_not_panic() {
    let args = [
        "check",
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
        "--disable-db",
        "tests/fixtures/test.sql",
    ];
    let expected = cargo_bin_cmd!("postgres-language-server")
        .args(args)
        .output()
        .expect("failed to run CLI");

    let mut child =
        std::process::Command::new(assert_cmd::cargo::cargo_bin!("postgres-language-server"))
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("failed to run CLI");
    // Close the read end before the CLI writes anything, like `head` after its last line.
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("failed to run CLI");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(!stderr.contains("unexpected error"), "{stderr}");
    assert_eq!(output.status.code(), expected.status.code(), "{stderr}");
}

/// Diagnostics go to stderr and the summary to stdout. The console flushes every message as it
/// prints it, so on one terminal they come out in the order they were printed.
#[cfg(unix)]
#[test]
fn check_prints_to_stdout_and_stderr_in_order() {
    use std::io::{Read, Seek};

    let mut output = tempfile::tempfile().expect("failed to create the output file");
    let status =
        std::process::Command::new(assert_cmd::cargo::cargo_bin!("postgres-language-server"))
            .args([
                "check",
                "--config-path",
                CONFIG_PATH,
                "--log-level",
                "none",
                "--disable-db",
                "tests/fixtures/test.sql",
            ])
            .stdout(output.try_clone().expect("failed to share the output file"))
            .stderr(output.try_clone().expect("failed to share the output file"))
            .status()
            .expect("failed to run CLI");
    let mut printed = String::new();
    output.rewind().expect("failed to rewind the output file");
    output
        .read_to_string(&mut printed)
        .expect("failed to read the output file");

    let positions = [
        "Invalid statement",
        "Checked 1 file",
        "Some errors were emitted",
    ]
    .map(|text| {
        printed
            .find(text)
            .unwrap_or_else(|| panic!("{text}: {printed}"))
    });
    assert!(!status.success(), "{printed}");
    assert!(positions.is_sorted(), "{printed}");
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_github_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "github",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_gitlab_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "gitlab",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_github_reporter_verbose_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "github",
        "--verbose",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_gitlab_reporter_verbose_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "gitlab",
        "--verbose",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_junit_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "junit",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_json_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "json",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_json_pretty_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "json-pretty",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_summary_reporter_snapshot() {
    assert_snapshot!(run_check(&[
        "--reporter",
        "summary",
        "tests/fixtures/test.sql"
    ]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_stdin_snapshot() {
    assert_snapshot!(run_check_with(
        &[
            "--config-path",
            CONFIG_PATH,
            "--stdin-file-path",
            "virtual.sql",
            "--log-level",
            "none"
        ],
        Some("alter tqjable stdin drop column id;\n"),
        None
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_stdin_rejects_paths_snapshot() {
    assert_snapshot!(run_check_with(
        &[
            "--config-path",
            CONFIG_PATH,
            "--stdin-file-path",
            "virtual.sql",
            "--log-level",
            "none",
            "tests/fixtures/test.sql"
        ],
        Some("select 1;\n"),
        None
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_indented_cte_after_blank_line_does_not_panic() {
    let output = run_check_with(
        &[
            "--config-path",
            CONFIG_PATH,
            "--stdin-file-path",
            "repro.sql",
            "--log-level",
            "none",
        ],
        Some("WITH\n\n x AS (SELECT 1 AS a)\nSELECT x.a FROM x;\n"),
        None,
    );

    assert!(!output.contains("Encountered an unexpected error"));
    assert!(!output.contains("assertion failed"));
    assert_snapshot!(output);
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_directory_traversal_snapshot() {
    let project_dir = Path::new("tests/fixtures/traversal");
    assert_snapshot!(run_check_with(
        &["--diagnostic-level", "info", "."],
        None,
        Some(project_dir)
    ));
}

#[cfg(target_os = "linux")]
fn get_database_url(pool: &PgPool) -> String {
    let opts = pool.connect_options();
    format!(
        "postgres://postgres:postgres@{}:{}/{}",
        opts.get_host(),
        opts.get_port(),
        opts.get_database().unwrap_or("postgres")
    )
}

#[cfg(target_os = "linux")]
fn create_temp_sql_file(contents: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pgls-tls-{}-{}.sql",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos()
    ));

    std::fs::write(&path, contents).expect("failed to write temporary SQL file");
    path
}

#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn check_accepts_tls_connection_strings(test_db: PgPool) {
    let sql_file = create_temp_sql_file("select 1;\n");
    let connection_string = format!(
        "{}?sslmode=require&channel_binding=require",
        get_database_url(&test_db)
    );

    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let output = cmd
        .args([
            "check",
            sql_file
                .to_str()
                .expect("temporary SQL file path should be valid UTF-8"),
            "--connection-string",
            &connection_string,
            "--log-level",
            "none",
        ])
        .output()
        .expect("failed to run CLI");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "expected TLS-backed check to succeed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("TLS upgrade required") && !stderr.contains("TLS upgrade required"),
        "TLS support error should not appear\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Checked 1 file"),
        "expected successful CLI output\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    std::fs::remove_file(sql_file).expect("failed to remove temporary SQL file");
}

#[cfg(target_os = "linux")]
const UNKNOWN_COLUMN_PATH: &str = "tests/fixtures/unknown_column.sql";

#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn check_fails_when_database_login_fails(test_db: PgPool) {
    let opts = test_db.connect_options();
    let port = opts.get_port().to_string();

    assert_snapshot!(run_check_without_db_env(
        &[
            "--host",
            opts.get_host(),
            "--port",
            &port,
            "--username",
            "postgres",
            "--password",
            "wrong-password",
            "--database",
            opts.get_database().unwrap_or("postgres"),
            UNKNOWN_COLUMN_PATH,
        ],
        &[],
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn check_fails_when_database_is_unreachable() {
    // Nothing listens on port 1.
    let output = run_check_without_db_env(
        &[
            "--host",
            "127.0.0.1",
            "--port",
            "1",
            "--conn-timeout-secs",
            "1",
            UNKNOWN_COLUMN_PATH,
        ],
        &[],
    );

    assert!(output.starts_with("status: failure"), "{output}");
    assert!(output.contains("database/connection"), "{output}");
}

#[cfg(target_os = "linux")]
#[test]
fn check_stdin_fails_when_database_is_unreachable() {
    // Nothing listens on port 1.
    let output = run_check_without_db_env_with(
        &[
            "--host",
            "127.0.0.1",
            "--port",
            "1",
            "--conn-timeout-secs",
            "1",
            "--stdin-file-path",
            "virtual.sql",
        ],
        &[],
        Some("SELECT nonexistent_column FROM users;\n"),
    );

    assert!(output.starts_with("status: failure"), "{output}");
    assert!(output.contains("database/connection"), "{output}");
}

#[test]
fn check_stdin_fails_on_warnings_with_error_on_warnings() {
    let args = [
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
        "--disable-db",
        "--only=preferJsonb",
        "--stdin-file-path",
        "virtual.sql",
    ];
    let stdin = Some("CREATE TABLE t (data json);\n");

    let output = run_check_with(&args, stdin, None);
    assert!(output.starts_with("status: success"), "{output}");
    assert!(output.contains("preferJsonb"), "{output}");

    let output = run_check_with(&[&args[..], &["--error-on-warnings"]].concat(), stdin, None);
    assert!(output.starts_with("status: failure"), "{output}");
    assert!(output.contains("preferJsonb"), "{output}");
}

/// The server and the CLI read `PGLS_LOG_LEVEL`, and both take every level the server documents.
#[test]
fn check_accepts_every_log_level_of_the_environment() {
    for level in ["none", "off", "trace", "debug", "info", "warn", "error"] {
        let output = cargo_bin_cmd!("postgres-language-server")
            .env("PGLS_LOG_LEVEL", level)
            .args([
                "check",
                "--config-path",
                CONFIG_PATH,
                "--disable-db",
                "--stdin-file-path",
                "virtual.sql",
            ])
            .write_stdin("select 1;\n")
            .output()
            .expect("failed to run CLI");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{level}: {stderr}");
    }

    let output = cargo_bin_cmd!("postgres-language-server")
        .env("PGLS_LOG_LEVEL", "verbose")
        .args(["check", "--disable-db", "--stdin-file-path", "virtual.sql"])
        .write_stdin("select 1;\n")
        .output()
        .expect("failed to run CLI");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("use none, trace, debug, info, warn or error"),
        "{stderr}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn check_fails_on_invalid_connection_string() {
    let output = run_check_without_db_env(
        &[
            "--connection-string",
            "postgres://postgres:hunter2@localhost:not-a-port/postgres",
            UNKNOWN_COLUMN_PATH,
        ],
        &[],
    );

    assert!(!output.contains("hunter2"), "{output}");
    assert_snapshot!(output);
}

#[cfg(target_os = "linux")]
#[test]
fn check_fails_on_invalid_database_url() {
    let output = run_check_without_db_env(
        &[UNKNOWN_COLUMN_PATH],
        &[("DATABASE_URL", "host=localhost password=hunter2")],
    );

    assert!(output.starts_with("status: failure"), "{output}");
    assert!(output.contains("database/connection"), "{output}");
    assert!(output.contains("Invalid `db.connectionString`"), "{output}");
    assert!(!output.contains("hunter2"), "{output}");
}

#[cfg(target_os = "linux")]
#[test]
fn check_without_database_succeeds_with_disable_db() {
    let output = run_check_without_db_env(
        &[
            "--host",
            "127.0.0.1",
            "--port",
            "1",
            "--conn-timeout-secs",
            "1",
            "--disable-db",
            UNKNOWN_COLUMN_PATH,
        ],
        &[],
    );

    assert!(output.starts_with("status: success"), "{output}");
    assert!(!output.contains("database/connection"), "{output}");
}

#[cfg(target_os = "linux")]
#[test]
fn check_without_database_succeeds_with_disable_connection_in_config() {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let output = cmd
        .env_remove("DATABASE_URL")
        .env_remove("PGHOST")
        .args([
            "check",
            "--config-path",
            "tests/fixtures/disable_connection/postgres-language-server.jsonc",
            "--log-level",
            "none",
            UNKNOWN_COLUMN_PATH,
        ])
        .output()
        .expect("failed to run CLI");
    let output = normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    );

    assert!(output.starts_with("status: success"), "{output}");
    assert!(!output.contains("database/connection"), "{output}");
}

#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn check_reads_the_password_from_pgpassfile(test_db: PgPool) {
    use std::os::unix::fs::PermissionsExt;

    let opts = test_db.connect_options();
    let host = opts.get_host().to_string();
    let port = opts.get_port().to_string();
    let database = opts.get_database().unwrap_or("postgres").to_string();
    let role = format!("pgls_pgpass_{}", std::process::id());
    sqlx::query(sqlx::AssertSqlSafe(format!("drop role if exists {role}")))
        .execute(&test_db)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "create role {role} login password 'pgpass:secret'"
    )))
    .execute(&test_db)
    .await
    .unwrap();

    let passfile = std::env::temp_dir().join(format!("{role}.pgpass"));
    std::fs::write(
        &passfile,
        format!("# comment\n{host}:{port}:{database}:{role}:pgpass\\:secret\n"),
    )
    .unwrap();
    std::fs::set_permissions(&passfile, std::fs::Permissions::from_mode(0o600)).unwrap();

    let output = run_check_without_db_env(
        &[
            "--host",
            &host,
            "--port",
            &port,
            "--username",
            &role,
            "--database",
            &database,
            UNKNOWN_COLUMN_PATH,
        ],
        &[("PGPASSFILE", passfile.to_str().unwrap())],
    );

    std::fs::remove_file(&passfile).unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("drop role {role}")))
        .execute(&test_db)
        .await
        .unwrap();

    // The column check needs the database schema, so it only runs after a successful login.
    assert!(!output.contains("database/connection"), "{output}");
    assert!(output.contains("lint/unknownColumn"), "{output}");
}

/// Each file uses the nearest configuration file at or above it, below the working directory.
#[cfg(target_os = "linux")]
#[test]
fn check_uses_the_nearest_configuration_file() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, content: &str| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "postgres-language-server.jsonc",
        r#"{ "db": { "disableConnection": true } }"#,
    );
    write(
        "db1/postgres-language-server.jsonc",
        r#"{ "db": { "disableConnection": true }, "linter": { "enabled": false } }"#,
    );
    write(
        "db2/postgres-language-server.jsonc",
        r#"{
            "extends": ["../postgres-language-server.jsonc"],
            "linter": { "rules": { "banDropColumn": "error" } }
        }"#,
    );
    for file in ["a.sql", "db1/a.sql", "db2/schema/a.sql"] {
        write(file, "alter table users drop column name;\n");
    }

    let check = |paths: &[&str]| {
        let mut cmd = cargo_bin_cmd!("postgres-language-server");
        for var in ["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGDATABASE"] {
            cmd.env_remove(var);
        }
        let output = cmd
            .current_dir(root.path())
            .args(["check", "--reporter", "github", "--log-level", "none"])
            .args(paths)
            .output()
            .expect("failed to run CLI");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let annotation =
        |level: &str, file: &str| format!("::{level} title=lint/banDropColumn,file={file},");

    // The traversal of the working directory passes absolute paths.
    let stdout = check(&[]);
    let absolute = |file: &str| root.path().join(file).display().to_string();
    assert!(
        stdout.contains(&annotation("warning", &absolute("a.sql"))),
        "{stdout}"
    );
    assert!(!stdout.contains("db1/a.sql"), "{stdout}");
    assert!(
        stdout.contains(&annotation("error", &absolute("db2/schema/a.sql"))),
        "{stdout}"
    );

    // Paths given as arguments are relative to the working directory.
    let stdout = check(&["a.sql", "db1/a.sql", "db2/schema/a.sql"]);
    assert!(stdout.contains(&annotation("warning", "a.sql")), "{stdout}");
    assert!(!stdout.contains("db1/a.sql"), "{stdout}");
    assert!(
        stdout.contains(&annotation("error", "db2/schema/a.sql")),
        "{stdout}"
    );
}

/// Lines end at `\n`, `\r\n` and a lone `\r`, like in the LSP: the statement after a lone `\r`
/// is on the next line, in the header, the code frame and every reporter.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_lone_carriage_return_ends_a_line_snapshot() {
    let root = write_tree(&[(
        "migration.sql",
        "select 1;\ralter tqjable t drop column id;\n",
    )]);
    let output = [
        None,
        Some("json"),
        Some("gitlab"),
        Some("junit"),
        Some("github"),
    ]
    .map(|reporter| {
        let mut args = vec!["--disable-db", "migration.sql"];
        args.extend(
            reporter
                .iter()
                .flat_map(|reporter| ["--reporter", reporter]),
        );
        let (_, output) = check_in(root.path(), &args, &[]);
        let reporter = reporter.unwrap_or("default");
        format!("{reporter}:\n{}", normalize_durations(&output))
    })
    .join("\n");
    assert_snapshot!(output.replace('\r', "\\r"));
}

/// `--skip-errors` skips the files with syntax errors: it reports that it skipped them instead of
/// their diagnostics, and doesn't fail because of them. The other files are checked as usual.
#[test]
fn check_skip_errors_skips_files_with_syntax_errors() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        (
            "broken.sql",
            "alter table users drop column name;\nselect from where;\n",
        ),
        ("valid.sql", "alter table users drop column name;\n"),
    ]);

    let (success, output) = check_in(root.path(), &["--skip-errors", "--fix", "."], &[]);
    assert!(success, "{output}");
    assert!(
        output.contains("Skipped file with syntax errors"),
        "{output}"
    );
    assert!(!output.contains("Invalid statement"), "{output}");
    // The file it skips isn't fixed either.
    assert_eq!(
        std::fs::read_to_string(root.path().join("broken.sql")).unwrap(),
        "alter table users drop column name;\nselect from where;\n"
    );
    assert!(output.contains("valid.sql"), "{output}");
    assert!(output.contains("lint/banDropColumn"), "{output}");

    // Only a file with syntax errors: nothing fails.
    let (success, output) = check_in(root.path(), &["--skip-errors", "broken.sql"], &[]);
    assert!(success, "{output}");

    // The code from stdin is printed as it is.
    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(root.path())
        .args([
            "check",
            "--log-level",
            "none",
            "--skip-errors",
            "--fix",
            "--stdin-file-path",
            "virtual.sql",
        ])
        .write_stdin("select from where;\n")
        .output()
        .expect("failed to run CLI");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "select from where;\n"
    );
    assert!(
        stderr.contains("Skipped file with syntax errors"),
        "{stderr}"
    );

    // Without `--skip-errors`, the syntax error fails the run.
    let (success, output) = check_in(root.path(), &["broken.sql"], &[]);
    assert!(!success, "{output}");
    assert!(output.contains("Invalid statement"), "{output}");
}

/// A statement that is nested too deeply to be read is reported as not checked, which neither
/// fails the run nor makes `--skip-errors` skip the file.
#[test]
fn check_succeeds_on_deeply_nested_statements() {
    let content = format!(
        "select a{} from t;\nalter table users drop column name;\n",
        " || a".repeat(60)
    );
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("deep.sql", content.as_str()),
    ]);
    for args in [
        &["deep.sql"][..],
        &["--error-on-warnings", "--skip=lint", "deep.sql"],
        &["--skip-errors", "deep.sql"],
    ] {
        let (success, output) = check_in(root.path(), args, &[]);
        assert!(success, "{args:?}: {output}");
        assert!(output.contains("nested too deeply"), "{args:?}: {output}");
        assert!(!output.contains("Skipped file"), "{args:?}: {output}");
        assert_eq!(
            output.contains("lint/banDropColumn"),
            !args.contains(&"--skip=lint"),
            "{args:?}: {output}"
        );
    }
}

#[test]
fn check_reads_the_sql_around_template_directives() {
    let query = "alter table users drop column name;\nselect * from %s.users where id = %d and name like '%%a';\n";
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{
                "db": { "disableConnection": true },
                "templating": { "syntax": "go-printf", "include": ["queries/**"] }
            }"#,
        ),
        ("queries/users.sql", query),
        ("other/users.sql", query),
    ]);

    let (success, output) = check_in(root.path(), &["queries/users.sql"], &[]);
    assert!(success, "{output}");
    assert!(output.contains("lint/banDropColumn"), "{output}");
    assert!(!output.contains("syntax"), "{output}");

    // The file that isn't a template has syntax errors.
    let (success, output) = check_in(root.path(), &["other/users.sql"], &[]);
    assert!(!success, "{output}");
    assert!(output.contains("syntax"), "{output}");
}

#[test]
fn template_syntax_argument_replaces_the_configured_syntax() {
    let query = "select * from %s.users where id = %d;\n";
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "templating": { "syntax": "go-printf" } }"#,
        ),
        ("users.sql", query),
        (
            "plain/postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("plain/users.sql", query),
    ]);

    let (success, output) = check_in(root.path(), &["users.sql"], &[]);
    assert!(success, "{output}");
    // `none` switches it off.
    let (success, output) = check_in(
        root.path(),
        &["--template-syntax", "none", "users.sql"],
        &[],
    );
    assert!(!success, "{output}");
    assert!(output.contains("syntax"), "{output}");
    // The argument also applies to the nested configuration files.
    let (success, output) = check_in(root.path(), &["plain/users.sql"], &[]);
    assert!(!success, "{output}");
    let (success, output) = check_in(
        root.path(),
        &["--template-syntax=go-printf", "plain/users.sql"],
        &[],
    );
    assert!(success, "{output}");
}

/// Writes `files` below a new temporary directory.
fn write_tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    root
}

/// Commits `files` to a new git repository below a new temporary directory.
fn git_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = write_tree(files);
    git(root.path(), &["init", "--quiet"]);
    git(root.path(), &["add", "--all"]);
    git(
        root.path(),
        &["commit", "--quiet", "--no-verify", "--message", "init"],
    );
    root
}

fn git(cwd: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .expect("failed to run git");
    assert!(status.success(), "git {args:?} failed");
}

const DROP_COLUMN_REPO: &[(&str, &str)] = &[
    (
        "postgres-language-server.jsonc",
        r#"{ "db": { "disableConnection": true } }"#,
    ),
    ("a.sql", "alter table users drop column name;\n"),
];

/// With nothing staged there is nothing to check, which is not an error: a pre-commit hook runs
/// on every commit.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_staged_without_staged_files_snapshot() {
    let repo = git_repo(DROP_COLUMN_REPO);
    assert_snapshot!(run_check_with(
        &["--staged", "--log-level", "none"],
        None,
        Some(repo.path())
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn check_changed_without_changed_files_snapshot() {
    let repo = git_repo(DROP_COLUMN_REPO);
    assert_snapshot!(run_check_with(
        &["--changed", "--since", "HEAD", "--log-level", "none"],
        None,
        Some(repo.path())
    ));
}

#[test]
fn check_staged_checks_only_the_staged_files() {
    let repo = git_repo(&[
        DROP_COLUMN_REPO[0],
        DROP_COLUMN_REPO[1],
        ("b.sql", "select 1;\n"),
        ("notes.txt", "notes\n"),
    ]);
    std::fs::write(
        repo.path().join("b.sql"),
        "alter table users drop column name;\n",
    )
    .unwrap();
    git(repo.path(), &["add", "b.sql"]);

    let (_, output) = check_in(repo.path(), &["--staged", "--reporter", "github"], &[]);
    assert!(output.contains("file=b.sql,"), "{output}");
    assert!(!output.contains("a.sql"), "{output}");

    // Only files that aren't SQL are staged.
    git(repo.path(), &["reset", "--quiet"]);
    std::fs::write(repo.path().join("notes.txt"), "more notes\n").unwrap();
    git(repo.path(), &["add", "notes.txt"]);
    let (success, output) = check_in(repo.path(), &["--staged"], &[]);
    assert!(success, "{output}");
    assert!(output.contains("Checked 0 files"), "{output}");
}

/// Nothing listens on port 1.
const DEAD_PORT_REPO: &[(&str, &str)] = &[
    (
        "postgres-language-server.jsonc",
        r#"{
            "db": { "host": "127.0.0.1", "port": 1, "connTimeoutSecs": 1 },
            "files": { "ignore": ["ignored/**"] }
        }"#,
    ),
    ("notes.txt", "notes\n"),
];

/// Without a file to check, `--staged` and `--changed` don't connect to the database, so an
/// unreachable one doesn't fail a pre-commit hook.
#[test]
fn check_staged_and_changed_only_connect_with_files_to_check() {
    let repo = git_repo(DEAD_PORT_REPO);
    let nothing_selected = |args: &[&str]| {
        let (success, output) = check_in(repo.path(), args, &[]);
        assert!(success, "{args:?}: {output}");
        assert!(output.contains("Checked 0 files in "), "{args:?}: {output}");
        assert!(
            !output.contains("database/connection"),
            "{args:?}: {output}"
        );
    };
    nothing_selected(&["--staged"]);
    nothing_selected(&["--changed", "--since", "HEAD"]);

    // Only files that `check` skips are staged.
    std::fs::write(repo.path().join("notes.txt"), "more notes\n").unwrap();
    std::fs::create_dir(repo.path().join("ignored")).unwrap();
    std::fs::write(repo.path().join("ignored/a.sql"), "select 1;\n").unwrap();
    git(repo.path(), &["add", "--all"]);
    nothing_selected(&["--staged"]);

    // `--staged` ignores the paths, but a run with paths always checks the connection.
    let (success, output) = check_in(repo.path(), &["--staged", "notes.txt"], &[]);
    assert!(!success, "{output}");
    assert!(output.contains("database/connection"), "{output}");

    std::fs::write(repo.path().join("a.sql"), "select 1;\n").unwrap();
    git(repo.path(), &["add", "a.sql"]);
    let (success, output) = check_in(repo.path(), &["--staged"], &[]);
    assert!(!success, "{output}");
    assert!(output.contains("database/connection"), "{output}");
    assert!(output.contains("Checked 1 file in "), "{output}");
}

/// A run with paths checks the connection also without a file to check, so it reports a typo in a
/// path and an unreachable database at once.
#[test]
fn check_with_paths_connects_without_files_to_check() {
    let root = write_tree(DEAD_PORT_REPO);
    std::fs::create_dir(root.path().join("empty")).unwrap();
    for path in ["empty", "typo.sql"] {
        let (success, output) = check_in(root.path(), &[path], &[]);
        assert!(!success, "{path}: {output}");
        assert!(output.contains("database/connection"), "{path}: {output}");
        assert!(
            output.contains("No files were processed"),
            "{path}: {output}"
        );
    }
}

/// A base git doesn't know is an error, not a run without changed files.
#[test]
fn check_changed_fails_for_an_unknown_base() {
    let repo = git_repo(DROP_COLUMN_REPO);
    let (success, output) = check_in(repo.path(), &["--changed", "--since", "unknown"], &[]);
    assert!(!success, "{output}");
    assert!(output.contains("git diff failed"), "{output}");
}

/// Outside a git repository, `--staged` and `--changed` say that they need one, instead of
/// passing on what `git diff` says about its options there.
#[test]
fn staged_and_changed_need_a_git_repository() {
    let root = write_tree(DROP_COLUMN_REPO);
    for (args, argument) in [
        (&["--staged"][..], "--staged"),
        (&["--changed", "--since", "main"][..], "--changed"),
    ] {
        let (success, output) = check_in(root.path(), args, &[]);
        assert!(!success, "{output}");
        assert!(
            output.contains(&format!("{argument} needs a git repository, but ")),
            "{output}"
        );
        assert!(output.contains("is not inside one."), "{output}");
    }
}

/// A staged or changed file that can't be read fails the run, also when `--max-diagnostics 0`
/// prints none of the diagnostics.
#[test]
fn check_fails_for_an_unreadable_staged_or_changed_file() {
    let repo = git_repo(DROP_COLUMN_REPO);
    std::fs::write(repo.path().join("invalid.sql"), b"select \xff\xfe;\n").unwrap();
    git(repo.path(), &["add", "invalid.sql"]);
    let (success, output) = check_in(repo.path(), &["--staged", "--max-diagnostics", "0"], &[]);
    assert!(!success, "{output}");

    git(
        repo.path(),
        &["commit", "--quiet", "--no-verify", "--message", "invalid"],
    );
    let (success, output) = check_in(
        repo.path(),
        &["--changed", "--since", "HEAD~1", "--max-diagnostics", "0"],
        &[],
    );
    assert!(!success, "{output}");
}

/// The diagnostic limit only limits what is printed: the diagnostics that aren't printed still
/// decide the exit code.
#[test]
fn diagnostics_that_are_not_printed_still_fail_the_run() {
    let repo = git_repo(DROP_COLUMN_REPO);
    let (success, output) = check_in(
        repo.path(),
        &["a.sql", "--max-diagnostics", "0", "--error-on-warnings"],
        &[],
    );
    assert!(!success, "{output}");
}

/// The workers render the diagnostics of the terminal reporter: they print exactly
/// `--max-diagnostics` of them, and with `--colors=force` in color.
#[test]
fn check_prints_exactly_max_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..6 {
        std::fs::write(dir.path().join(format!("{index}.sql")), "selec 1;\n").unwrap();
    }
    for limit in [0, 2, 6] {
        let (success, output) = check_in(
            dir.path(),
            &[".", "--max-diagnostics", &limit.to_string()],
            &[],
        );
        assert!(!success, "{output}");
        assert_eq!(
            output.matches("Invalid statement").count(),
            limit,
            "{output}"
        );
        assert!(output.contains("Found 6 errors."), "{output}");
    }

    let (_, plain) = check_in(dir.path(), &["."], &[]);
    assert!(!plain.contains('\u{1b}'), "{plain}");
    let (_, colored) = check_in(dir.path(), &[".", "--colors=force"], &[]);
    assert_eq!(colored.matches("Invalid statement").count(), 6, "{colored}");
    assert!(colored.contains("\u{1b}[31m"), "{colored}");
}

/// The summary says how many diagnostics `--max-diagnostics` kept from being printed.
#[test]
fn check_says_how_many_diagnostics_are_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.sql"), "selec 1;\n").unwrap();
    std::fs::write(dir.path().join("b.sql"), "selec 2;\n").unwrap();
    std::fs::write(dir.path().join("c.sql"), "selec 3;\n").unwrap();
    let (success, output) = check_in(dir.path(), &[".", "--max-diagnostics", "1"], &[]);
    assert!(!success, "{output}");
    assert_eq!(output.matches("Invalid statement").count(), 1, "{output}");
    assert!(output.contains("Found 3 errors."), "{output}");
    assert!(output.contains("2 diagnostics not shown."), "{output}");

    let (_, output) = check_in(dir.path(), &[".", "--max-diagnostics=none"], &[]);
    assert_eq!(output.matches("Invalid statement").count(), 3, "{output}");
    assert!(!output.contains("not shown"), "{output}");
}

/// Runs `check` in `cwd` without the connection settings of the environment but with `envs`.
/// Returns whether it succeeded and its output.
fn check_in(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> (bool, String) {
    check_in_with_stdin(cwd, args, envs, "")
}

/// Like [`check_in`], with `stdin` piped to the command.
fn check_in_with_stdin(
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: &str,
) -> (bool, String) {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    for var in [
        "DATABASE_URL",
        "PGHOST",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGDATABASE",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("PGPASSFILE", "/nonexistent/pgpass");
    cmd.envs(envs.iter().copied());
    let output = cmd
        .current_dir(cwd)
        .args(["check", "--log-level", "none"])
        .args(args)
        .write_stdin(stdin)
        .output()
        .expect("failed to run CLI");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// `check` with paths only loads the configuration files on the way to them and below the folders
/// among them, so a broken configuration file elsewhere doesn't matter.
#[test]
fn check_only_loads_the_configuration_files_of_its_paths() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        (
            "tests/fixtures/broken/postgres-language-server.jsonc",
            "{ this is not json",
        ),
        (
            "db1/postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("a.sql", "select 1;\n"),
        ("db1/schema/a.sql", "alter table users drop column name;\n"),
    ]);

    let (success, output) = check_in(root.path(), &["a.sql"], &[]);
    assert!(success, "{output}");

    for path in ["db1/schema/a.sql", "db1"] {
        let (success, output) = check_in(root.path(), &["--reporter", "github", path], &[]);
        assert!(!success, "{output}");
        assert!(
            output.contains("::error title=lint/banDropColumn"),
            "the configuration of db1 doesn't apply to {path}:\n{output}"
        );
    }
}

/// A traversal checks the SQL files of the project that aren't ignored, once each, and skips the
/// other files silently, also if they are given as arguments.
#[cfg(unix)]
#[test]
fn check_finds_the_sql_files_among_others() {
    const DROP: &str = "alter table users drop column name;\n";
    let outside = write_tree(&[("h.sql", DROP), ("i.ts", DROP)]);
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "files": { "ignore": ["ignored", "ignored.sql", "links/ignored_link"] } }"#,
        ),
        (
            "nested/postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("a.sql", DROP),
        ("b.pg", DROP),
        ("c.ts", DROP),
        ("no_extension", DROP),
        ("ignored.sql", DROP),
        ("ignored/d.sql", DROP),
        ("folder.ts/e.sql", DROP),
        ("nested/f.sql", DROP),
        ("nested/g.ts", DROP),
        ("links/.gitkeep", ""),
    ]);
    // The temporary folder is behind a symbolic link on macOS. The cycle has to lead back to the
    // path of the working directory, or the traversal takes it for another folder.
    let root_path = root.path().canonicalize().unwrap();
    for (target, link) in [
        (outside.path().to_path_buf(), "folder"),
        (root_path.join("folder.ts"), "ignored_link"),
        (root_path.clone(), "cycle"),
        (root_path.join("missing.ts"), "broken.ts"),
    ] {
        std::os::unix::fs::symlink(target, root_path.join("links").join(link)).unwrap();
    }

    let (_, output) = check_in(&root_path, &["--reporter", "github"], &[]);
    let level_of = |path: &Path| {
        let file = format!("file={},", path.display());
        output
            .lines()
            .filter(|line| line.contains("title=lint/banDropColumn") && line.contains(&file))
            .map(|line| line.split(' ').next().unwrap())
            .collect::<Vec<_>>()
    };
    for file in ["a.sql", "b.pg", "folder.ts/e.sql"] {
        let level = level_of(&root_path.join(file));
        assert_eq!(level, ["::warning"], "{file}: {output}");
    }
    assert_eq!(level_of(&root_path.join("nested/f.sql")), ["::error"]);
    let findings = output.matches("title=lint/banDropColumn").count();
    assert_eq!(findings, 4, "{output}");

    let (_, output) = check_in(&root_path, &[], &[]);
    assert!(output.contains("broken.ts"), "{output}");

    let args = ["--reporter", "github", "a.sql", "c.ts", "no_extension"];
    let (_, output) = check_in(&root_path, &args, &[]);
    let findings = output.matches("title=lint/banDropColumn").count();
    assert_eq!(findings, 1, "{output}");
}

/// Links that lead back into the project check each file once, with the settings of its nearest
/// configuration file. `linked_trees.rs` checks this on random trees.
#[cfg(unix)]
#[test]
fn check_finds_a_file_once_however_links_lead_to_it() {
    const DROP: &str = "alter table users drop column name;\n";
    const ROOT: &str = r#"{ "db": { "disableConnection": true } }"#;
    let guard = write_tree(&[
        ("project/postgres-language-server.jsonc", ROOT),
        (
            "project/nested/postgres-language-server.jsonc",
            r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("project/a.sql", DROP),
        ("project/nested/deep/b.sql", DROP),
        ("project/sub/c.sql", DROP),
    ]);
    let project = guard.path().join("project");
    let alias = guard.path().join("alias");
    let link = |target: &Path, path: &str| {
        std::os::unix::fs::symlink(target, project.join(path)).unwrap();
    };
    link(&project, "../alias");
    link(&alias, "sub/alias");
    link(Path::new(".."), "nested/up");

    let findings = |args: &[&str]| {
        let args = [&["--reporter", "github"], args].concat();
        let (_, output) = check_in(&project, &args, &[]);
        let mut findings: Vec<_> = output
            .lines()
            .filter(|line| line.contains("title=lint/banDropColumn"))
            .map(|line| {
                let file = line.split(['/', ',']).find(|part| part.ends_with(".sql"));
                format!("{} {}", file.unwrap(), line.split(' ').next().unwrap())
            })
            .collect();
        findings.sort();
        findings
    };
    let expected = ["a.sql ::warning", "b.sql ::error", "c.sql ::warning"];
    // `sub` leads to the other files, whose configuration file is outside of it.
    for args in [".", "sub"] {
        assert_eq!(findings(&[args]), expected, "{args}");
    }
    assert_eq!(findings(&["sub/alias/nested/deep"]), expected[1..2]);

    // Following a link doesn't take long if thousands lead to the same folder.
    std::fs::create_dir(project.join("links")).unwrap();
    for index in 0..3_000 {
        link(&alias, &format!("links/{index}"));
    }
    assert_eq!(findings(&["."]), expected);
}

/// A link that the user names is reported by the path that they wrote, which the annotations of the
/// GitHub reporter need.
#[cfg(unix)]
#[test]
fn check_reports_a_named_link_by_its_path() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("a/b.sql", "alter table users drop column name;\n"),
    ]);
    std::os::unix::fs::symlink("a/b.sql", root.path().join("link.sql")).unwrap();
    std::os::unix::fs::symlink("a", root.path().join("folder")).unwrap();

    for (args, file) in [
        (&["link.sql"][..], "link.sql"),
        (&["./link.sql"], "./link.sql"),
        (&["folder"], "folder/b.sql"),
        // A file is checked once, by its own path.
        (&["folder", "link.sql", "a"], "a/b.sql"),
    ] {
        let args = [&["--reporter", "github", "--only=banDropColumn"], args].concat();
        let (_, output) = check_in(root.path(), &args, &[]);
        assert_eq!(output.matches("file=").count(), 1, "{output}");
        assert!(output.contains(&format!("file={file},")), "{output}");
    }
}

/// A file that the configuration ignores is checked if the user names a link to it that isn't
/// ignored, instead of succeeding without a finding.
#[cfg(unix)]
#[test]
fn check_reports_an_ignored_file_that_a_named_link_leads_to() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "files": { "ignore": ["ignored"] } }"#,
        ),
        ("ignored/a.sql", "selec 1;\n"),
    ]);
    std::os::unix::fs::symlink("ignored/a.sql", root.path().join("link.sql")).unwrap();
    std::os::unix::fs::symlink("ignored", root.path().join("folder")).unwrap();

    for args in [&["link.sql"][..], &["folder"], &[".", "link.sql"]] {
        let (success, output) = check_in(root.path(), args, &[]);
        assert!(!success, "{args:?}: {output}");
        assert!(output.contains("Invalid statement"), "{args:?}: {output}");
    }
}

/// A nested configuration file that can't be loaded is reported with its path, its folder uses
/// the default settings, and the other files are still checked.
#[test]
fn check_reports_a_broken_nested_configuration_and_continues() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        (
            "tests/fixtures/broken/postgres-language-server.jsonc",
            "{ this is not json",
        ),
        ("a.sql", "alter table users drop column name;\n"),
        (
            "tests/fixtures/broken/b.sql",
            "alter table users drop column name;\n",
        ),
    ]);

    let (success, output) = check_in(root.path(), &[], &[]);
    assert!(!success, "{output}");
    assert!(
        output.lines().any(|line| line.contains("broken")
            && line.contains("postgres-language-server.jsonc")
            && line.contains("configuration")),
        "the broken configuration file is not named:\n{output}"
    );

    let (_, output) = check_in(root.path(), &["--reporter", "github"], &[]);
    let level_of = |file: &str| {
        output
            .lines()
            .find(|line| line.contains("title=lint/banDropColumn") && line.contains(file))
            .and_then(|line| line.strip_prefix("::"))
            .and_then(|line| line.split(' ').next())
    };
    assert_eq!(level_of("a.sql"), Some("error"), "{output}");
    // The defaults, not the root configuration's `error`.
    assert_eq!(level_of("b.sql"), Some("warning"), "{output}");
}

/// With `--stdin-file-path`, a nested configuration file that can't be loaded fails the command,
/// like it does for the files of a traversal.
#[test]
fn stdin_fails_on_a_broken_nested_configuration() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        (
            "broken/postgres-language-server.jsonc",
            "{ this is not json",
        ),
    ]);

    for command in ["check", "format"] {
        let output = cargo_bin_cmd!("postgres-language-server")
            .current_dir(root.path())
            .args([command, "--log-level", "none", "--stdin-file-path"])
            .arg(Path::new("broken").join("a.sql"))
            .write_stdin("select 1;\n")
            .output()
            .expect("failed to run CLI");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{command}: {stderr}");
        assert!(
            stderr.contains("postgres-language-server.jsonc"),
            "{command}: the broken configuration file is not named:\n{stderr}"
        );
    }
}

/// The database environment variables don't replace the database of a nested configuration file
/// that sets one, so that `db1/` and `db2/` keep their own databases.
#[cfg(target_os = "linux")]
#[test]
fn the_environment_does_not_replace_the_database_of_a_nested_configuration() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        (
            "db1/postgres-language-server.jsonc",
            r#"{ "db": { "host": "127.0.0.1", "port": 5432, "username": "postgres", "password": "postgres", "database": "nested_db_that_does_not_exist" } }"#,
        ),
        ("db1/a.sql", "select 1;\n"),
    ]);

    for envs in [
        &[][..],
        &[("PGDATABASE", "postgres")][..],
        &[(
            "DATABASE_URL",
            "postgresql://postgres:postgres@127.0.0.1:5432/postgres",
        )][..],
    ] {
        let (_, output) = check_in(root.path(), &["db1/a.sql"], envs);
        assert!(
            output.contains("nested_db_that_does_not_exist"),
            "with {envs:?}, the nested configuration did not use its own database:\n{output}"
        );
    }
}

/// `--search-path` replaces the `db.searchPath` of the configuration file instead of being
/// appended to it, like the client overrides of the language server.
#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn the_search_path_argument_replaces_the_search_path_of_the_configuration_file(
    test_db: PgPool,
) {
    for statement in [
        "create schema other",
        "create table public.items (a int)",
        "create table other.items (b int)",
    ] {
        sqlx::query(statement).execute(&test_db).await.unwrap();
    }
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "searchPath": ["public"] } }"#,
        ),
        ("a.sql", "select b from items;\n"),
    ]);
    let opts = test_db.connect_options();
    let port = opts.get_port().to_string();
    let connection = [
        "--host",
        opts.get_host(),
        "--port",
        &port,
        "--username",
        "postgres",
        "--password",
        "postgres",
        "--database",
        opts.get_database().unwrap_or("postgres"),
    ];

    // The search path of the file finds `public.items`, which has no column `b`.
    let (_, output) = check_in(root.path(), &[&connection[..], &["a.sql"]].concat(), &[]);
    assert!(output.contains("lint/unknownColumn"), "{output}");

    let (_, output) = check_in(
        root.path(),
        &[&connection[..], &["--search-path", "other", "a.sql"]].concat(),
        &[],
    );
    assert!(!output.contains("database/connection"), "{output}");
    assert!(!output.contains("lint/unknownColumn"), "{output}");
}

/// A connection argument such as `--host` replaces its part of the `connectionString` of the
/// configuration file, which would otherwise win over it, like the client overrides of the
/// language server.
#[cfg(target_os = "linux")]
#[test]
fn connection_arguments_win_over_the_connection_string_of_the_configuration_file() {
    // Nothing listens on ports 1 and 2.
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "connectionString": "postgres://postgres@127.0.0.1:1/from_the_file", "connTimeoutSecs": 1 } }"#,
        ),
        ("a.sql", "select 1;\n"),
    ]);
    let (success, output) = check_in(
        root.path(),
        &[
            "--host",
            "127.0.0.1",
            "--port",
            "2",
            "--database",
            "from_the_arguments",
            "a.sql",
        ],
        &[],
    );
    assert!(!success, "{output}");
    assert!(
        output.contains("127.0.0.1:2/from_the_arguments"),
        "the arguments didn't replace the connection string:\n{output}"
    );
    assert!(!output.contains("from_the_file"), "{output}");
}

/// A connection argument replaces only its part of the `connectionString` of the configuration
/// file: `--database` alone still connects to the host of the file, and reports that it can't.
#[cfg(target_os = "linux")]
#[test]
fn a_connection_argument_keeps_the_rest_of_the_connection_string() {
    // Nothing listens on port 1.
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "connectionString": "postgres://postgres@127.0.0.1:1/from_the_file", "connTimeoutSecs": 1 } }"#,
        ),
        ("a.sql", "select 1;\n"),
    ]);
    let (success, output) = check_in(
        root.path(),
        &["--database", "from_the_arguments", "a.sql"],
        &[],
    );
    assert!(!success, "the connection was skipped:\n{output}");
    assert!(
        output.contains("127.0.0.1:1/from_the_arguments"),
        "the argument didn't replace the database of the connection string:\n{output}"
    );
}

/// Without a project configuration, `check` says that it uses the user configuration, on stderr
/// so that it stays out of the reporters' output.
#[cfg(unix)]
#[test]
fn check_announces_the_user_configuration() {
    let root = write_tree(&[
        (
            "config/postgres-language-server/postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("project/a.sql", "select 1;\n"),
    ]);
    let config_home = root.path().join("config");
    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(root.path().join("project"))
        .env("XDG_CONFIG_HOME", &config_home)
        .args([
            "check",
            "--log-level",
            "none",
            "--reporter",
            "json",
            "a.sql",
        ])
        .output()
        .expect("failed to run CLI");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let user_configuration = config_home
        .join("postgres-language-server")
        .join("postgres-language-server.jsonc");
    assert!(
        stderr.contains(&format!(
            "Using the user configuration at {}",
            user_configuration.display()
        )),
        "{stderr}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("user configuration"),
        "the announcement ended up in the report"
    );
}

/// Relative paths of the configuration file are relative to its folder, also when `check` runs
/// in a folder below it.
#[test]
fn relative_paths_are_relative_to_the_configuration_file() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "migrations": { "migrationsDir": "migrations", "after": 5 } }"#,
        ),
        (
            "migrations/0009_later.sql",
            "alter table users drop column name;\n",
        ),
        ("sub/a.sql", "select 1;\n"),
    ]);

    let migration = Path::new("..").join("migrations").join("0009_later.sql");
    let (_, output) = check_in(
        &root.path().join("sub"),
        &[migration.to_str().unwrap()],
        &[],
    );
    // `banDropColumn` only runs on migrations once `migrations` is configured.
    assert!(
        output.contains("lint/banDropColumn"),
        "the file is not recognised as a migration:\n{output}"
    );
}

/// `check` verifies the databases of all configuration files at the same time, and reports each
/// one it can't reach with its address and the folder that uses it.
#[cfg(target_os = "linux")]
#[test]
fn check_reports_every_unreachable_database_at_once() {
    let unreachable = |port: u16| {
        format!(
            r#"{{ "db": {{ "host": "10.255.255.1", "port": {port}, "username": "postgres", "password": "postgres", "connTimeoutSecs": 2 }} }}"#
        )
    };
    let (one, two, three) = (unreachable(5001), unreachable(5002), unreachable(5003));
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("db1/postgres-language-server.jsonc", &one),
        ("db2/postgres-language-server.jsonc", &two),
        ("db3/postgres-language-server.jsonc", &three),
        ("db1/a.sql", "select 1;\n"),
        ("db2/a.sql", "select 1;\n"),
        ("db3/a.sql", "select 1;\n"),
    ]);

    let start = std::time::Instant::now();
    let (success, output) = check_in(root.path(), &[], &[]);
    let elapsed = start.elapsed();
    assert!(!success, "{output}");
    for (port, folder) in [(5001, "db1"), (5002, "db2"), (5003, "db3")] {
        let address = format!("postgres@10.255.255.1:{port}/postgres, the database of ");
        assert!(
            output.lines().any(|line| line.contains(&address)
                && line.contains(&root.path().join(folder).display().to_string())),
            "the database of {folder} is not reported:\n{output}"
        );
    }
    // One connection timeout for the check, not one per database.
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "the connection checks ran one after the other: {elapsed:?}"
    );
}

/// A server that rejects every login like Postgres does, which isn't retried, and counts the
/// connections.
struct BrokenDatabase {
    port: u16,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl BrokenDatabase {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = std::sync::Arc::<std::sync::atomic::AtomicUsize>::default();
        let counter = std::sync::Arc::clone(&connections);
        // Ends with the process of the test.
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // A connection that only probes the port sends no startup message.
                let _ = connection.and_then(reject_login);
            }
        });
        Self { port, connections }
    }

    fn config(&self) -> String {
        format!(
            r#"{{ "db": {{ "connectionString": "postgres://postgres:postgres@127.0.0.1:{}/postgres?sslmode=disable" }} }}"#,
            self.port
        )
    }

    /// How many connections there were since the last call.
    fn take_connections(&self) -> usize {
        // The server handles one connection after the other, so once it closes this one, it has
        // counted those before it.
        let mut last = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        last.shutdown(std::net::Shutdown::Write).unwrap();
        std::io::Read::read_to_end(&mut last, &mut Vec::new()).unwrap();
        self.connections
            .swap(0, std::sync::atomic::Ordering::SeqCst)
            - 1
    }

    /// Whether `output` reports that this database can't be used.
    fn is_reported(&self, output: &str) -> bool {
        output.contains(&format!("127.0.0.1:{}/", self.port))
    }
}

/// Answers the startup message with an error, as Postgres does for an unknown database.
fn reject_login(mut connection: std::net::TcpStream) -> std::io::Result<()> {
    use std::io::{Read, Write};

    let mut startup = [0; 1024];
    if connection.read(&mut startup)? == 0 {
        return Ok(());
    }
    let fields = b"SFATAL\0VFATAL\0C3D000\0Mthe database is down\0\0";
    let length = u32::try_from(fields.len() + 4).unwrap();
    connection.write_all(b"E")?;
    connection.write_all(&length.to_be_bytes())?;
    connection.write_all(fields)
}

/// `check` only connects to the databases that the checked files use, so the one of the root
/// configuration can be down if every file has another one.
#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn check_only_connects_to_the_databases_of_its_files(test_db: PgPool) {
    let down = BrokenDatabase::start();
    let reachable = format!(
        r#"{{ "db": {{ "connectionString": "{}" }} }}"#,
        get_database_url(&test_db)
    );
    let repo = git_repo(&[
        ("postgres-language-server.jsonc", &down.config()),
        ("db1/postgres-language-server.jsonc", &reachable),
        ("db1/a.sql", "select 1;\n"),
        ("db1/sub/b.sql", "select 1;\n"),
        ("empty/notes.txt", "notes\n"),
    ]);
    let passes = |args: &[&str]| {
        let (success, output) = check_in_with_stdin(repo.path(), args, &[], "select 1;\n");
        assert!(success, "{args:?}: {output}");
        assert_eq!(down.take_connections(), 0, "{args:?}: {output}");
    };
    let fails = |args: &[&str]| {
        let (success, output) = check_in_with_stdin(repo.path(), args, &[], "select 1;\n");
        assert!(!success, "{args:?}: {output}");
        assert!(output.contains("database/connection"), "{args:?}: {output}");
        assert!(down.is_reported(&output), "{args:?}: {output}");
        assert!(down.take_connections() > 0, "{args:?}: {output}");
    };

    passes(&[]);
    passes(&["."]);
    passes(&["db1/a.sql"]);
    passes(&["--stdin-file-path", "db1/new.sql"]);
    fails(&["--stdin-file-path", "new.sql"]);
    // Without a file to check, every database is.
    fails(&["empty"]);

    std::fs::write(repo.path().join("db1/a.sql"), "select 2;\n").unwrap();
    git(repo.path(), &["add", "--all"]);
    passes(&["--staged"]);

    // A file that uses the database of the root configuration, next to those that don't.
    std::fs::write(repo.path().join("root.sql"), "select 1;\n").unwrap();
    git(repo.path(), &["add", "--all"]);
    fails(&["--staged"]);
    fails(&[]);
    fails(&["db1", "root.sql"]);
    passes(&["db1"]);
}

/// `check` tests a database that several folders use once, and reports it once.
#[test]
fn check_tests_a_database_that_several_folders_use_once() {
    let (root_down, shared) = (BrokenDatabase::start(), BrokenDatabase::start());
    let root = write_tree(&[
        ("postgres-language-server.jsonc", &root_down.config()),
        ("db1/postgres-language-server.jsonc", &shared.config()),
        ("db2/postgres-language-server.jsonc", &shared.config()),
        ("db1/a.sql", "select 1;\n"),
        ("db2/a.sql", "select 1;\n"),
    ]);
    let (success, output) = check_in(root.path(), &[], &[]);
    assert!(!success, "{output}");
    assert_eq!(root_down.take_connections(), 0, "{output}");
    assert!(!root_down.is_reported(&output), "{output}");
    // Each test that fails has its own message, which names the folders that it is for.
    let errors: Vec<_> = output
        .lines()
        .filter(|line| line.contains("Could not connect to"))
        .collect();
    assert_eq!(errors.len(), 1, "{output}");
    for folder in ["db1", "db2"] {
        let folder = root.path().join(folder).display().to_string();
        assert!(errors[0].contains(&folder), "{output}");
    }
}

/// Without a file to check, `check` reports the databases of the root and the nested configuration
/// files.
#[test]
fn check_without_files_connects_to_every_database() {
    let (root_down, nested_down) = (BrokenDatabase::start(), BrokenDatabase::start());
    let root = write_tree(&[
        ("postgres-language-server.jsonc", &root_down.config()),
        ("db1/postgres-language-server.jsonc", &nested_down.config()),
        ("db1/notes.txt", "notes\n"),
    ]);
    let (success, output) = check_in(root.path(), &["."], &[]);
    assert!(!success, "{output}");
    assert!(root_down.is_reported(&output), "{output}");
    assert!(nested_down.is_reported(&output), "{output}");
}

/// Without `vcs.enabled`, `.gitignore` doesn't hide nested configuration files, like it doesn't
/// hide the files to check.
#[test]
fn nested_configurations_ignore_gitignore_without_vcs() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "vcs": { "enabled": false } }"#,
        ),
        (".gitignore", "generated/\n"),
        (
            "generated/postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("generated/a.sql", "alter table users drop column name;\n"),
    ]);

    let (_, output) = check_in(root.path(), &["--reporter", "github"], &[]);
    assert!(
        output
            .lines()
            .any(|line| line.starts_with("::error title=lint/banDropColumn")
                && line.contains("a.sql")),
        "the configuration in the gitignored folder doesn't apply:\n{output}"
    );
}

/// A relative path in the arguments is relative to the working directory, like any other path
/// typed on the command line, not to the folder of the configuration file.
#[test]
fn relative_path_arguments_are_relative_to_the_working_directory() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        (
            "sub/migrations/0009_later.sql",
            "alter table users drop column name;\n",
        ),
    ]);

    let migration = Path::new("migrations").join("0009_later.sql");
    let (_, output) = check_in(
        &root.path().join("sub"),
        &[
            "--migrations-dir",
            "migrations",
            "--after",
            "5",
            migration.to_str().unwrap(),
        ],
        &[],
    );
    // `banDropColumn` only runs on migrations once `migrations` is configured.
    assert!(
        output.contains("lint/banDropColumn"),
        "the file is not recognised as a migration:\n{output}"
    );
}

/// `--after` is read like `after` in the configuration file: as a version of the migration tool,
/// with a warning if it isn't one. The file's own `after` is replaced, so it isn't reported.
#[test]
fn after_argument_that_is_no_version_is_reported() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true }, "migrations": { "migrationsDir": "migrations", "after": "v0" } }"#,
        ),
        (
            "migrations/0009_later.sql",
            "alter table users drop column name;\n",
        ),
    ]);
    let migration = Path::new("migrations").join("0009_later.sql");

    let (_, output) = check_in(
        root.path(),
        &["--after", "v1", migration.to_str().unwrap()],
        &[],
    );
    assert!(
        output
            .contains("`migrations.after` is `v1`, which is not a version of plain SQL migrations"),
        "{output}"
    );
    // The file is checked, since `v1` ignores nothing.
    assert!(output.contains("lint/banDropColumn"), "{output}");

    let (_, output) = check_in(
        root.path(),
        &["--after", "0010", migration.to_str().unwrap()],
        &[],
    );
    assert!(!output.contains("`migrations.after` is `0010`"), "{output}");
    assert!(!output.contains("lint/banDropColumn"), "{output}");
}

/// Runs `check` with the database settings given in `args` only, without the connection
/// settings of the environment running the tests.
#[cfg(target_os = "linux")]
fn run_check_without_db_env(args: &[&str], envs: &[(&str, &str)]) -> String {
    run_check_without_db_env_with(args, envs, None)
}

/// [`run_check_without_db_env`] with `stdin`.
#[cfg(target_os = "linux")]
fn run_check_without_db_env_with(
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&str>,
) -> String {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    if let Some(input) = stdin {
        cmd.write_stdin(input);
    }
    for var in [
        "DATABASE_URL",
        "PGHOST",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGDATABASE",
    ] {
        cmd.env_remove(var);
    }
    // Keep the passfile of the user running the tests out of it.
    cmd.env("PGPASSFILE", "/nonexistent/pgpass");
    cmd.envs(envs.iter().copied());

    let mut full_args = vec!["check", "--config-path", CONFIG_PATH, "--log-level", "none"];
    full_args.extend_from_slice(args);
    let output = cmd.args(full_args).output().expect("failed to run CLI");

    normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn run_check(args: &[&str]) -> String {
    let mut full_args = vec!["--config-path", CONFIG_PATH, "--log-level", "none"];
    full_args.extend_from_slice(args);
    run_check_with(&full_args, None, None)
}

fn run_check_with(args: &[&str], stdin: Option<&str>, cwd: Option<&Path>) -> String {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if let Some(input) = stdin {
        cmd.write_stdin(input);
    }

    let mut full_args = vec!["check"];
    full_args.extend_from_slice(args);
    let output = cmd.args(full_args).output().expect("failed to run CLI");

    normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn normalize_durations(input: &str) -> String {
    let mut content = input.to_owned();

    let mut search_start = 0;
    while let Some(relative) = content[search_start..].find(" in ") {
        let start = search_start + relative + 4;
        // Find end of sentence period: scan for '.' that is followed by
        // a non-digit (or EOL), skipping decimal points inside durations.
        let rest = &content[start..];
        let mut dot_search = 0;
        let mut found_end = None;
        while let Some(dot_rel) = rest[dot_search..].find('.') {
            let dot_pos = dot_search + dot_rel;
            let after_dot = dot_pos + 1;
            if after_dot >= rest.len() || !rest.as_bytes()[after_dot].is_ascii_digit() {
                found_end = Some(start + dot_pos);
                break;
            }
            dot_search = after_dot;
        }
        if let Some(end) = found_end {
            if content[start..end].chars().any(|c| c.is_ascii_digit()) {
                content.replace_range(start..end, "<duration>");
                search_start = start + "<duration>".len() + 1;
                continue;
            }
            search_start = end + 1;
        } else {
            break;
        }
    }

    let mut time_search = 0;
    while let Some(relative) = content[time_search..].find("time=\"") {
        let start = time_search + relative + 6;
        if let Some(end_rel) = content[start..].find('"') {
            let end = start + end_rel;
            if content[start..end].chars().any(|c| c.is_ascii_digit()) {
                content.replace_range(start..end, "<duration>");
            }
            time_search = end + 1;
        } else {
            break;
        }
    }

    // Normalize JSON "duration":12345 and "duration": 12345 (numeric nanos)
    for json_dur_pat in &["\"duration\":", "\"duration\": "] {
        let mut json_search = 0;
        while let Some(relative) = content[json_search..].find(json_dur_pat) {
            let start = json_search + relative + json_dur_pat.len();
            let rest = &content[start..];
            // Skip if it's a string value (already handled or not numeric)
            if rest.starts_with('"') {
                json_search = start + 1;
                continue;
            }
            let num_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if num_end > 0 {
                content.replace_range(start..start + num_end, "0");
                json_search = start + 1;
            } else {
                json_search = start + 1;
            }
        }
    }

    // Normalize Rust Debug durations (e.g. "4.877792ms", "1.23s", "123µs", "123ns")
    // used by summary reporter: "file(s) in 4.877ms." / "Completed in 4.877ms."
    for prefix in &["file(s) in ", "Completed in "] {
        let mut search = 0;
        while let Some(relative) = content[search..].find(prefix) {
            let start = search + relative + prefix.len();
            // Find the end of the duration: digits, '.', and time unit suffix
            let rest = &content[start..];
            let dur_end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '.' && c != 'µ')
                .unwrap_or(rest.len());
            // Include trailing unit letters (m, s, n, etc.)
            let after_digits = &rest[dur_end..];
            let unit_end = after_digits
                .find(|c: char| !c.is_ascii_lowercase())
                .unwrap_or(after_digits.len());
            let total_end = start + dur_end + unit_end;
            if total_end > start {
                content.replace_range(start..total_end, "<duration>");
                search = start + "<duration>".len();
            } else {
                search = start + 1;
            }
        }
    }

    content
}

fn normalize_output(status: ExitStatus, stdout: &str, stderr: &str) -> String {
    let normalized_stdout = normalize_test_environment(&normalize_durations(stdout));
    let normalized_stderr = normalize_diagnostics(stderr);
    let status_label = if status.success() {
        "success"
    } else {
        "failure"
    };
    format!(
        "status: {status_label}\nstdout:\n{}\nstderr:\n{}\n",
        normalized_stdout.trim_end(),
        normalized_stderr.trim_end()
    )
}

/// Replaces the address of the database in connection errors, which names the database that
/// `sqlx::test` creates, and the working directory.
fn normalize_test_environment(input: &str) -> String {
    const PREFIX: &str = "Could not connect to ";
    let mut output = String::new();
    let mut rest = input;
    while let Some(start) = rest.find(PREFIX) {
        output.push_str(&rest[..start + PREFIX.len()]);
        output.push_str("<database>");
        rest = &rest[start + PREFIX.len()..];
        let end = rest.find([',', ' ']).unwrap_or(rest.len());
        rest = &rest[end..];
    }
    output.push_str(rest);
    match std::env::current_dir() {
        Ok(cwd) => output.replace(&cwd.display().to_string(), "<cwd>"),
        Err(_) => output,
    }
}

fn normalize_diagnostics(input: &str) -> String {
    let normalized = normalize_test_environment(&normalize_durations(input));
    let mut lines = normalized.lines().peekable();
    let mut diagnostic_sections: Vec<String> = Vec::new();
    let mut other_lines: Vec<String> = Vec::new();

    while let Some(line) = lines.next() {
        if is_path_line(line) {
            let mut block = String::from(line);
            while let Some(&next) = lines.peek() {
                if is_path_line(next) || next.starts_with("check ") {
                    break;
                }
                block.push('\n');
                block.push_str(next);
                lines.next();
            }
            diagnostic_sections.push(trim_trailing_newlines(block));
        } else {
            other_lines.push(line.to_string());
        }
    }

    diagnostic_sections.sort();

    let mut parts = Vec::new();
    if !diagnostic_sections.is_empty() {
        parts.push(diagnostic_sections.join("\n\n"));
    }

    let rest = trim_trailing_newlines(other_lines.join("\n"));
    if rest.trim().is_empty() {
        parts.join("\n\n")
    } else if parts.is_empty() {
        rest
    } else {
        parts.push(rest);
        parts.join("\n\n")
    }
}

fn is_path_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    (trimmed.starts_with("./") || trimmed.starts_with("tests/"))
        && trimmed.contains(':')
        && trimmed.contains(" syntax")
}

fn trim_trailing_newlines(mut value: String) -> String {
    while value.ends_with('\n') {
        value.pop();
    }
    value
}

/// Runs `check` with the given arguments on a file with `content`, with the test config plus the
/// `config` entries, and returns the file afterwards and the output of the command.
fn check_file(name: &str, config: &str, args: &[&str], content: &str) -> (String, String) {
    let dir = Path::new("tests/fixtures").join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut base = std::fs::read_to_string(CONFIG_PATH).unwrap();
    if !config.is_empty() {
        base = format!("{},{config}}}", base.trim_end().strip_suffix('}').unwrap());
    }
    let config_path = dir.join("postgres-language-server.jsonc");
    std::fs::write(&config_path, base).unwrap();
    let file = dir.join("migration.sql");
    std::fs::write(&file, content).unwrap();

    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let output = cmd
        .args(["check", "--config-path", config_path.to_str().unwrap()])
        .args(["--log-level", "none", "--disable-db"])
        .args(args)
        .arg(file.to_str().unwrap())
        .output()
        .expect("failed to run CLI");

    let fixed = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (fixed, output)
}

/// The file after `check` with the given arguments, see [`check_file`].
fn check_fixed(name: &str, config: &str, args: &[&str], content: &str) -> String {
    check_file(name, config, args, content).0
}

#[test]
fn check_fix_writes_safe_fixes() {
    // The section runs outside a transaction, so adding `CONCURRENTLY` is safe.
    let content = "-- migrate:up transaction:false\nreindex index my_index;\n";
    assert_eq!(
        check_fixed(
            "fix-safe",
            r#""migrations": {"tool": "dbmate"}"#,
            &["--fix"],
            content
        ),
        "-- migrate:up transaction:false\nreindex index concurrently my_index;\n",
    );
}

/// A variable under its name from before 1.0 stops the run with an error that names the new
/// name, instead of being ignored.
#[test]
fn removed_env_variable_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let (success, output) = check_in(
        root.path(),
        &["--disable-db", "."],
        &[("PGT_LOG_LEVEL", "info")],
    );
    assert!(!success, "{output}");
    assert!(
        output.contains("PGT_LOG_LEVEL was removed in 1.0. Set PGLS_LOG_LEVEL instead."),
        "{output}"
    );
}

/// `safety` selected every rule before 1.0, so selecting only the group now would silently
/// check less.
#[test]
fn only_safety_is_an_error() {
    let root = tempfile::tempdir().unwrap();
    let (success, output) = check_in(root.path(), &["--disable-db", "--only=safety", "."], &[]);
    assert!(!success, "{output}");
    assert!(
        output.contains("`safety` was removed in 1.0. Use `lint` instead."),
        "{output}"
    );
}

/// A setting that 1.0 removed fails the run, with an error that names its replacement.
#[test]
fn removed_section_markers_fail_with_their_replacement() {
    let content = "-- migrate:up transaction:false\nreindex index my_index;\n";
    let (fixed, output) = check_file(
        "removed-section-markers",
        r#""migrations": {"sectionMarkers": "dbmate"}"#,
        &["--fix"],
        content,
    );
    assert_eq!(fixed, content, "{output}");
    assert!(
        output.contains("`migrations.sectionMarkers` was removed in 1.0. Use `migrations.tool`"),
        "{output}"
    );
}

/// A flag that 1.0 removed fails the run, with an error that names its replacement.
#[test]
fn removed_section_markers_flag_fails_with_its_replacement() {
    let content = "select 1;\n";
    let (_, output) = check_file(
        "removed-section-markers-flag",
        "",
        &["--section-markers", "dbmate"],
        content,
    );
    assert!(
        output.contains("`--section-markers` was removed in 1.0. Use `--migration-tool` instead."),
        "{output}"
    );
}

/// The snake_case flags that 1.0 renamed fail the run, with an error that names the new flag.
#[test]
fn renamed_snake_case_flags_fail_with_their_replacement() {
    for (args, message) in [
        (
            ["--search_path", "app"],
            "`--search_path` was removed in 1.0. Use `--search-path` instead.",
        ),
        (
            ["--conn_timeout_secs", "1"],
            "`--conn_timeout_secs` was removed in 1.0. Use `--conn-timeout-secs` instead.",
        ),
    ] {
        let (_, output) = check_file("renamed-flags", "", &args, "select 1;\n");
        assert!(output.contains(message), "{output}");
    }
}

#[test]
fn check_fix_without_section_markers_needs_unsafe() {
    // Without section markers, we don't know whether the migration tool runs the file in a
    // transaction, where `CONCURRENTLY` fails.
    let content = "reindex index my_index;\n";
    let (fixed, output) = check_file("fix-plain", "", &["--fix"], content);
    assert_eq!(fixed, content);
    assert!(
        output.contains("Skipped 1 unsafe fix. Rerun with --fix --unsafe to apply them."),
        "{output}"
    );
    assert_eq!(
        check_fixed("fix-plain-unsafe", "", &["--fix", "--unsafe"], content),
        "reindex index concurrently my_index;\n"
    );
}

/// `--verbose` lists a fixed file once among the processed files and once among the fixed ones.
#[test]
fn check_fix_verbose_lists_a_fixed_file_once() {
    let (fixed, output) = check_file(
        "fix-verbose",
        "",
        &["--fix", "--unsafe", "--verbose"],
        "reindex index my_index;\n",
    );
    assert_eq!(fixed, "reindex index concurrently my_index;\n", "{output}");
    assert!(output.contains("Files fixed:"), "{output}");
    assert_eq!(output.matches("migration.sql").count(), 2, "{output}");
}

#[test]
fn check_reports_fixable_diagnostics() {
    let (_, output) = check_file("fixable", "", &[], "reindex index my_index;\n");
    assert!(output.contains(" FIXABLE "), "{output}");
    assert!(
        output.contains("1 diagnostic has a fix. Run with --fix to apply the safe fixes, and with --fix --unsafe to apply all of them."),
        "{output}"
    );
    assert!(!output.contains("No fixes applied."), "{output}");
}

#[test]
fn check_fix_only_applies_the_selected_rules() {
    let content = "create table t (a json, b varchar(10));\n";
    let args = ["--fix", "--unsafe", "--only=preferJsonb"];
    let (fixed, output) = check_file("fix-only", "", &args, content);
    assert_eq!(
        fixed, "create table t (a jsonb, b varchar(10));\n",
        "{output}"
    );
    // The diagnostics of other rules are left out too.
    assert!(!output.contains("preferTextField"), "{output}");

    let args = ["--fix", "--unsafe", "--only=style", "--skip=preferJsonb"];
    assert_eq!(
        check_fixed("fix-skip", "", &args, content),
        "create table t (a json, b text);\n"
    );
}

#[test]
fn check_stdin_applies_fixes() {
    let output = run_check_with(
        &[
            "--config-path",
            CONFIG_PATH,
            "--log-level",
            "none",
            "--fix",
            "--unsafe",
            "--stdin-file-path",
            "tests/fixtures/virtual.sql",
        ],
        Some("reindex index my_index;\n"),
        None,
    );
    assert!(
        output.contains("stdout:\nreindex index concurrently my_index;\n"),
        "{output}"
    );
}

/// `check` and `format` print the code from stdin as it is if the settings skip its file. An editor
/// replaces its buffer with the output.
#[test]
fn stdin_of_a_skipped_file_is_printed_as_it_is() {
    const CODE: &str = "reindex   index my_index;\n";
    for configuration in [
        r#""files": { "ignore": ["a.sql"] }"#,
        r#""files": { "include": ["b.sql"] }"#,
        r#""files": { "maxSize": 5 }"#,
        r#""linter": { "enabled": false }, "format": { "enabled": false }"#,
        r#""linter": { "ignore": ["a.sql"] }, "format": { "ignore": ["a.sql"] }"#,
    ] {
        let configuration =
            format!(r#"{{ "db": {{ "disableConnection": true }}, {configuration} }}"#);
        let root = write_tree(&[("postgres-language-server.jsonc", &configuration)]);
        for args in [
            &["check"][..],
            &["check", "--fix"],
            &["check", "--fix", "--unsafe"],
            &["check", "--fix", "--skip-errors"],
            &["format"],
            &["format", "--skip-errors"],
        ] {
            let output = cargo_bin_cmd!("postgres-language-server")
                .current_dir(root.path())
                .args(args)
                .args(["--log-level", "none", "--stdin-file-path", "a.sql"])
                .write_stdin(CODE)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(stdout, CODE, "{args:?} with {configuration}: {output:?}");
        }
    }
}

/// The traversal skips the folders of version control, dependencies and build output, like the
/// search for nested configuration files: `target` too.
#[test]
fn check_skips_build_output_and_dependencies() {
    let root = write_tree(&[
        (
            "postgres-language-server.jsonc",
            r#"{ "db": { "disableConnection": true } }"#,
        ),
        ("a.sql", "select 1;\n"),
        ("target/b.sql", "alter table users drop column name;\n"),
        (
            "node_modules/c.sql",
            "alter table users drop column name;\n",
        ),
    ]);

    let (success, output) = check_in(root.path(), &["--reporter", "github"], &[]);
    assert!(success, "{output}");
    assert!(!output.contains("banDropColumn"), "{output}");
}

/// With `--disable-db`, `check` type-checks against the schema file of `--schema-file`, relative
/// to the working directory, or of `db.schemaFile`, relative to the configuration file.
#[cfg(target_os = "linux")]
#[pgls_test_utils::db_test]
async fn check_type_checks_against_a_schema_file_without_a_database(test_db: PgPool) {
    sqlx::query("create table items (id int, name text)")
        .execute(&test_db)
        .await
        .unwrap();
    let root = write_tree(&[
        ("sql/a.sql", "select nmae from items;\nselect length(1);\n"),
        (
            "sql/postgres-language-server.jsonc",
            r#"{ "db": { "schemaFile": "../schema.json" } }"#,
        ),
    ]);
    let output = cargo_bin_cmd!("postgres-language-server")
        .args(["schema-export", "--connection-string"])
        .arg(get_database_url(&test_db))
        .arg("--output")
        .arg(root.path().join("schema.json"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let checks: [(&Path, &[&str]); 2] = [
        (
            root.path(),
            &["--disable-db", "--schema-file", "schema.json", "sql/a.sql"],
        ),
        (&root.path().join("sql"), &["--disable-db", "a.sql"]),
    ];
    for (cwd, args) in checks {
        let (success, output) = check_in(cwd, args, &[]);
        assert!(!success, "{output}");
        assert!(output.contains("lint/unknownColumn"), "{output}");
        assert!(output.contains("lint/functionArgumentMismatch"), "{output}");
        assert!(!output.contains("database/connection"), "{output}");
    }
}

/// A schema file that is missing or was exported before 0.27 fails `check` with an error that
/// says why. `dblint` needs a database connection, which a schema file doesn't replace.
#[cfg(target_os = "linux")]
#[test]
fn a_schema_file_that_cannot_be_loaded_fails_check() {
    let root = write_tree(&[
        ("a.sql", "select 1;\n"),
        ("old.json", r#"{ "schemas": [] }"#),
        ("empty.json", r#"{ "typing_metadata": true }"#),
    ]);
    for (schema_file, reason) in [
        ("missing.json", "os error 2"),
        ("old.json", "exported by a version before 0.27"),
    ] {
        let (success, output) = check_in(
            root.path(),
            &["--disable-db", "--schema-file", schema_file, "a.sql"],
            &[],
        );
        assert!(!success, "{output}");
        assert!(output.contains("db.schemaFile"), "{output}");
        assert!(output.contains(reason), "{output}");
    }

    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(root.path())
        .args([
            "dblint",
            "--log-level",
            "none",
            "--disable-db",
            "--schema-file",
            "empty.json",
        ])
        .output()
        .unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.contains("needs a database connection"), "{output}");
}

/// Git quotes these names, like `"\303\244.sql"`, unless it separates them with NUL.
#[test]
fn check_staged_and_changed_find_files_with_special_names() {
    let repo = git_repo(&[("a.sql", "select 1;\n")]);
    std::fs::write(repo.path().join("ä b.sql"), "drop table t;\n").unwrap();
    git(repo.path(), &["add", "."]);
    let args = ["--disable-db", "--reporter", "github"];

    let (_, output) = check_in(repo.path(), &[&["--staged"], &args[..]].concat(), &[]);
    assert!(output.contains("banDropTable,file=ä b.sql,"), "{output}");

    git(repo.path(), &["commit", "--quiet", "-m", "add"]);
    let changed = ["--changed", "--since", "HEAD~1"];
    let (_, output) = check_in(repo.path(), &[&changed, &args[..]].concat(), &[]);
    assert!(output.contains("banDropTable,file=ä b.sql,"), "{output}");
}

/// Its settings would otherwise be ignored without a word.
#[test]
fn check_fails_with_an_unreadable_configuration_file() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("postgres-language-server.jsonc"),
        b"// \xe4\n{ \"linter\": { \"enabled\": false } }",
    )
    .unwrap();
    std::fs::write(directory.path().join("a.sql"), "drop table t;\n").unwrap();

    let (success, output) = check_in(directory.path(), &["--disable-db", "a.sql"], &[]);
    assert!(!success, "{output}");
    assert!(
        output.contains("postgres-language-server.jsonc"),
        "{output}"
    );
    assert!(!output.contains("banDropTable"), "{output}");
}

/// Git reads it in any encoding.
#[test]
fn check_keeps_the_configuration_next_to_an_unreadable_ignore_file() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("postgres-language-server.jsonc"),
        r#"{
            "vcs": { "enabled": true, "clientKind": "git", "useIgnoreFile": true },
            "linter": { "enabled": false }
        }"#,
    )
    .unwrap();
    std::fs::write(directory.path().join(".gitignore"), b"# \xe4\nb.sql\n").unwrap();
    std::fs::write(directory.path().join("a.sql"), "drop table t;\n").unwrap();

    let (success, output) = check_in(directory.path(), &["--disable-db", "a.sql"], &[]);
    assert!(success, "{output}");
    assert!(!output.contains("banDropTable"), "{output}");
}

#[test]
fn check_finds_the_extended_file_of_a_configuration_two_folders_up() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("w").join("x");
    let shared = root.path().join("shared");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(
        shared.join("cfg.jsonc"),
        r#"{ "extends": ["./base.jsonc"] }"#,
    )
    .unwrap();
    std::fs::write(
        shared.join("base.jsonc"),
        r#"{ "linter": { "enabled": false } }"#,
    )
    .unwrap();
    std::fs::write(work.join("a.sql"), "drop table t;\n").unwrap();

    let args = [
        "--disable-db",
        "--config-path",
        "../../shared/cfg.jsonc",
        "a.sql",
    ];
    let (success, output) = check_in(&work, &args, &[]);
    assert!(success, "{output}");
    assert!(!output.contains("banDropTable"), "{output}");
}

#[test]
fn check_since_needs_changed() {
    let directory = tempfile::tempdir().unwrap();
    let (success, output) = check_in(directory.path(), &["--since", "main"], &[]);
    assert!(!success, "{output}");
    assert!(
        output.contains("The argument --since needs --changed"),
        "{output}"
    );
}

/// The log folder may not exist yet, nor its parent.
#[test]
fn clean_succeeds_without_logs() {
    let directory = tempfile::tempdir().unwrap();
    let logs = directory.path().join("cache").join("logs");
    for _ in 0..2 {
        cargo_bin_cmd!("postgres-language-server")
            .arg("--clean")
            .env("PGLS_LOG_PATH", &logs)
            .assert()
            .success();
        assert!(logs.is_dir());
        std::fs::write(logs.join("server.log"), "").unwrap();
    }
}

#[test]
fn help_shows_the_default_connection_timeout() {
    let output = cargo_bin_cmd!("postgres-language-server")
        .args(["check", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("[default: 10]") && !help.contains("Some("),
        "{help}"
    );
}
