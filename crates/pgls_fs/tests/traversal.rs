//! The traversal skips the files that the context rules out by their name without asking
//! [TraversalContext::can_handle], and finds the same files as without this shortcut.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_diagnostics::{Error, PrintDescription};
use pgls_fs::{FileSystem, OsFileSystem, PathInterner, PgLSPath, TraversalContext};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Accepts what the CLI accepts: SQL files, folders and symbolic links.
#[derive(Default)]
struct Context {
    /// Whether to rule out files by their name.
    checks_file_names: bool,
    interner: PathInterner,
    asked: Mutex<BTreeSet<PathBuf>>,
    visited: Mutex<BTreeSet<PgLSPath>>,
    diagnostics: Mutex<Vec<String>>,
}

fn is_sql(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "sql")
}

impl TraversalContext for Context {
    fn interner(&self) -> &PathInterner {
        &self.interner
    }

    fn push_diagnostic(&self, error: Error) {
        let path = error.location().resource.map(|path| format!("{path:?}"));
        let text = format!("{path:?}: {}", PrintDescription(&error));
        self.diagnostics.lock().unwrap().push(text);
    }

    fn can_handle(&self, path: &PgLSPath) -> bool {
        self.asked.lock().unwrap().insert(path.to_path_buf());
        path.is_dir() || path.is_symlink() || (path.is_file() && is_sql(path))
    }

    fn can_handle_file_name(&self, path: &Path) -> bool {
        !self.checks_file_names || is_sql(path)
    }

    fn handle_path(&self, _: PgLSPath) {}

    fn store_path(&self, path: PgLSPath) {
        self.visited.lock().unwrap().insert(path);
    }

    fn evaluated_paths(&self) -> BTreeSet<PgLSPath> {
        self.visited.lock().unwrap().clone()
    }
}

struct Traversed {
    asked: BTreeSet<PathBuf>,
    visited: Vec<PathBuf>,
    diagnostics: Vec<String>,
}

fn traverse(inputs: &[PathBuf], checks_file_names: bool) -> Traversed {
    let context = Context {
        checks_file_names,
        ..Context::default()
    };
    OsFileSystem::default().traversal(Box::new(|scope| {
        for input in inputs {
            scope.evaluate(&context, input.clone());
        }
    }));
    let mut diagnostics = context.diagnostics.into_inner().unwrap();
    diagnostics.sort();
    Traversed {
        asked: context.asked.into_inner().unwrap(),
        visited: context
            .visited
            .into_inner()
            .unwrap()
            .iter()
            .map(|path| path.to_path_buf())
            .collect(),
        diagnostics,
    }
}

/// Each file is found once, by the path without a link if there is one, also if links lead back to
/// a folder above them.
#[test]
fn files_behind_links_are_found_once() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().canonicalize().unwrap();
    let root = directory.join("project");
    let outside = directory.join("outside");
    fs::create_dir_all(root.join("a/links")).unwrap();
    fs::create_dir(&outside).unwrap();
    for file in ["project/a/a.sql", "project/b.sql", "outside/c.sql"] {
        fs::write(directory.join(file), "select 1;").unwrap();
    }
    for (target, link) in [
        (root.clone(), directory.join("linked")),
        (directory.join("linked"), root.join("a/links/linked")),
        (PathBuf::from("../.."), root.join("a/links/relative")),
        (PathBuf::from("../a.sql"), root.join("a/links/a.sql")),
        (outside.clone(), root.join("a/links/outside")),
        (directory.join("linked"), outside.join("back")),
        (directory.join("linked/b.sql"), outside.join("b.sql")),
        (outside.join("c.sql"), outside.join("c.ts")),
    ] {
        symlink(target, link).unwrap();
    }

    // The links are read by many threads, whose order must not matter.
    for _ in 0..20 {
        let found = traverse(std::slice::from_ref(&root), true);
        assert_eq!(
            found.visited,
            [
                outside.join("c.sql"),
                root.join("a/a.sql"),
                root.join("b.sql"),
            ]
        );
        assert!(found.diagnostics.is_empty(), "{:?}", found.diagnostics);
    }
}

#[test]
fn skipping_files_by_name_finds_the_same_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("project");
    let outside = directory.path().join("outside");
    for (folder, file) in [
        (&root, "a.sql"),
        (&root, "b.ts"),
        (&root, "no_extension"),
        (&root, ".sql"),
        (&root, "folder.sql/c.sql"),
        (&root, "folder.ts/d.sql"),
        (&root, "folder.ts/e.ts"),
        (&root, "node_modules/f.sql"),
        (&root, "unreadable/g.sql"),
        (&outside, "h.sql"),
        (&outside, "i.ts"),
        (&outside, "nested/j.sql"),
        (&outside, "nested/k.ts"),
    ] {
        let path = folder.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "select 1;").unwrap();
    }

    let links = root.join("links");
    fs::create_dir(&links).unwrap();
    for (target, link) in [
        (outside.join("h.sql"), "sql"),
        (outside.join("h.sql"), "sql.ts"),
        (outside.join("i.ts"), "ts.sql"),
        (root.join("b.ts"), "ts"),
        (outside.clone(), "folder"),
        (outside.join("nested"), "folder.ts"),
        (root.join("missing.sql"), "broken.sql"),
        (root.join("missing.ts"), "broken.ts"),
        (root.clone(), "cycle"),
        (links.join("self.ts"), "self.ts"),
    ] {
        symlink(target, links.join(link)).unwrap();
    }

    for name in ["fifo", "fifo.sql"] {
        let status = Command::new("mkfifo").arg(root.join(name)).status();
        assert!(status.unwrap().success());
    }
    let _sockets = ["socket", "socket.sql"].map(|name| UnixListener::bind(root.join(name)));

    let unreadable = root.join("unreadable");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it nevertheless.
    let is_unreadable = fs::read_dir(&unreadable).is_err();

    let inputs = [root.clone(), root.join("b.ts"), root.join("missing")];
    let all = traverse(&inputs, false);
    let by_name = traverse(&inputs, true);
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(by_name.visited, all.visited);
    assert_eq!(by_name.diagnostics, all.diagnostics);

    let mut expected = vec![
        outside.join("h.sql"),
        outside.join("nested/j.sql"),
        root.join("a.sql"),
        root.join("folder.sql/c.sql"),
        root.join("folder.ts/d.sql"),
    ];
    if !is_unreadable {
        expected.push(root.join("unreadable/g.sql"));
    }
    assert_eq!(by_name.visited, expected);
    // The missing input, the two broken links, the link to itself and the unreadable folder.
    assert_eq!(
        by_name.diagnostics.len(),
        4 + usize::from(is_unreadable),
        "{:#?}",
        by_name.diagnostics
    );

    // Only reachable through their folder: the links in parallel decide how the others are reached.
    for file in ["folder.ts/e.ts", "no_extension"] {
        let file = root.join(file);
        assert!(all.asked.contains(&file), "{file:?}");
        assert!(!by_name.asked.contains(&file), "{file:?}");
    }
}
