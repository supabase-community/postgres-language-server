//! The traversal finds each file once, however symbolic links lead to it. `linked_trees.rs` of
//! `pgls_cli` compares it with a reference on random trees.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_diagnostics::{Error, PrintDescription};
use pgls_fs::{FileSystem, OsFileSystem, PathInterner, PgLSPath, TraversalContext};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Accepts folders, links and SQL files that aren't ignored.
struct Context<'a> {
    ignored: &'a [PathBuf],
    interner: PathInterner,
    found: Mutex<Vec<PathBuf>>,
    diagnostics: Mutex<Vec<String>>,
}

impl TraversalContext for Context<'_> {
    fn interner(&self) -> &PathInterner {
        &self.interner
    }

    fn push_diagnostic(&self, error: Error) {
        let text = PrintDescription(&error).to_string();
        self.diagnostics.lock().unwrap().push(text);
    }

    fn can_handle(&self, path: &PgLSPath) -> bool {
        let is_handled = path.is_dir()
            || path.is_symlink()
            || (path.is_file() && self.can_handle_file_name(path));
        is_handled && !self.ignored.iter().any(|ignored| path.starts_with(ignored))
    }

    fn can_handle_file_name(&self, path: &Path) -> bool {
        path.extension().is_some_and(|extension| extension == "sql")
    }

    fn handle_path(&self, _: PgLSPath) {}

    fn store_path(&self, path: PgLSPath) {
        self.found.lock().unwrap().push(path.to_path_buf());
    }

    fn evaluated_paths(&self) -> BTreeSet<PgLSPath> {
        BTreeSet::new()
    }
}

/// The files the traversal of `root` finds, sorted, as often as it finds them.
fn traverse(root: &Path, ignored: &[PathBuf]) -> Vec<PathBuf> {
    let context = Context {
        ignored,
        interner: PathInterner::default(),
        found: Mutex::default(),
        diagnostics: Mutex::default(),
    };
    OsFileSystem::new(root.to_path_buf()).traversal(Box::new(|scope| {
        scope.evaluate(&context, root.to_path_buf());
    }));
    let diagnostics = context.diagnostics.into_inner().unwrap();
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let mut found = context.found.into_inner().unwrap();
    found.sort();
    found
}

/// The temporary folder without the links to it, in the form of the traversal.
fn directory() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = OsFileSystem::default()
        .canonicalize(directory.path())
        .unwrap();
    (directory, path)
}

#[cfg(unix)]
fn link(target: impl AsRef<Path>, link: impl AsRef<Path>) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// Fails without the privilege to create links, which the developer mode of Windows gives.
#[cfg(windows)]
fn link(target: impl AsRef<Path>, link: impl AsRef<Path>) {
    let (target, link) = (target.as_ref(), link.as_ref());
    let is_dir = link.parent().unwrap().join(target).is_dir();
    if is_dir {
        std::os::windows::fs::symlink_dir(target, link).unwrap();
    } else {
        std::os::windows::fs::symlink_file(target, link).unwrap();
    }
}

/// Each file is found by the path without a link if there is one, also if links lead back to a
/// folder above them.
#[test]
fn files_behind_links_are_found_once() {
    let (_guard, directory) = directory();
    let root = directory.join("project");
    let outside = directory.join("outside");
    fs::create_dir_all(root.join("a/links")).unwrap();
    fs::create_dir(&outside).unwrap();
    for file in ["project/a/a.sql", "project/b.sql", "outside/c.sql"] {
        fs::write(directory.join(file), "select 1;").unwrap();
    }
    let up = PathBuf::from("..");
    for (target, path) in [
        (root.clone(), directory.join("linked")),
        (directory.join("linked"), root.join("a/links/linked")),
        (up.join(".."), root.join("a/links/relative")),
        (up.join("a.sql"), root.join("a/links/a.sql")),
        (outside.clone(), root.join("a/links/outside")),
        (directory.join("linked"), outside.join("back")),
        (
            directory.join("linked").join("b.sql"),
            outside.join("b.sql"),
        ),
        (outside.join("c.sql"), outside.join("c.ts")),
    ] {
        link(target, path);
    }

    let expected = [
        outside.join("c.sql"),
        root.join("a").join("a.sql"),
        root.join("b.sql"),
    ];
    // The links are read by many threads, whose order must not matter.
    for _ in 0..20 {
        assert_eq!(traverse(&root, &[]), expected);
    }
}

/// A folder is read once, so what is ignored behind one link to it has to be found behind another.
#[test]
fn files_ignored_behind_one_link_are_found_behind_another() {
    let (_guard, directory) = directory();
    let root = directory.join("project");
    let outside = directory.join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(outside.join("b")).unwrap();
    for file in ["a.sql", "b/b.sql"] {
        fs::write(outside.join(file), "select 1;").unwrap();
    }
    link(&outside, root.join("link1"));
    link(&outside, root.join("link2"));

    let all = [outside.join("a.sql"), outside.join("b").join("b.sql")];
    for ignored in [
        &["link1/a.sql"][..],
        &["link1/b"],
        &["link1/a.sql", "link2/b"],
    ] {
        let ignored: Vec<_> = ignored.iter().map(|path| root.join(path)).collect();
        assert_eq!(traverse(&root, &ignored), all, "{ignored:?}");
    }
    let both = ["link1/b", "link2/b"].map(|path| root.join(path));
    assert_eq!(traverse(&root, &both), all[..1]);
}

/// A relative link starts at the real folder that it is in, also if the folder was reached through
/// another link: Windows would apply the `..` to the path of that link.
#[test]
fn relative_links_behind_a_link_start_at_their_real_folder() {
    let (_guard, directory) = directory();
    let outside = directory.join("outside");
    fs::create_dir_all(outside.join("a").join("b")).unwrap();
    fs::write(outside.join("c.sql"), "select 1;").unwrap();
    link(
        PathBuf::from("..").join("..").join("c.sql"),
        outside.join("a").join("b").join("d.sql"),
    );
    let linked = directory.join("linked");
    link(outside.join("a").join("b"), &linked);

    let found: Vec<_> = traverse(&linked, &[])
        .iter()
        .map(|file| OsFileSystem::default().canonicalize(file).unwrap())
        .collect();
    assert_eq!(found, [outside.join("c.sql")]);
}

/// A folder with thousands of links, of which each leads to a file, to a folder, to the folder with
/// the links, or to another link.
#[test]
fn thousands_of_links_are_followed() {
    const LINKS: usize = 5_000;
    let (_guard, directory) = directory();
    let root = directory.join("project");
    let outside = directory.join("outside");
    fs::create_dir_all(root.join("links")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(root.join("a.sql"), "select 1;").unwrap();
    let mut expected = vec![root.join("a.sql")];
    for index in 0..LINKS / 5 {
        let folder = outside.join(index.to_string());
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("b.sql"), "select 1;").unwrap();
        expected.push(folder.join("b.sql"));
    }
    expected.sort();
    for index in 0..LINKS {
        let target = match index % 5 {
            0 => root.join("a.sql"),
            1 => outside.join((index / 5).to_string()),
            2 => root.clone(),
            3 => root.join("links"),
            _ => PathBuf::from(format!("link{}", index - 1)),
        };
        link(target, root.join(format!("links/link{index}")));
    }

    assert_eq!(traverse(&root, &[]), expected);
}
