//! Checks which files the traversal finds in random trees with symbolic links, and which
//! configuration file applies to each, against a simple reference. It looks up the configuration
//! and walks the tree like `check` does.
//!
//! `PGLS_LINKED_TREES=300000 cargo test -p pgls_cli --test linked_trees -- --nocapture` checks
//! more trees, `PGLS_LINKED_TREES_SEED=5` starts with another one.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use pgls_analyse::RuleCategories;
use pgls_configuration::ConfigurationPathHint;
use pgls_diagnostics::{Diagnostic, Error, PrintDescription, Severity};
use pgls_fs::{ConfigName, FileSystem, OsFileSystem, PathInterner, PgLSPath, TraversalContext};
use pgls_workspace::configuration::{
    ConfigurationLayers, ConfigureProjectParams, NestedConfigurationSearch, VcsIntegration,
    apply_nested_configurations, configure_project,
};
use pgls_workspace::features::diagnostics::PullFileDiagnosticsParams;
use pgls_workspace::workspace::server::WorkspaceServer;
use pgls_workspace::workspace::{CloseFileParams, IsPathIgnoredParams, OpenFileParams, ProjectKey};
use pgls_workspace::{DynRef, Workspace};

/// Trees per run by default, a few seconds.
const TREES: u64 = 2_000;
const LEVELS: [(&str, Severity); 3] = [
    ("warn", Severity::Warning),
    ("error", Severity::Error),
    ("info", Severity::Information),
];

/// SplitMix64.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % end as u64).unwrap()
    }

    fn percent(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

#[cfg(unix)]
fn link(target: &Path, link: &Path, _is_dir: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn link(target: &Path, link: &Path, is_dir: bool) -> io::Result<()> {
    if is_dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// `path` without links, on Windows without the `\\?\` prefix, which would keep `..` from working.
fn canonical(path: &Path) -> io::Result<PathBuf> {
    OsFileSystem::default().canonicalize(path)
}

/// Whether this user may create links. Windows only allows it with a privilege or in developer
/// mode. CI has to run the test.
fn can_link() -> bool {
    let directory = tempfile::tempdir().unwrap();
    match link(Path::new("target"), &directory.path().join("link"), false) {
        Ok(()) => true,
        // ERROR_PRIVILEGE_NOT_HELD
        Err(error)
            if cfg!(windows)
                && error.raw_os_error() == Some(1314)
                && std::env::var_os("CI").is_none() =>
        {
            eprintln!(
                "SKIPPED: creating symbolic links needs a privilege that is missing: {error}"
            );
            false
        }
        Err(error) => panic!("can't create a symbolic link: {error}"),
    }
}

struct Tree {
    directory: tempfile::TempDir,
    /// The folder that `check` runs in, which can be a link to the project.
    folder: PathBuf,
    arguments: Vec<PathBuf>,
    /// The levels of the configuration files, by the real path of their folder in the project.
    levels: BTreeMap<PathBuf, usize>,
}

impl Tree {
    fn random(random: &mut Random) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().to_path_buf();
        let project = base.join("project");
        let alias = base.join("alias");
        fs::create_dir(&project).unwrap();
        fs::create_dir(base.join("outside")).unwrap();
        link(&project, &alias, true).unwrap();

        let mut folders = vec![project.clone(), base.join("outside")];
        for _ in 0..random.below(6) {
            let folder = random.pick(&folders).join(random.pick(&["a", "b", "A"]));
            if fs::create_dir(&folder).is_ok() {
                folders.push(folder);
            }
        }
        let mut files: Vec<PathBuf> = Vec::new();
        for _ in 0..=random.below(5) {
            let file = random
                .pick(&folders)
                .join(random.pick(&["x.sql", "y.sql", "z.ts"]));
            if file.exists() {
                continue;
            }
            if !files.is_empty() && random.percent(15) {
                fs::hard_link(random.pick(&files), &file).unwrap();
            } else {
                fs::write(&file, "").unwrap();
            }
            files.push(file);
        }

        let mut levels = BTreeMap::new();
        for folder in folders.iter().filter(|folder| folder.starts_with(&project)) {
            if *folder == project || random.percent(35) {
                let level = random.below(LEVELS.len());
                let text = format!(
                    r#"{{"db":{{"disableConnection":true}},"linter":{{"rules":{{"banDropColumn":"{}"}}}}}}"#,
                    LEVELS[level].0
                );
                fs::write(folder.join(ConfigName::pgls_jsonc()), text).unwrap();
                levels.insert(canonical(folder).unwrap(), level);
            }
        }

        let mut links: Vec<PathBuf> = Vec::new();
        for index in 0..random.below(7) {
            let targets = [&folders, &files, &links][random.below(3)];
            let mut target = random
                .pick(if targets.is_empty() {
                    &folders
                } else {
                    targets
                })
                .clone();
            let is_dir = target.is_dir();
            let at = random.pick(&folders).clone();
            match random.below(4) {
                0 => {}
                1 => {
                    if let Ok(below) = target.strip_prefix(&project) {
                        target = alias.join(below);
                    }
                }
                2 => {
                    let depth = at.strip_prefix(&base).unwrap().iter().count();
                    let up: PathBuf = std::iter::repeat_n("..", depth).collect();
                    target = up.join(target.strip_prefix(&base).unwrap());
                }
                _ if random.percent(20) => target = PathBuf::from("missing.sql"),
                _ => {}
            }
            let path = at.join(format!("link{index}"));
            link(&target, &path, is_dir).unwrap();
            links.push(path);
        }

        let folder = random.pick(&[&project, &alias]).to_path_buf();
        let mut arguments = Vec::new();
        while arguments.is_empty() || random.percent(25) {
            let named = [&folders, &files, &links][random.below(3)];
            let argument = random.pick(if named.is_empty() { &folders } else { named });
            // A link that the user names is checked whatever its target is called.
            if argument.is_file()
                && canonical(argument).unwrap().extension() != Some("sql".as_ref())
            {
                continue;
            }
            arguments.push(match argument.strip_prefix(&project) {
                Ok(below) if below.as_os_str().is_empty() => folder.clone(),
                Ok(below) => random.pick(&[&folder, &project, &alias]).join(below),
                Err(_) => argument.clone(),
            });
        }
        Self {
            directory,
            folder,
            arguments,
            levels,
        }
    }

    /// The SQL files that the arguments lead to, by their real path, with the severity of the
    /// nearest configuration file if they are in the project and no argument leads through a link.
    /// The settings of the others depend on how the arguments name them.
    fn expected(&self) -> Vec<(PathBuf, Option<Severity>)> {
        let names_a_link = self.names_a_link();
        let mut seen = BTreeSet::new();
        let mut queue = self.arguments.clone();
        while let Some(path) = queue.pop() {
            // A broken link leads nowhere.
            if let Ok(real) = canonical(&path)
                && seen.insert(real.clone())
                && real.is_dir()
            {
                queue.extend(
                    fs::read_dir(real)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            }
        }
        seen.into_iter()
            .filter(|real| real.extension().is_some_and(|extension| extension == "sql"))
            .map(|real| {
                let nearest = real.ancestors().find_map(|folder| self.levels.get(folder));
                let severity = nearest.map(|level| LEVELS[*level].1);
                (real.clone(), severity.filter(|_| !names_a_link))
            })
            .collect()
    }

    /// Whether an argument leads through a link, or names the project by another path than
    /// [Tree::folder]. Its files have the settings of the path that the user wrote.
    fn names_a_link(&self) -> bool {
        let base = self.directory.path();
        let real_folder = canonical(&self.folder).unwrap();
        self.arguments.iter().any(|argument| {
            let direct = match argument.strip_prefix(&self.folder) {
                Ok(below) => real_folder.join(below),
                Err(_) => canonical(base)
                    .unwrap()
                    .join(argument.strip_prefix(base).unwrap()),
            };
            let real = canonical(argument).ok();
            real != Some(direct)
                || (!argument.starts_with(&self.folder)
                    && real.is_some_and(|real| real.starts_with(&real_folder)))
        })
    }

    fn describe(&self) -> String {
        let mut lines = vec![format!("in {:?}: {:?}", self.folder, self.arguments)];
        let mut folders = vec![self.directory.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                match fs::read_link(&path) {
                    Ok(target) => lines.push(format!("{path:?} -> {target:?}")),
                    Err(_) => lines.push(format!("{path:?}")),
                }
                if path.is_dir() && !path.is_symlink() {
                    folders.push(path);
                }
            }
        }
        lines.sort();
        lines.push(format!("{:#?}", self.levels));
        lines.join("\n")
    }
}

/// Accepts what the CLI accepts.
struct Context<'a> {
    workspace: &'a WorkspaceServer,
    project_key: ProjectKey,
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
        ((self.can_handle_file_name(path) && path.is_file()) || path.is_dir() || path.is_symlink())
            && !self
                .workspace
                .is_path_ignored(IsPathIgnoredParams {
                    project_key: self.project_key,
                    pgls_path: path.clone(),
                })
                .unwrap()
    }

    fn can_handle_file_name(&self, path: &Path) -> bool {
        path.extension()
            .is_some_and(|extension| extension == "sql" || extension == "pg")
    }

    fn handle_path(&self, _: PgLSPath) {}

    fn store_path(&self, path: PgLSPath) {
        self.found.lock().unwrap().push(path.to_path_buf());
    }

    fn evaluated_paths(&self) -> BTreeSet<PgLSPath> {
        BTreeSet::new()
    }
}

/// The files that `check` finds, with the severity that their configuration file sets.
fn check(tree: &Tree) -> Vec<(PathBuf, Severity)> {
    let workspace = WorkspaceServer::new();
    let fs: DynRef<'_, dyn FileSystem> =
        DynRef::Owned(Box::new(OsFileSystem::new(tree.folder.clone())));
    let layers = ConfigurationLayers::default();
    let project = configure_project(
        &workspace,
        &fs,
        ConfigureProjectParams {
            hint: ConfigurationPathHint::None,
            layers: &layers,
            vcs: VcsIntegration::Disabled,
        },
    )
    .unwrap();
    let project_key = project.project_key;
    let applied = project.result.unwrap();
    let nested = apply_nested_configurations(
        &workspace,
        &fs,
        project_key,
        NestedConfigurationSearch {
            paths: Some(tree.arguments.clone()),
            root_files: Some(applied.files.into()),
            ..NestedConfigurationSearch::new(tree.folder.clone())
        },
        &layers,
    )
    .unwrap();
    assert_eq!(nested.incomplete, None);

    let context = Context {
        workspace: &workspace,
        project_key,
        interner: PathInterner::default(),
        found: Mutex::default(),
        diagnostics: Mutex::default(),
    };
    fs.traversal(Box::new(|scope| {
        for argument in &tree.arguments {
            scope.evaluate(&context, argument.clone());
        }
    }));
    for diagnostic in context.diagnostics.lock().unwrap().iter() {
        assert!(!diagnostic.contains("Too many"), "{diagnostic}");
    }

    let found = context.found.into_inner().unwrap();
    found
        .into_iter()
        .map(|file| {
            let path = PgLSPath::new(&file);
            workspace
                .open_file(OpenFileParams {
                    project_key,
                    path: path.clone(),
                    content: "alter table t drop column c;".into(),
                    version: 0,
                })
                .unwrap();
            let pulled = workspace
                .pull_file_diagnostics(PullFileDiagnosticsParams {
                    project_key,
                    path: path.clone(),
                    categories: RuleCategories::all(),
                    max_diagnostics: u32::MAX,
                    only: vec!["banDropColumn".parse().unwrap()],
                    skip: vec![],
                })
                .unwrap();
            workspace
                .close_file(CloseFileParams { project_key, path })
                .unwrap();
            let [diagnostic] = pulled.diagnostics.as_slice() else {
                panic!("{file:?} was found, but is ignored: {pulled:?}");
            };
            (canonical(&file).unwrap(), diagnostic.severity())
        })
        .collect()
}

#[test]
fn random_trees_with_links_are_checked_like_the_reference() {
    if !can_link() {
        return;
    }
    let number = |name: &str| std::env::var(name).ok().map(|value| value.parse().unwrap());
    let trees: u64 = number("PGLS_LINKED_TREES").unwrap_or(TREES);
    let first: u64 = number("PGLS_LINKED_TREES_SEED").unwrap_or(0);
    let next = AtomicU64::new(first);
    let files = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= first + trees {
                        return;
                    }
                    let tree = Tree::random(&mut Random(seed.wrapping_mul(0x5851_F42D_4C95_7F2D)));
                    let expected = tree.expected();
                    // Sorted, with a file that is found twice twice.
                    let mut found = check(&tree);
                    found.sort_by(|(a, _), (b, _)| a.cmp(b));
                    let project = canonical(&tree.folder).unwrap();
                    let found: Vec<_> = found
                        .into_iter()
                        .map(|(file, severity)| {
                            let is_checked = file.starts_with(&project) && !tree.names_a_link();
                            let severity = is_checked.then_some(severity);
                            (file, severity)
                        })
                        .collect();
                    assert_eq!(found, expected, "seed {seed}\n{}", tree.describe());
                    files.fetch_add(found.len(), Ordering::Relaxed);
                }
            });
        }
    });
    println!("{trees} trees, {files:?} files");
}
