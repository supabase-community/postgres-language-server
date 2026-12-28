use std::path::Path;
use std::sync::Arc;

use pgls_fs::{FileSystem, FindFiles, OsFileSystem, SkipDirectory};

/// Creates `files` below a new temporary directory.
fn tree(files: &[&str]) -> std::io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    for file in files {
        let path = root.path().join(file);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, "{}")?;
    }
    Ok(root)
}

/// The files the search finds, relative to `root`, and whether it stopped at a limit.
fn find(root: &Path, search: FindFiles) -> (Vec<String>, bool) {
    let found = OsFileSystem::new(root.to_path_buf()).find_files(root, &search);
    let mut files: Vec<_> = found
        .files
        .iter()
        .map(|file| {
            // Every file the search finds is below `root`.
            file.strip_prefix(root)
                .unwrap_or(file)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    files.sort();
    (files, found.truncated)
}

const CONFIG: &[&str] = &["postgres-language-server.jsonc"];

#[test]
fn skips_hidden_vendored_and_ignored_folders() {
    let root = tree(&[
        "postgres-language-server.jsonc",
        "db1/postgres-language-server.jsonc",
        ".hidden/postgres-language-server.jsonc",
        "node_modules/pkg/postgres-language-server.jsonc",
        "target/postgres-language-server.jsonc",
        "build/postgres-language-server.jsonc",
        "db1/other.jsonc",
    ])
    .unwrap();
    std::fs::write(root.path().join(".gitignore"), "build/\n").unwrap();

    let (files, truncated) = find(root.path(), FindFiles::new(CONFIG));
    assert_eq!(
        files,
        [
            "db1/postgres-language-server.jsonc",
            "postgres-language-server.jsonc"
        ]
    );
    assert!(!truncated);
}

/// Without `vcs_ignore_files`, `.gitignore` files don't apply, but `.ignore` files still do.
#[test]
fn honours_gitignore_files_only_if_asked() {
    let root = tree(&[
        "build/postgres-language-server.jsonc",
        "vendor/postgres-language-server.jsonc",
    ])
    .unwrap();
    std::fs::write(root.path().join(".gitignore"), "build/\n").unwrap();
    std::fs::write(root.path().join(".ignore"), "vendor/\n").unwrap();

    let (files, _) = find(
        root.path(),
        FindFiles {
            vcs_ignore_files: false,
            ..FindFiles::new(CONFIG)
        },
    );
    assert_eq!(files, ["build/postgres-language-server.jsonc"]);
}

/// A skipped directory is not searched, unless a directory between the root and it has one of the
/// files: the file there decides what applies below it.
#[test]
fn skips_directories_up_to_the_first_file() {
    let root = tree(&[
        "legacy/app/postgres-language-server.jsonc",
        "db1/postgres-language-server.jsonc",
        "db1/legacy/postgres-language-server.jsonc",
    ])
    .unwrap();
    let skip_directory: SkipDirectory = Arc::new(|directory: &Path| directory.ends_with("legacy"));

    let (files, _) = find(
        root.path(),
        FindFiles {
            skip_directory: Some(skip_directory),
            ..FindFiles::new(CONFIG)
        },
    );
    assert_eq!(
        files,
        [
            "db1/legacy/postgres-language-server.jsonc",
            "db1/postgres-language-server.jsonc"
        ]
    );
}

#[test]
fn stops_at_the_limits() {
    let root = tree(&[
        "a/postgres-language-server.jsonc",
        "a/b/postgres-language-server.jsonc",
        "a/b/c/postgres-language-server.jsonc",
    ])
    .unwrap();

    let (files, truncated) = find(
        root.path(),
        FindFiles {
            max_depth: 2,
            ..FindFiles::new(CONFIG)
        },
    );
    assert_eq!(
        files,
        [
            "a/b/postgres-language-server.jsonc",
            "a/postgres-language-server.jsonc"
        ]
    );
    assert!(truncated);

    let (files, truncated) = find(
        root.path(),
        FindFiles {
            max_entries: 2,
            ..FindFiles::new(CONFIG)
        },
    );
    assert!(files.len() < 3, "{files:?}");
    assert!(truncated);
}
