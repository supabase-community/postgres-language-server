#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use assert_cmd::cargo_bin_cmd;
use insta::assert_snapshot;
use sqlx::PgPool;
use std::process::ExitStatus;

/// Get database URL from the pool's connect options
/// Uses the known docker-compose credentials (postgres:postgres)
fn get_database_url(pool: &PgPool) -> String {
    let opts = pool.connect_options();
    format!(
        "postgres://postgres:postgres@{}:{}/{}",
        opts.get_host(),
        opts.get_port(),
        opts.get_database().unwrap_or("postgres")
    )
}

#[pgls_test_utils::db_test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
async fn dblint_empty_database_snapshot(test_db: PgPool) {
    let url = get_database_url(&test_db);
    let output = run_dblint(&url, &[]);
    assert_snapshot!(output);
}

#[pgls_test_utils::db_test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
async fn dblint_error_on_warnings_empty_database_snapshot(test_db: PgPool) {
    let url = get_database_url(&test_db);
    let output = run_dblint(&url, &["--error-on-warnings"]);
    assert_snapshot!(output);
}

#[pgls_test_utils::db_test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
async fn dblint_detects_issues_snapshot(test_db: PgPool) {
    // Setup: create table without primary key (triggers noPrimaryKey rule)
    sqlx::raw_sql("CREATE TABLE test_no_pk (id int, name text)")
        .execute(&test_db)
        .await
        .expect("Failed to create test table");

    let url = get_database_url(&test_db);
    let output = run_dblint(&url, &[]);
    assert_snapshot!(output);
}

#[pgls_test_utils::db_test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
async fn dblint_error_on_warnings_detects_issues_snapshot(test_db: PgPool) {
    // Setup: create duplicate non-unique indexes (triggers duplicateIndex warning)
    sqlx::raw_sql(
        "CREATE TABLE test_duplicate_idx (id int primary key, email text);
         CREATE INDEX idx_duplicate_a ON test_duplicate_idx (email);
         CREATE INDEX idx_duplicate_b ON test_duplicate_idx (email);",
    )
    .execute(&test_db)
    .await
    .expect("Failed to create test schema");

    let url = get_database_url(&test_db);
    let output = run_dblint(&url, &["--error-on-warnings"]);
    assert_snapshot!(output);
}

/// The findings have no file, and the reports for CI list them anyway.
#[pgls_test_utils::db_test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
async fn dblint_ci_reporters_list_findings_snapshot(test_db: PgPool) {
    sqlx::raw_sql("CREATE TABLE no_pk_a (id int); CREATE TABLE no_pk_b (id int);")
        .execute(&test_db)
        .await
        .expect("Failed to create test tables");

    let url = get_database_url(&test_db);
    let outputs = ["gitlab", "junit"].map(|reporter| run_dblint(&url, &["--reporter", reporter]));
    assert_snapshot!(normalize_junit_time(&outputs.join("\n")));
}

/// Without a configuration file, so without a `pglinter` section, `dblint` runs splinter but not
/// pglinter. The database doesn't have the pglinter extension, so pglinter would report
/// `pglinter/extensionNotInstalled`.
#[pgls_test_utils::db_test]
async fn dblint_without_pglinter_configuration_skips_pglinter(test_db: PgPool) {
    sqlx::raw_sql(
        "DROP EXTENSION IF EXISTS pglinter;
         CREATE TABLE test_no_pk (id int, name text);",
    )
    .execute(&test_db)
    .await
    .expect("Failed to set up the database");
    // Outside the repository, which has a configuration file.
    let directory = tempfile::tempdir().expect("Failed to create a directory");

    let url = get_database_url(&test_db);
    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(directory.path())
        .args(["dblint", "--connection-string", &url, CONN_TIMEOUT])
        .args(["--log-level", "none"])
        .output()
        .expect("failed to run CLI");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        output.contains("splinter/performance/noPrimaryKey"),
        "{output}"
    );
    assert!(!output.contains("pglinter"), "{output}");
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn dblint_no_database_snapshot() {
    // Test that dblint completes gracefully when no database is configured
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let output = cmd
        .args(["dblint", "--disable-db", "--log-level", "none"])
        .output()
        .expect("failed to run CLI");

    let normalized = normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    );
    assert_snapshot!(normalized);
}

/// How long the CLI waits for a connection. The default of 10 seconds is too short on a loaded
/// machine.
const CONN_TIMEOUT: &str = "--conn-timeout-secs=120";

fn run_dblint(url: &str, args: &[&str]) -> String {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let mut full_args = vec!["dblint", "--connection-string", url, CONN_TIMEOUT];
    full_args.extend_from_slice(&["--log-level", "none"]);
    full_args.extend_from_slice(args);

    let output = cmd.args(full_args).output().expect("failed to run CLI");

    normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

fn normalize_output(status: ExitStatus, stdout: &str, stderr: &str) -> String {
    let normalized_stdout = normalize_durations(stdout);
    let status_label = if status.success() {
        "success"
    } else {
        "failure"
    };
    format!(
        "status: {status_label}\nstdout:\n{}\nstderr:\n{}\n",
        normalized_stdout.trim_end(),
        stderr.trim_end()
    )
}

fn normalize_durations(input: &str) -> String {
    let mut content = input.to_owned();

    let mut search_start = 0;
    while let Some(relative) = content[search_start..].find(" in ") {
        let start = search_start + relative + 4;
        if let Some(end_rel) = content[start..].find('.') {
            let end = start + end_rel;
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

    content
}

/// Replaces the `time` attribute of the JUnit reports.
fn normalize_junit_time(output: &str) -> String {
    let mut parts = output.split(" time=\"");
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |result, part| {
        let rest = part.split_once('"').map_or(part, |(_, rest)| rest);
        format!("{result} time=\"<duration>\"{rest}")
    })
}
