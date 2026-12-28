#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use assert_cmd::cargo_bin_cmd;
use insta::assert_snapshot;
use std::path::Path;
use std::process::ExitStatus;

const CONFIG_PATH: &str = "tests/fixtures/postgres-language-server.jsonc";
const FORMATTED_PATH: &str = "tests/fixtures/format/formatted.sql";
const UNFORMATTED_PATH: &str = "tests/fixtures/format/unformatted.sql";
const BLANK_LINES_PATH: &str = "tests/fixtures/format/blank_lines.sql";
const THREE_UNFORMATTED_PATH: &str = "tests/fixtures/format/three_unformatted.sql";
const REST_LEFT_AS_WRITTEN_PATH: &str = "tests/fixtures/format/rest_left_as_written.sql";
const PLPGSQL_LEFT_AS_WRITTEN_PATH: &str = "tests/fixtures/format/plpgsql_left_as_written.sql";

#[test]
fn format_values_rows_from_cli_options() {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    cmd.args([
        "format",
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
        "--stdin-file-path",
        "virtual.sql",
        "--values-row-layout",
        "expanded",
        "--comma-style",
        "leading",
    ])
    .write_stdin("VALUES (1, 'one'), (2, 'two');")
    .assert()
    .success()
    .stdout("values\n  (1, 'one')\n  , (2, 'two');");
}

#[test]
fn format_reads_templates_with_the_template_syntax_argument() {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    cmd.args([
        "format",
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
        "--stdin-file-path",
        "virtual.sql",
        "--template-syntax",
        "go-printf",
    ])
    .write_stdin("select   *  from %s.users where id = %d and n %% 2 = 0;")
    .assert()
    .success()
    .stdout("select * from %s.users where id = %d and n %% 2 = 0;");
}

fn format_stdin_with_option(option: &str, value: &str) -> assert_cmd::assert::Assert {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    cmd.args([
        "format",
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
        "--stdin-file-path",
        "virtual.sql",
        option,
        value,
    ])
    .write_stdin("select 1;")
    .assert()
}

#[test]
fn format_option_errors_list_the_valid_values() {
    let output = format_stdin_with_option("--clause-body-style", "foo")
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("expected 'break' or 'compact'"), "{stderr}");

    // The values-row layout shares its values with the layout, and the error doesn't name either.
    let output = format_stdin_with_option("--values-row-layout", "foo")
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("expected 'fit' or 'expanded'"), "{stderr}");
    assert!(!stderr.contains("Layout"), "{stderr}");
}

/// Input that can't be read, like text that isn't UTF-8, fails with the read error, not as if
/// nothing was piped.
#[test]
fn format_reports_a_stdin_read_error() {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    let output = cmd
        .args([
            "format",
            "--config-path",
            CONFIG_PATH,
            "--log-level",
            "none",
            "--stdin-file-path",
            "virtual.sql",
        ])
        .write_stdin(b"select '\xff';".as_slice())
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("valid UTF-8"), "{stderr}");
    assert!(!stderr.contains("stdin"), "{stderr}");
}

#[test]
fn format_rejects_a_zero_line_width_or_indent_size() {
    for option in ["--line-width", "--indent-size"] {
        format_stdin_with_option(option, "0").failure();
        format_stdin_with_option(option, "1").success();
    }
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_stdin_snapshot() {
    assert_snapshot!(run_format_stdin(
        &["--stdin-file-path", "virtual.sql"],
        "SELECT a,b FROM t;\n\n-- keep me\nselect 1\n"
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_stdin_with_syntax_error_snapshot() {
    assert_snapshot!(run_format_stdin(
        &["--stdin-file-path", "virtual.sql"],
        "SELECT a,b FROM t;\nselect from where;\n"
    ));
}

/// The code goes to stdout byte for byte, also control characters and joined emojis.
#[test]
fn format_and_check_stdin_keep_every_byte() {
    let content =
        "copy t from stdin;\na\u{1}\u{1b}[1m\tb\r\n\n\n\n\u{200d}\u{1f468}\u{200d}\u{1f469}\n\\.\n";
    for command in ["format", "check"] {
        cargo_bin_cmd!("postgres-language-server")
            .args([
                command,
                "--config-path",
                CONFIG_PATH,
                "--log-level",
                "none",
                "--stdin-file-path",
                "virtual.sql",
            ])
            .write_stdin(content)
            .assert()
            .stdout(content);
    }
}

/// `format --write` leaves a file over `files.maxSize` as it is and says so, like `check`.
#[test]
fn format_write_keeps_a_file_over_the_size_limit() {
    let content = "insert into t values ('a\n\n\n\nb');\n";
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("postgres-language-server.jsonc");
    std::fs::write(&config, r#"{ "files": { "maxSize": 10 } }"#).unwrap();
    let path = dir.path().join("large.sql");
    std::fs::write(&path, content).unwrap();

    let output = cargo_bin_cmd!("postgres-language-server")
        .args(["format", "--log-level", "none", "--write", "--config-path"])
        .args([&config, &path])
        .output()
        .expect("failed to run CLI");

    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    assert!(output.status.success(), "{report}");
    assert!(
        report.contains("exceeds the configured maximum"),
        "{report}"
    );
}

/// A formatted file with a syntax error comes back as written, with a diagnostic.
#[test]
fn format_write_keeps_unchanged_file() {
    let content = "select a, b from t;\nselect from where;\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("formatted.sql");
    std::fs::write(&path, content).unwrap();

    let output = cargo_bin_cmd!("postgres-language-server")
        .args([
            "format",
            "--config-path",
            CONFIG_PATH,
            "--log-level",
            "none",
            "--write",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run CLI");

    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        content.as_bytes(),
        "{report}"
    );
    assert!(report.contains("No fixes applied"), "{report}");
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_stdin_rejects_paths_snapshot() {
    assert_snapshot!(run_format_stdin(
        &["--stdin-file-path", "virtual.sql", UNFORMATTED_PATH],
        "select 1;\n"
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_stdin_rejects_write_snapshot() {
    assert_snapshot!(run_format_stdin(
        &["--stdin-file-path", "virtual.sql", "--write"],
        "select 1;\n"
    ));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_reports_unformatted_files_snapshot() {
    assert_snapshot!(run_format(&[FORMATTED_PATH, UNFORMATTED_PATH]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_succeeds_on_formatted_files_snapshot() {
    assert_snapshot!(run_format(&[FORMATTED_PATH]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_reports_extra_blank_lines_snapshot() {
    assert_snapshot!(run_format(&[BLANK_LINES_PATH]));
}

/// Like `check`, `format` prints at most `--max-diagnostics` diffs and says how many it didn't
/// print; the summary and the exit code count all of them.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_prints_at_most_max_diagnostics_diffs_snapshot() {
    assert_snapshot!(run_format(&[
        THREE_UNFORMATTED_PATH,
        "--max-diagnostics",
        "1"
    ]));
}

/// `--max-diagnostics=none` prints every diff.
#[test]
fn format_without_write_prints_every_diff_with_max_diagnostics_none() {
    let output = run_format(&[THREE_UNFORMATTED_PATH, "--max-diagnostics=none"]);
    assert_eq!(output.matches("could be formatted").count(), 3, "{output}");
    assert!(output.contains("Found 3 errors."), "{output}");
    assert!(!output.contains("not shown"), "{output}");
}

/// The default limit of 20 diffs applies to `format` too.
#[test]
fn format_without_write_prints_20_diffs_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let content = "SELECT a,b FROM t;\n".repeat(25);
    std::fs::write(dir.path().join("many.sql"), content).unwrap();
    let output = run_format(&[dir.path().to_str().unwrap()]);
    assert_eq!(output.matches("could be formatted").count(), 20, "{output}");
    assert!(output.contains("Found 25 errors."), "{output}");
    assert!(output.contains("5 diagnostics not shown."), "{output}");
}

/// The summary counts the information diagnostics that aren't printed too.
#[test]
fn format_counts_the_infos_that_are_not_printed() {
    let output = run_format(&[
        PLPGSQL_LEFT_AS_WRITTEN_PATH,
        UNFORMATTED_PATH,
        "--max-diagnostics",
        "0",
    ]);
    assert!(output.contains("Found 1 error."), "{output}");
    assert!(output.contains("Found 1 info."), "{output}");
}

/// A PL/pgSQL body that the formatter leaves as written is reported with an information, which
/// doesn't fail the check.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_says_why_a_plpgsql_body_is_left_as_written_snapshot() {
    assert_snapshot!(run_format(&[PLPGSQL_LEFT_AS_WRITTEN_PATH]));
}

/// A statement that is nested too deeply to be read stays as written, with an information that
/// says why. The others are formatted, and the run succeeds, also with `--skip-errors`.
#[test]
fn format_leaves_deeply_nested_statements_as_written() {
    let deep = format!("SELECT  a{};\n", " || a".repeat(60));
    for (args, content, expected) in [
        (
            &["--write"][..],
            format!("{deep}SELECT  1;\n"),
            format!("{deep}select 1;\n"),
        ),
        (
            &["--write", "--skip-errors"],
            format!("{deep}SELECT  1;\n"),
            format!("{deep}select 1;\n"),
        ),
        (&[], deep.clone(), deep.clone()),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep.sql");
        std::fs::write(&path, content).unwrap();
        let output = cargo_bin_cmd!("postgres-language-server")
            .args([
                "format",
                "--config-path",
                CONFIG_PATH,
                "--log-level",
                "none",
            ])
            .args(args)
            .arg(&path)
            .output()
            .expect("failed to run CLI");
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{args:?}: {report}");
        assert!(report.contains("nested too deeply"), "{args:?}: {report}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            expected,
            "{report}"
        );
    }
}

/// With `--skip-errors`, a file with a syntax error is left as it is, and doesn't fail the run.
/// An information, so the exit code is that of a formatted file.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_without_write_says_why_the_rest_of_a_file_is_left_as_written_snapshot() {
    assert_snapshot!(run_format(&[REST_LEFT_AS_WRITTEN_PATH]));
}

#[test]
fn format_write_skip_errors_leaves_files_with_syntax_errors() {
    let content = "SELECT a,b FROM t;\nselect from where;\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.sql");
    std::fs::write(&path, content).unwrap();

    let output = cargo_bin_cmd!("postgres-language-server")
        .args([
            "format",
            "--config-path",
            CONFIG_PATH,
            "--log-level",
            "none",
            "--write",
            "--skip-errors",
            path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run CLI");

    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{report}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        content.as_bytes(),
        "{report}"
    );
    assert!(
        report.contains("Skipped file with syntax errors"),
        "{report}"
    );
}

fn run_format(args: &[&str]) -> String {
    run_format_with(args, None)
}

fn run_format_stdin(args: &[&str], stdin: &str) -> String {
    run_format_with(args, Some(stdin))
}

fn run_format_with(args: &[&str], stdin: Option<&str>) -> String {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    if let Some(input) = stdin {
        cmd.write_stdin(input);
    }

    let mut full_args = vec![
        "format",
        "--config-path",
        CONFIG_PATH,
        "--log-level",
        "none",
    ];
    full_args.extend_from_slice(args);
    let output = cmd.args(full_args).output().expect("failed to run CLI");

    normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

/// Replaces the duration in the summary line (e.g. `Processed 1 file in 3.2ms.`).
fn normalize_durations(input: &str) -> String {
    input
        .lines()
        .map(|line| {
            let Some(start) = line.find(" in ").filter(|_| line.starts_with("Processed ")) else {
                return line.to_string();
            };
            // The duration ends at the first period that is not a decimal point.
            let rest = &line[start + 4..];
            let end = rest
                .char_indices()
                .find(|&(i, c)| {
                    c == '.' && !rest[i + 1..].starts_with(|c: char| c.is_ascii_digit())
                })
                .map_or(rest.len(), |(i, _)| i);
            format!("{} in <duration>{}", &line[..start], &rest[end..])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_output(status: ExitStatus, stdout: &str, stderr: &str) -> String {
    let status_label = if status.success() {
        "success"
    } else {
        "failure"
    };
    format!(
        "status: {status_label}\nstdout:\n{}\nstderr:\n{}\n",
        normalize_durations(stdout).trim_end(),
        stderr.trim_end()
    )
}

/// Commits a configuration and an unformatted file to a new git repository below a new
/// temporary directory.
fn git_repo() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("postgres-language-server.jsonc"),
        r#"{ "db": { "disableConnection": true } }"#,
    )
    .unwrap();
    std::fs::write(root.path().join("a.sql"), "SELECT a,b FROM t;\n").unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["add", "--all"],
        &["commit", "--quiet", "--no-verify", "--message", "init"],
    ] {
        let status = std::process::Command::new("git")
            .current_dir(root.path())
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .expect("failed to run git");
        assert!(status.success(), "git {args:?} failed");
    }
    root
}

fn run_format_in(cwd: &Path, args: &[&str]) -> String {
    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(cwd)
        .args(["format", "--log-level", "none"])
        .args(args)
        .output()
        .expect("failed to run CLI");

    normalize_output(
        output.status,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

/// With nothing staged there is nothing to format, which is not an error: a pre-commit hook runs
/// on every commit.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_staged_without_staged_files_snapshot() {
    let repo = git_repo();
    assert_snapshot!(run_format_in(repo.path(), &["--staged"]));
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_changed_without_changed_files_snapshot() {
    let repo = git_repo();
    assert_snapshot!(run_format_in(
        repo.path(),
        &["--changed", "--since", "HEAD"]
    ));
}

/// The reports for CI list an unformatted file too, although it has no position.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn format_ci_reporters_list_unformatted_files_snapshot() {
    let directory = tempfile::tempdir().expect("Failed to create a directory");
    std::fs::write(directory.path().join("f.sql"), "SELECT a,b FROM t;\n")
        .expect("Failed to write the file");
    let outputs = ["gitlab", "junit"]
        .map(|reporter| run_format_in(directory.path(), &["--reporter", reporter, "f.sql"]));
    assert_snapshot!(normalize_junit_time(&outputs.join("\n")));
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
