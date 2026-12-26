//! Checks which files the traversal finds in random trees with links, and which configuration file
//! applies to each, against a simple reference. It looks up the configuration and walks the tree
//! like `check` does.
//!
//! `PGLS_LINKED_TREES=300000 cargo test -p pgls_cli --test linked_trees -- --nocapture`
//! checks more trees, `PGLS_LINKED_TREES_SEED=5` starts with another one. Faster with a `TMPDIR`
//! in memory.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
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
const SKIPPED: &str = "node_modules";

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

#[cfg(unix)]
fn make_unreadable(folder: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap();
    vec![folder.to_path_buf()]
}

#[cfg(windows)]
fn make_unreadable(_: &Path) -> Vec<PathBuf> {
    Vec::new()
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

/// A configuration file: a severity for `banDropColumn`, and the paths below its folder that it
/// ignores and includes.
#[derive(Clone, Debug, Default)]
struct Config {
    level: usize,
    ignore: Vec<String>,
    include: Vec<String>,
}

const LEVELS: [(&str, Severity); 3] = [
    ("warn", Severity::Warning),
    ("error", Severity::Error),
    ("info", Severity::Information),
];

impl Config {
    fn write(&self, folder: &Path) {
        let list = |paths: &[String]| {
            let quoted: Vec<_> = paths.iter().map(|path| format!("\"{path}\"")).collect();
            quoted.join(",")
        };
        let text = format!(
            r#"{{"db":{{"disableConnection":true}},"files":{{"ignore":[{}],"include":[{}]}},"linter":{{"rules":{{"banDropColumn":"{}"}}}}}}"#,
            list(&self.ignore),
            list(&self.include),
            LEVELS[self.level].0,
        );
        fs::write(folder.join(ConfigName::pgls_jsonc()), text).unwrap();
    }

    fn accepts(&self, path: &Path, below: &Path) -> bool {
        // A glob ignores the case of the whole path, but not of a folder above it.
        let written: Vec<_> = below.iter().map(|name| name.to_str().unwrap()).collect();
        let written = written.join("/");
        let names = |paths: &[String]| {
            paths
                .iter()
                .any(|named| below.starts_with(named) || written.eq_ignore_ascii_case(named))
        };
        (self.include.is_empty() || path.is_dir() || names(&self.include)) && !names(&self.ignore)
    }
}

struct Tree {
    directory: tempfile::TempDir,
    /// The folder that `check` runs in, which can be a link to the project.
    folder: PathBuf,
    /// The configuration files by the real path of their folder.
    configs: BTreeMap<PathBuf, Config>,
    arguments: Vec<PathBuf>,
    unreadable: Vec<PathBuf>,
}

impl Drop for Tree {
    fn drop(&mut self) {
        #[cfg(unix)]
        for folder in &self.unreadable {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o755));
        }
    }
}

impl Tree {
    fn random(random: &mut Random) -> Self {
        let directory = tempfile::tempdir().unwrap();
        // On macOS the temporary folder is behind a link, and on Windows it can have a short name.
        let base = directory.path().to_path_buf();
        let project = base.join("p");
        let alias = base.join("alias");
        fs::create_dir(&project).unwrap();
        fs::create_dir(base.join("o")).unwrap();
        link(&project, &alias, true).unwrap();
        let folder = if random.percent(30) {
            alias.clone()
        } else {
            project.clone()
        };

        let mut folders = vec![project.clone(), base.join("o")];
        for _ in 0..random.below(6) {
            let name = *random.pick(&["a", "b", "c", "A", SKIPPED]);
            let folder = random.pick(&folders).join(name);
            // It exists already, also as another case of its name where that is the same.
            if fs::create_dir(&folder).is_ok() {
                folders.push(folder);
            }
        }
        let mut files: Vec<PathBuf> = Vec::new();
        for _ in 0..=random.below(6) {
            let name = *random.pick(&["x.sql", "X.sql", "y.sql", "z.ts"]);
            let file = random.pick(&folders).join(name);
            if file.exists() {
                continue;
            }
            if !files.is_empty() && random.percent(15) {
                fs::hard_link(random.pick(&files), &file).unwrap();
            } else {
                fs::write(&file, "alter table t drop column c;\n").unwrap();
            }
            files.push(file);
        }

        let below = |path: &Path, folder: &Path| {
            let below = path.strip_prefix(folder).ok()?;
            let below: Vec<_> = below.iter().map(|name| name.to_str().unwrap()).collect();
            (!below.is_empty()).then(|| below.join("/"))
        };
        let mut links: Vec<PathBuf> = Vec::new();
        for index in 0..random.below(7) {
            let to_folder = random.percent(60);
            let mut target = if !links.is_empty() && random.percent(25) {
                random.pick(&links).clone()
            } else if to_folder || files.is_empty() {
                random.pick(&folders).clone()
            } else {
                random.pick(&files).clone()
            };
            let is_dir = target.is_dir();
            let at = random.pick(&folders).clone();
            match random.below(10) {
                0..4 => {}
                4..6 => {
                    if let Ok(below) = target.strip_prefix(&project) {
                        target = alias.join(below);
                    }
                }
                6..9 => {
                    let up = at.strip_prefix(&base).unwrap().iter().count();
                    let up: PathBuf = std::iter::repeat_n("..", up).collect();
                    target = up.join(target.strip_prefix(&base).unwrap());
                }
                _ => target = PathBuf::from("missing.sql"),
            }
            let path = at.join(format!("l{index}{}", random.pick(&["", ".sql", ".ts"])));
            link(&target, &path, is_dir).unwrap();
            links.push(path);
        }

        let named: Vec<&PathBuf> = folders.iter().chain(&files).chain(&links).collect();
        let mut configs = BTreeMap::new();
        for (index, folder) in folders.iter().enumerate() {
            if index > 0 && !random.percent(35) {
                continue;
            }
            let mut config = Config {
                level: random.below(LEVELS.len()),
                ..Config::default()
            };
            let candidates: Vec<String> = named
                .iter()
                .filter_map(|path| below(path, folder))
                // Paths through a link too.
                .flat_map(|path| {
                    let file_name = path.rsplit('/').next().unwrap().to_string();
                    [
                        path.clone(),
                        format!("{path}/x.sql"),
                        format!("l0/{file_name}"),
                    ]
                })
                .collect();
            if !candidates.is_empty() {
                for _ in 0..random.below(3) {
                    config.ignore.push(random.pick(&candidates).clone());
                }
                if random.percent(15) {
                    for _ in 0..3 {
                        config.include.push(random.pick(&candidates).clone());
                    }
                }
            }
            config.write(folder);
            configs.insert(canonical(folder).unwrap(), config);
        }

        let mut arguments = Vec::new();
        if random.percent(40) {
            arguments.push(folder.clone());
        }
        while arguments.is_empty() || random.percent(25) {
            let mut argument = named[random.below(named.len())].clone();
            if let Ok(below) = argument.strip_prefix(&project) {
                let folder = *random.pick(&[&folder, &project, &alias]);
                argument = if below.as_os_str().is_empty() {
                    folder.to_path_buf()
                } else {
                    folder.join(below)
                };
            }
            arguments.push(argument);
        }

        let candidates: Vec<_> = folders
            .iter()
            .skip(2)
            // The configuration file in it couldn't be read either.
            .filter(|folder| !configs.contains_key(&canonical(folder).unwrap()))
            .collect();
        let unreadable = if random.percent(8) && !candidates.is_empty() {
            make_unreadable(random.pick(&candidates))
        } else {
            Vec::new()
        };
        Self {
            directory,
            folder,
            configs,
            arguments,
            unreadable,
        }
    }

    fn describe(&self) -> String {
        let mut lines = vec![format!("in {:?}: {:?}", self.folder, self.arguments)];
        let mut folders = vec![self.directory.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten() {
                let path = entry.unwrap().path();
                if let Ok(target) = fs::read_link(&path) {
                    lines.push(format!("{path:?} -> {target:?}"));
                    continue;
                }
                lines.push(format!("{path:?}"));
                if path.is_dir() {
                    folders.push(path);
                }
            }
        }
        lines.sort();
        lines.push(format!("{:#?}", self.configs));
        lines.join("\n")
    }
}

/// How the reference reached a folder: its real path, the path that it is reported by, and its
/// path through the link that it is behind.
type Route = (PathBuf, PathBuf, Option<PathBuf>);

/// The files that `check` has to find, by their real path, each with the configuration files that
/// may apply. It takes every route through the links instead of reading each folder once.
struct Reference<'a> {
    tree: &'a Tree,
    real_folder: PathBuf,
    /// The arguments. One that is written with another path of the folder means the same.
    arguments: Vec<PathBuf>,
    /// The configuration files in the folders outside of the project that an argument names by a
    /// link in the project, by their path through the link.
    named_configs: BTreeMap<PathBuf, Config>,
}

impl<'a> Reference<'a> {
    fn new(tree: &'a Tree) -> Self {
        let project = tree.directory.path().join("p");
        let alias = tree.directory.path().join("alias");
        let arguments = tree.arguments.iter().map(|argument| {
            let below = argument
                .strip_prefix(&project)
                .or_else(|_| argument.strip_prefix(&alias));
            match below {
                Ok(below) if below.as_os_str().is_empty() => tree.folder.clone(),
                Ok(below) => tree.folder.join(below),
                Err(_) => argument.clone(),
            }
        });
        let mut reference = Self {
            tree,
            real_folder: canonical(&tree.folder).unwrap(),
            arguments: arguments.collect(),
            named_configs: BTreeMap::new(),
        };
        for argument in reference.arguments.clone() {
            for named in argument.ancestors() {
                let Ok(real) = canonical(named) else {
                    continue;
                };
                if !named.starts_with(&tree.folder) || real.starts_with(&reference.real_folder) {
                    continue;
                }
                for (folder, config) in &tree.configs {
                    let Ok(below) = folder.strip_prefix(&real) else {
                        continue;
                    };
                    // The folders above the argument, and those that a search of it finds.
                    if below.as_os_str().is_empty() {
                        let path = named.to_path_buf();
                        reference.named_configs.insert(path, config.clone());
                    } else if named == argument.as_path()
                        && !below.iter().any(|name| name == SKIPPED)
                    {
                        let path = named.join(below);
                        reference.named_configs.insert(path, config.clone());
                    }
                }
            }
        }
        reference
    }

    /// The configuration that applies to `path`, and whether it accepts it. The closest one above
    /// that isn't ignored by the one above it applies.
    fn config(&self, path: &Path) -> (usize, bool) {
        let folder = &self.tree.folder;
        let mut config = &self.tree.configs[&self.real_folder];
        let Ok(below) = path.strip_prefix(folder) else {
            return (config.level, config.include.is_empty() || path.is_dir());
        };
        let mut root = folder.clone();
        let mut at = folder.clone();
        for name in below {
            at.push(name);
            let nested = self.named_configs.get(&at).or_else(|| {
                self.tree
                    .configs
                    .get(&self.real_folder.join(at.strip_prefix(folder).unwrap()))
            });
            if let Some(nested) = nested
                && config.accepts(&at, at.strip_prefix(&root).unwrap())
            {
                config = nested;
                root.clone_from(&at);
            }
        }
        (
            config.level,
            config.accepts(path, path.strip_prefix(&root).unwrap()),
        )
    }

    fn accepts(&self, path: &Path) -> bool {
        self.config(path).1
    }

    fn reported(&self, real: &Path) -> PathBuf {
        match real.strip_prefix(&self.real_folder) {
            Ok(below) if below.as_os_str().is_empty() => self.tree.folder.clone(),
            Ok(below) => self.tree.folder.join(below),
            Err(_) => real.to_path_buf(),
        }
    }

    fn files(&self) -> BTreeMap<PathBuf, BTreeSet<usize>> {
        let mut files: BTreeMap<PathBuf, BTreeSet<usize>> = BTreeMap::new();
        let mut folders: Vec<Route> = Vec::new();
        let is_sql = |path: &Path| path.extension().is_some_and(|extension| extension == "sql");
        let mut found = |real: PathBuf, path: PathBuf, is_named: bool| {
            let (level, accepted) = self.config(&path);
            if accepted && (is_named || is_sql(&real)) {
                files.entry(real).or_default().insert(level);
            }
        };
        for argument in &self.arguments {
            let Ok(real) = canonical(argument) else {
                continue;
            };
            let mut path = self.reported(&real);
            let mut origin = None;
            if argument.starts_with(&self.tree.folder) && *argument != path {
                if !self.accepts(argument) {
                    continue;
                }
                if real.starts_with(&self.real_folder) {
                    origin = Some(argument.clone());
                } else {
                    path.clone_from(argument);
                }
            }
            if real.is_dir() {
                if argument.file_name().is_some_and(|name| name == SKIPPED) {
                    continue;
                }
                if origin.is_some() || self.accepts(&path) {
                    folders.push((real, path, origin));
                }
            } else if !is_sql(&real) && argument.is_symlink() {
                // The user named the file by a link, so it's checked by the name of the link.
                let parent = canonical(argument.parent().unwrap()).unwrap();
                let path = if parent.starts_with(&self.real_folder) {
                    self.reported(&parent).join(argument.file_name().unwrap())
                } else {
                    argument.clone()
                };
                found(real, path, true);
            } else {
                found(real, path, false);
            }
        }

        let mut seen: HashSet<Route> = HashSet::new();
        while let Some(route) = folders.pop() {
            if !seen.insert(route.clone()) {
                continue;
            }
            let (real, path, origin) = route;
            for entry in fs::read_dir(&real).into_iter().flatten() {
                let name = entry.unwrap().file_name();
                let (real, path) = (real.join(&name), path.join(&name));
                let origin = origin.as_ref().map(|origin| origin.join(&name));
                let origin_accepts = origin.as_ref().is_none_or(|origin| self.accepts(origin));
                if real.is_symlink() {
                    let Some(target) = target_of(&real) else {
                        continue;
                    };
                    if !origin_accepts || !self.accepts(&path) {
                        continue;
                    }
                    let reported = self.reported(&target);
                    let is_skipped = target.file_name().is_some_and(|name| name == SKIPPED);
                    if target.is_dir() && is_skipped {
                        continue;
                    }
                    if target.is_dir() {
                        folders.push((target, reported, Some(path)));
                    } else {
                        found(target, reported, false);
                    }
                } else if real.is_dir() {
                    if name != SKIPPED && origin_accepts && self.accepts(&path) {
                        folders.push((real, path, origin));
                    }
                } else if origin_accepts {
                    found(real, path, false);
                }
            }
        }
        files
    }
}

/// The real path of the target of `link`, if it is at most three links away, as many as the
/// traversal follows before it reports that it stops.
fn target_of(link: &Path) -> Option<PathBuf> {
    let mut at = link.to_path_buf();
    for _ in 0..3 {
        at = at.parent().unwrap().join(fs::read_link(&at).ok()?);
        if !at.symlink_metadata().ok()?.is_symlink() {
            return canonical(&at).ok();
        }
    }
    None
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
    let [files, outside, unreadable, several] = [const { AtomicUsize::new(0) }; 4];
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(4)
        {
            scope.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= first + trees {
                        return;
                    }
                    let tree = Tree::random(&mut Random(seed.wrapping_mul(0x5851_F42D_4C95_7F2D)));
                    let expected = Reference::new(&tree).files();
                    let mut found = BTreeMap::new();
                    for (file, severity) in check(&tree) {
                        let twice = found.insert(file.clone(), severity).is_some();
                        assert!(!twice, "seed {seed}: {file:?} twice\n{}", tree.describe());
                    }
                    let is_expected = expected.keys().eq(found.keys())
                        && expected.iter().all(|(file, levels)| {
                            levels.iter().any(|level| LEVELS[*level].1 == found[file])
                        });
                    assert!(
                        is_expected,
                        "seed {seed}: expected {expected:#?}\nfound {found:#?}\n{}",
                        tree.describe()
                    );
                    files.fetch_add(found.len(), Ordering::Relaxed);
                    let real_folder = canonical(&tree.folder).unwrap();
                    let files_outside = found.keys().filter(|file| !file.starts_with(&real_folder));
                    outside.fetch_add(files_outside.count(), Ordering::Relaxed);
                    unreadable.fetch_add(tree.unreadable.len(), Ordering::Relaxed);
                    several.fetch_add(
                        expected.values().filter(|levels| levels.len() > 1).count(),
                        Ordering::Relaxed,
                    );
                }
            });
        }
    });
    println!(
        "{trees} trees, {files:?} files found, {outside:?} of them outside of the project, \
         {unreadable:?} unreadable folders, {several:?} files with a choice of configuration"
    );
}
