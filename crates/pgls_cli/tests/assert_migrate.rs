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
    let user = tempfile::tempdir().unwrap();
    migrate_with_user_configuration(cwd, user.path(), args)
}

/// Runs `migrate` in `cwd`, with `user` as the folder of the user configuration folder, like
/// `~/.config`.
fn migrate_with_user_configuration(cwd: &Path, user: &Path, args: &[&str]) -> (bool, String) {
    let mut cmd = cargo_bin_cmd!("postgres-language-server");
    for var in ["DATABASE_URL", "PGT_LOG_LEVEL", "PGT_CONFIG_PATH"] {
        cmd.env_remove(var);
    }
    let output = cmd
        .current_dir(cwd)
        .env("HOME", user)
        .env("XDG_CONFIG_HOME", user)
        .args(["migrate", "--log-level", "none", "--colors", "off"])
        .args(args)
        .output()
        .expect("failed to run CLI");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = redact_path(&text, user, "<user>");
    let text = redact_path(&text, cwd, "<project>");
    (
        output.status.success(),
        redact_rules(&redact_durations(&text)),
    )
}

/// `text` with `path` replaced by `name`.
fn redact_path(text: &str, path: &Path, name: &str) -> String {
    let path = path.canonicalize().unwrap().display().to_string();
    text.replace(&path, name)
        .replace(&path.replace("/private", ""), name)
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

/// `text` with the duration in `Processed 1 file in 936µs.` replaced, also when the line goes on.
fn redact_durations(text: &str) -> String {
    text.lines()
        .map(|line| {
            let Some(index) = line.find(" in ") else {
                return line.to_string();
            };
            let rest = &line[index + 4..];
            // The duration may have a decimal point, like `1.5s`.
            let end = rest
                .find(". ")
                .or_else(|| rest.ends_with('.').then(|| rest.len() - 1));
            match end {
                Some(end)
                    if rest[..end].ends_with('s')
                        && rest.starts_with(|c: char| c.is_ascii_digit())
                        && !rest[..end].contains(' ') =>
                {
                    format!("{} in <duration>{}", &line[..index], &rest[end..])
                }
                _ => line.to_string(),
            }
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

/// The configuration files that the project's configuration extends, also transitively, are
/// rewritten in place, under their names.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn migrate_rewrites_the_extended_files_in_the_project() {
    let files: &[(&str, &str)] = &[
        (
            "postgres-language-server.jsonc",
            "{ \"extends\": [\"./shared/base.jsonc\"] }\n",
        ),
        (
            "shared/base.jsonc",
            "{\n  \"extends\": [\"./tool.jsonc\"],\n  \"typecheck\": { \"searchPath\": [\"app\"] }\n}\n",
        ),
        (
            "shared/tool.jsonc",
            "{\n  \"migrations\": { \"sectionMarkers\": \"dbmate\" }\n}\n",
        ),
        ("a.sql", "select 1;\n"),
    ];
    let root = write_project(files);
    let (success, output) = migrate_in(root.path(), &[]);
    assert!(!success, "{output}");
    assert_snapshot!(sort_diagnostics(&output));

    let (success, output) = migrate_in(root.path(), &["--write"]);
    assert!(success, "{output}");
    let written = ["shared/base.jsonc", "shared/tool.jsonc"]
        .map(|path| format!("=== {path}\n{}", read(root.path(), path)))
        .join("\n");
    assert_snapshot!(written);

    let (success, output) = migrate_in(root.path(), &[]);
    assert!(success, "{output}");
    assert!(!output.contains("could be"), "{output}");
}

/// A configuration file outside the project, or in its `node_modules`, may be shared with
/// projects that still use a release before 1.0, so it is reported with its rewrite and not
/// written. The SQL files are still migrated with the rewrite.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "snapshot expectations only validated on unix-like platforms"
)]
fn migrate_reports_the_extended_files_outside_the_project() {
    let shared = "{ \"typecheck\": { \"searchPath\": [\"app\"] } }\n";
    let package = "{ \"migrations\": { \"sectionMarkers\": \"dbmate\" } }\n";
    let root = write_project(&[
        ("shared.jsonc", shared),
        (
            "project/postgres-language-server.jsonc",
            "{ \"extends\": [\"../shared.jsonc\", \"./node_modules/acme/base.jsonc\"] }\n",
        ),
        ("project/node_modules/acme/base.jsonc", package),
        ("project/a.sql", "-- pgt-ignore lint\nselect 1;\n"),
    ]);
    let project = root.path().join("project");
    let (success, output) = migrate_in(&project, &["--write"]);
    assert!(!success, "{output}");
    let output = redact_path(&output, root.path(), "<root>");
    assert_snapshot!(sort_diagnostics(&output));
    assert_eq!(read(root.path(), "shared.jsonc"), shared);
    assert_eq!(read(&project, "node_modules/acme/base.jsonc"), package);
    assert_eq!(read(&project, "a.sql"), "-- pgls-ignore lint\nselect 1;\n");
}

/// The user configuration applies to every project without a configuration file, so it is
/// reported with its rewrite and not written.
#[test]
#[cfg_attr(
    target_os = "windows",
    ignore = "the user configuration folder is %APPDATA% on Windows"
)]
fn migrate_reports_the_user_configuration() {
    let configuration =
        "{\n  \"linter\": { \"rules\": { \"safety\": { \"banDropColumn\": \"off\" } } }\n}\n";
    let user = write_project(&[(
        "postgres-language-server/postgres-language-server.jsonc",
        configuration,
    )]);
    let root = write_project(&[("a.sql", "select 1;\n")]);
    let (success, output) = migrate_with_user_configuration(root.path(), user.path(), &["--write"]);
    assert!(!success, "{output}");
    assert_snapshot!(sort_diagnostics(&output));
    assert_eq!(
        read(
            user.path(),
            "postgres-language-server/postgres-language-server.jsonc"
        ),
        configuration
    );
}

/// A configuration file that `extends` names under the removed name, and that the search finds
/// too, is renamed, so the entry in `extends` has to change first: `migrate` stops before it
/// writes anything.
#[test]
fn migrate_reports_extends_of_a_renamed_file() {
    let root_configuration = "{ \"extends\": [\"./nested/postgrestools.jsonc\"] }\n";
    let root = write_project(&[
        ("postgres-language-server.jsonc", root_configuration),
        (
            "nested/postgrestools.jsonc",
            "{ \"typecheck\": { \"searchPath\": [\"app\"] } }\n",
        ),
        ("a.sql", "-- pgt-ignore lint\nselect 1;\n"),
    ]);
    let (success, output) = migrate_in(root.path(), &["--write"]);
    assert!(!success, "{output}");
    // The project's path is printed as the process sees it, like `C:\Users\RUNNER~1\...` on
    // Windows, so only the part below the project is compared.
    let renamed = Path::new("nested").join("postgrestools.jsonc");
    assert!(
        output.contains(&format!(
            "{}, which `migrate` renames to `postgres-language-server.jsonc`. Change the entry to \
             the new name, and run `migrate` again.",
            renamed.display()
        )),
        "{output}"
    );
    assert!(output.contains("`extends` names "), "{output}");
    assert!(root.path().join("nested/postgrestools.jsonc").exists());
    assert_eq!(
        read(root.path(), "a.sql"),
        "-- pgt-ignore lint\nselect 1;\n"
    );
}
