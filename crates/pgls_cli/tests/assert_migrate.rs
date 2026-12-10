#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use assert_cmd::cargo_bin_cmd;
use insta::assert_snapshot;
use std::fs;
use std::path::Path;

/// A project from before 1.0: the old configuration name and settings, a nested configuration
/// file, suppression comments in the removed forms, and a folder the configuration ignores.
const PROJECT: &[(&str, &str)] = &[
    (
        "postgrestools.jsonc",
        r#"{
  "$schema": "./node_modules/@postgrestools/postgrestools/schema.json",
  "files": { "ignore": ["ignored/**"] },
  "typecheck": {
    "searchPath": ["app"]
  },
  "linter": {
    "rules": {
      // Dropping columns is fine here.
      "safety": { "banDropColumn": "off" }
    }
  }
}
"#,
    ),
    (
        "migrations/0001_init.sql",
        "-- pgt-ignore-all lint/safety\n\
         alter table t drop column c;\n\
         create function f() returns void as $$\n\
         begin\n  \
           -- pgls-ignore plpgsql_check\n  \
           perform 1;\n\
         end;\n\
         $$ language plpgsql;\n",
    ),
    ("ignored/old.sql", "-- pgt-ignore lint\nselect 1;\n"),
    (
        "nested/postgrestools.jsonc",
        "{\n  // The tool of the nested migrations.\n  \"migrations\": { \"sectionMarkers\": \"dbmate\" }\n}\n",
    ),
    (
        "nested/0002.sql",
        "-- migrate:up\n-- pgt-ignore lint/safety/preferBigintOverInt: legacy table\ncreate table u (id int);\n",
    ),
];

fn write_project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    root
}

/// Runs `migrate` in `cwd`. Returns whether it succeeded and its output, with `cwd` replaced by
/// `<project>`.
fn migrate_in(cwd: &Path, args: &[&str]) -> (bool, String) {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    for var in ["DATABASE_URL", "PGT_LOG_LEVEL", "PGT_CONFIG_PATH"] {
        cmd.env_remove(var);
    }
    let output = cmd
        .current_dir(cwd)
        .args(["migrate", "--log-level", "none", "--colors", "off"])
        .args(args)
        .output()
        .expect("failed to run CLI");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let cwd = cwd.canonicalize().unwrap();
    let text = text
        .replace(&cwd.display().to_string(), "<project>")
        .replace(
            &cwd.display().to_string().replace("/private", ""),
            "<project>",
        );
    (
        output.status.success(),
        redact_rules(&redact_durations(&text)),
    )
}

/// `text` with the rule after each diagnostic's path cut to three characters, since its width
/// depends on the length of the path before it was replaced.
fn redact_rules(text: &str) -> String {
    text.lines()
        .map(|line| match line.find(" ━") {
            Some(index) if line.ends_with('━') => format!("{} ━━━", &line[..index]),
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn redact_durations(text: &str) -> String {
    text.lines()
        .map(|line| match line.find(" in ") {
            Some(index) if line.ends_with("s.") || line.ends_with("ms.") => {
                format!("{} in <duration>.", &line[..index])
            }
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `output` with its diagnostics sorted, since the files are processed in parallel.
fn sort_diagnostics(output: &str) -> String {
    let mut blocks = vec![String::new()];
    for line in output.lines() {
        if line.contains(" ━━━") {
            blocks.push(String::new());
        }
        let block = blocks.last_mut().unwrap();
        block.push_str(line);
        block.push('\n');
    }
    blocks[1..].sort();
    blocks.concat()
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn migrate_prints_the_changes_without_write() {
    let root = write_project(PROJECT);
    let (success, output) = migrate_in(root.path(), &[]);
    assert!(!success, "{output}");
    assert_snapshot!(sort_diagnostics(&output));
    for (path, content) in PROJECT {
        assert_eq!(&read(root.path(), path), content, "{path} changed");
    }
}

#[test]
fn migrate_writes_the_changes_once() {
    let root = write_project(PROJECT);
    let (success, output) = migrate_in(root.path(), &["--write"]);
    assert!(success, "{output}");

    assert!(!root.path().join("postgrestools.jsonc").exists());
    assert!(!root.path().join("nested/postgrestools.jsonc").exists());
    let files = [
        "postgres-language-server.jsonc",
        "nested/postgres-language-server.jsonc",
        "migrations/0001_init.sql",
        "nested/0002.sql",
    ]
    .map(|path| format!("=== {path}\n{}", read(root.path(), path)))
    .join("\n");
    assert_snapshot!(files);
    // The configuration ignores it.
    assert_eq!(read(root.path(), "ignored/old.sql"), PROJECT[2].1);

    let (success, output) = migrate_in(root.path(), &[]);
    assert!(success, "{output}");
    assert!(!output.contains("could be"), "{output}");

    // The migrated project loads.
    let check = cargo_bin_cmd!("postgres-language-server")
        .current_dir(root.path())
        .args([
            "check",
            "--log-level",
            "none",
            "--disable-db",
            "--no-errors-on-unmatched",
            "nested/0002.sql",
        ])
        .output()
        .unwrap();
    let check_output = String::from_utf8_lossy(&check.stdout);
    assert!(!check_output.contains("removed in 1.0"), "{check_output}");
}

/// With both names in one folder, only the current one applies, so the other one is reported and
/// left alone.
#[test]
fn migrate_reports_both_names_in_one_folder() {
    let old = "{ \"linter\": { \"enabled\": false } }\n";
    let current = "{ \"linter\": { \"enabled\": true } }\n";
    let root = write_project(&[
        ("postgrestools.jsonc", old),
        ("postgres-language-server.jsonc", current),
        ("a.sql", "select 1;\n"),
    ]);
    let (success, output) = migrate_in(root.path(), &["--write"]);
    assert!(success, "{output}");
    assert!(
        output.contains(
            "Both `postgrestools.jsonc` and `postgres-language-server.jsonc` are in this folder"
        ),
        "{output}"
    );
    assert_eq!(read(root.path(), "postgrestools.jsonc"), old);
    assert_eq!(read(root.path(), "postgres-language-server.jsonc"), current);
}

/// The variables under their names from before 1.0 are reported, not an error that stops it.
#[test]
fn migrate_reports_removed_environment_variables() {
    let root = write_project(&[("a.sql", "select 1;\n")]);
    let output = cargo_bin_cmd!("postgres-language-server")
        .current_dir(root.path())
        .env("PGT_LOG_LEVEL", "info")
        .args(["migrate", "--log-level", "none"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert!(
        text.contains(
            "The environment variable PGT_LOG_LEVEL was removed in 1.0. Set PGLS_LOG_LEVEL instead."
        ),
        "{text}"
    );
}
