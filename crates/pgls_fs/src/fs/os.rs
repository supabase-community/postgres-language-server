//! Implementation of the [FileSystem] and related traits for the underlying OS filesystem
use super::{
    BoxedTraversal, ErrorKind, File, FileSystemDiagnostic, FindFiles, FoundFiles,
    NotAGitRepository, SKIPPED_DIRECTORIES, skips_directory,
};
use crate::fs::OpenOptions;
use crate::{
    FileSystem, PgLSPath, dir,
    fs::{TraversalContext, TraversalScope},
    path::{normalize_path, path_through_folder},
};
use oxc_resolver::{Resolution, ResolveError, ResolveOptions, Resolver};
use parking_lot::Mutex;
use pgls_diagnostics::{DiagnosticExt, Error, Severity, adapters::IoError};
use rayon::{Scope, scope};
use rustc_hash::FxHashMap;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{DirEntry, FileType};
use std::panic::AssertUnwindSafe;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    env, fs,
    io::{self, ErrorKind as IoErrorKind, Read, Seek, Write},
    path::{Component, Path, PathBuf},
};

const MAX_SYMLINK_DEPTH: u8 = 3;

/// The most symbolic links that a traversal follows, and the most other links it tries for the
/// entries that are ignored behind one. Following one takes about 20 µs, so this is a few seconds,
/// and as many as the files that the search for configuration files looks at.
const LINKS_MAX: usize = 100_000;

/// Implementation of [FileSystem] that directly calls through to the underlying OS
pub struct OsFileSystem {
    working_directory: Option<PathBuf>,
    configuration_resolver: AssertUnwindSafe<Resolver>,
}

impl OsFileSystem {
    pub fn new(working_directory: PathBuf) -> Self {
        Self::with_working_directory(Some(working_directory))
    }

    fn with_working_directory(working_directory: Option<PathBuf>) -> Self {
        Self {
            working_directory,
            configuration_resolver: AssertUnwindSafe(Resolver::new(ResolveOptions {
                condition_names: vec!["node".to_string(), "import".to_string()],
                extensions: vec![".json".to_string(), ".jsonc".to_string()],
                ..ResolveOptions::default()
            })),
        }
    }
}

/// The file system of the current directory.
impl Default for OsFileSystem {
    fn default() -> Self {
        Self::with_working_directory(env::current_dir().ok())
    }
}

impl FileSystem for OsFileSystem {
    fn open_with_options(&self, path: &Path, options: OpenOptions) -> io::Result<Box<dyn File>> {
        tracing::debug_span!("OsFileSystem::open_with_options", path = ?path, options = ?options)
            .in_scope(move || -> io::Result<Box<dyn File>> {
                let mut fs_options = fs::File::options();
                Ok(Box::new(OsFile {
                    inner: options.into_fs_options(&mut fs_options).open(path)?,
                    version: 0,
                }))
            })
    }

    fn traversal<'scope>(&'scope self, func: BoxedTraversal<'_, 'scope>) {
        let folder = self.working_directory.as_deref();
        OsTraversalScope::with(&ProjectFolder::new(folder), LINKS_MAX, func);
    }

    fn working_directory(&self) -> Option<PathBuf> {
        self.working_directory.clone()
    }

    fn home_directory(&self) -> Option<PathBuf> {
        dir::home_dir()
    }

    fn user_config_directories(&self) -> Vec<PathBuf> {
        dir::user_config_dirs()
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn path_is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn path_is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn path_is_symlink(&self, path: &Path) -> bool {
        path.is_symlink()
    }

    /// On Windows without the `\\?\` prefix that [std::fs::canonicalize] adds, so that the path
    /// compares with the paths of editors.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        real_path(path)
    }

    fn get_changed_files(&self, base: &str) -> io::Result<Vec<String>> {
        let output = Command::new("git")
            .arg("diff")
            .arg("--name-only")
            .arg("--relative")
            // A: added
            // C: copied
            // M: modified
            // R: renamed
            // Source: https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---diff-filterACDMRTUXB82308203
            .arg("--diff-filter=ACMR")
            .arg(format!("{base}...HEAD"))
            .output()?;

        git_output_lines(output)
    }

    fn get_staged_files(&self) -> io::Result<Vec<String>> {
        let output = Command::new("git")
            .arg("diff")
            .arg("--name-only")
            .arg("--relative")
            .arg("--staged")
            // A: added
            // C: copied
            // M: modified
            // R: renamed
            // Source: https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---diff-filterACDMRTUXB82308203
            .arg("--diff-filter=ACMR")
            .output()?;

        git_output_lines(output)
    }

    fn resolve_configuration(
        &self,
        specifier: &str,
        path: &Path,
    ) -> Result<Resolution, ResolveError> {
        self.configuration_resolver.resolve(path, specifier)
    }

    fn find_files(&self, root: &Path, search: &FindFiles) -> FoundFiles {
        let file_names: Vec<String> = search.file_names.iter().map(|&name| name.into()).collect();
        let truncated = Arc::new(AtomicBool::new(false));
        let filter = {
            let root = root.to_path_buf();
            let skip_directory = search.skip_directory.clone();
            let max_depth = search.max_depth;
            let file_names = file_names.clone();
            let truncated = Arc::clone(&truncated);
            move |entry: &ignore::DirEntry| {
                if !entry
                    .file_type()
                    .is_some_and(|file_type| file_type.is_dir())
                    || entry.depth() == 0
                {
                    return true;
                }
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name))
                {
                    return false;
                }
                if entry.depth() > max_depth {
                    truncated.store(true, Ordering::Relaxed);
                    return false;
                }
                !skips_directory(skip_directory.as_ref(), &root, entry.path(), |directory| {
                    file_names.iter().any(|name| directory.join(name).is_file())
                })
            }
        };

        let mut files = Vec::new();
        let mut links = Vec::new();
        let walk = ignore::WalkBuilder::new(root)
            .hidden(true)
            .require_git(false)
            .git_ignore(search.vcs_ignore_files)
            .git_global(search.vcs_ignore_files)
            .git_exclude(search.vcs_ignore_files)
            .filter_entry(filter)
            .build();
        for (index, entry) in walk.filter_map(Result::ok).enumerate() {
            if index >= search.max_entries {
                truncated.store(true, Ordering::Relaxed);
                break;
            }
            if entry.path_is_symlink() && entry.depth() > 0 {
                links.push(entry.into_path());
                continue;
            }
            let is_match = entry
                .file_type()
                .is_some_and(|file_type| file_type.is_file())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| file_names.iter().any(|file_name| file_name == name));
            if is_match {
                files.push(entry.into_path());
            }
        }

        FoundFiles {
            files,
            links,
            truncated: truncated.load(Ordering::Relaxed),
        }
    }
}

struct OsFile {
    inner: fs::File,
    version: i32,
}

impl File for OsFile {
    fn read_to_string(&mut self, buffer: &mut String) -> io::Result<()> {
        tracing::debug_span!("OsFile::read_to_string").in_scope(move || {
            // Reset the cursor to the starting position
            self.inner.rewind()?;
            // Read the file content
            self.inner.read_to_string(buffer)?;
            Ok(())
        })
    }

    fn set_content(&mut self, content: &[u8]) -> io::Result<()> {
        tracing::trace_span!("OsFile::set_content").in_scope(move || {
            // Truncate the file
            self.inner.set_len(0)?;
            // Reset the cursor to the starting position
            self.inner.rewind()?;
            // Write the byte slice
            self.inner.write_all(content)?;
            // new version stored
            self.version += 1;
            Ok(())
        })
    }

    fn file_version(&self) -> i32 {
        self.version
    }
}

/// The working directory, which the paths of the traversal that are below it are reported under.
struct ProjectFolder {
    /// The folder as it was given, and with its symbolic links resolved.
    paths: Option<(PathBuf, PathBuf)>,
}

impl ProjectFolder {
    fn new(folder: Option<&Path>) -> Self {
        Self {
            paths: folder.and_then(|folder| Some((folder.to_path_buf(), real_path(folder).ok()?))),
        }
    }

    /// `path` as an absolute path, without `.` and `..`.
    fn lexical(&self, path: &Path) -> PathBuf {
        match &self.paths {
            Some((folder, _)) => normalize_path(&folder.join(path)),
            None => normalize_path(path),
        }
    }

    /// Whether `path` is below the folder as it is written.
    fn contains(&self, path: &Path) -> bool {
        self.paths
            .as_ref()
            .is_some_and(|(folder, _)| self.lexical(path).starts_with(folder))
    }

    /// The real path that identifies `path`. A drive that can't resolve paths, like some RAM disks
    /// on Windows, identifies it by how it is written.
    fn real_path(&self, path: &Path) -> PathBuf {
        real_path(path).unwrap_or_else(|_| self.lexical(path))
    }

    /// The input `path`, below the folder if it is written with another path of the folder.
    fn input_path(&self, path: PathBuf) -> PathBuf {
        self.paths
            .as_ref()
            .and_then(|(folder, real_folder)| {
                let absolute = folder.join(&path);
                path_through_folder(&absolute, folder, real_folder, |path| real_path(path).ok())
            })
            .unwrap_or(path)
    }

    /// The path below the folder of the file whose real path is `real`, if it is there.
    fn path_in_folder(&self, real: &Path) -> Option<PathBuf> {
        let (folder, real_folder) = self.paths.as_ref()?;
        Some(folder.join(real.strip_prefix(real_folder).ok()?))
    }

    /// The path to report the input `path` by, if it is a link to a file that the context only
    /// accepts by the name of the link, e.g. in a store that names files by their content.
    fn path_of_named_link(
        &self,
        ctx: &dyn TraversalContext,
        path: &Path,
        file_type: FileType,
        real: &Path,
    ) -> Option<PathBuf> {
        if !file_type.is_file() || ctx.can_handle_file_name(real) || !path.is_symlink() {
            return None;
        }
        let real_parent = real_path(path.parent()?).ok();
        let in_folder = real_parent.and_then(|parent| self.path_in_folder(&parent));
        Some(in_folder.map_or_else(
            || path.to_path_buf(),
            |parent| parent.join(path.file_name().unwrap_or_default()),
        ))
    }

    /// The path to report a file by whose real path is `real` and that was reached by `path`:
    /// `path`, unless it is written as if the file were elsewhere. The settings of a file are found
    /// by its path as it is written, so for a file in the folder it has to be the one below the
    /// folder, and for another one it must not look like one below the folder.
    fn path_of_target(&self, path: PathBuf, real: &Path) -> PathBuf {
        match self.path_in_folder(real) {
            Some(in_folder) if self.lexical(&path) != in_folder => in_folder,
            None if self.contains(&path) => real.to_path_buf(),
            _ => path,
        }
    }
}

/// `path` without symbolic links, in the form of [FileSystem::canonicalize].
fn real_path(path: &Path) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    #[cfg(windows)]
    let canonical = match canonical
        .to_str()
        .and_then(|canonical| canonical.strip_prefix(r"\\?\"))
    {
        Some(stripped) if !stripped.starts_with("UNC") => PathBuf::from(stripped),
        _ => canonical,
    };
    Ok(canonical)
}

/// A file, folder or symbolic link that the traversal found.
struct Entry<'scope> {
    ctx: &'scope dyn TraversalContext,
    file_type: FileType,
    /// The path that it is reported by.
    path: PathBuf,
    /// The path with the symbolic links to its folder resolved, which identifies it however the
    /// traversal reached it. Only the inputs and the targets of links are resolved: the entries of
    /// a folder are below its real path.
    real_path: PathBuf,
    /// Its path through the symbolic link that its folder is behind, if it is behind one, which
    /// the ignore patterns for the link match.
    origin_path: Option<PathBuf>,
}

/// What the threads that read the folders leave for [LinkWalk].
#[derive(Default)]
struct Found<'scope> {
    /// The real path of the working directory.
    real_folder: Option<PathBuf>,
    /// The symbolic links, and the inputs that lead through one.
    links: Mutex<Vec<Entry<'scope>>>,
    /// The entries that are ignored by their path through a link, and those outside of the working
    /// directory, whose path is the one of an input or a link. Another link may lead to them.
    ignored: Mutex<Vec<Entry<'scope>>>,
}

impl<'scope> Found<'scope> {
    /// Keeps `entry`, which is ignored by its own path, if it is outside of the working directory.
    fn keep_ignored_outside(&self, entry: Entry<'scope>) {
        let mut folder = self.real_folder.iter();
        if !folder.any(|folder| entry.real_path.starts_with(folder)) {
            self.ignored.lock().push(entry);
        }
    }
}

pub(super) struct OsTraversalScope<'a, 'scope> {
    scope: &'a Scope<'scope>,
    project: &'a ProjectFolder,
    found: Arc<Found<'scope>>,
}

impl<'scope> OsTraversalScope<'_, 'scope> {
    /// Runs `func`, and then follows the symbolic links that it found, at most `links_max`.
    fn with(project: &ProjectFolder, links_max: usize, func: BoxedTraversal<'_, 'scope>) {
        let found = Arc::new(Found {
            real_folder: project.paths.as_ref().map(|(_, real)| real.clone()),
            ..Found::default()
        });
        scope(|scope| {
            func(&OsTraversalScope {
                scope,
                project,
                found: Arc::clone(&found),
            });
        });
        LinkWalk {
            project,
            found,
            folders: FxHashMap::default(),
            links_max,
        }
        .run();
    }
}

impl<'scope> TraversalScope<'scope> for OsTraversalScope<'_, 'scope> {
    fn evaluate(&self, ctx: &'scope dyn TraversalContext, path: PathBuf) {
        let file_type = match path.metadata() {
            Ok(meta) => meta.file_type(),
            Err(err) => {
                ctx.push_diagnostic(
                    IoError::from(err).with_file_path(path.to_string_lossy().to_string()),
                );
                return;
            }
        };
        let path = self.project.input_path(path);
        let real_path = self.project.real_path(&path);
        let in_folder = self.project.path_in_folder(&real_path);
        let lexical = self.project.lexical(&path);
        let through_link =
            self.project.contains(&path) && lexical != *in_folder.as_ref().unwrap_or(&real_path);
        if file_type.is_dir() && path.file_name().is_some_and(is_skipped_directory) {
            return;
        }
        let named_link = self
            .project
            .path_of_named_link(ctx, &path, file_type, &real_path);
        let entry = Entry {
            ctx,
            file_type,
            path: match (named_link, in_folder) {
                (Some(path), _) if !through_link => path,
                (None, Some(in_folder)) if !through_link && lexical != in_folder => in_folder,
                _ => path,
            },
            real_path,
            origin_path: None,
        };
        if through_link {
            self.found.links.lock().push(entry);
        } else {
            handle_any_file(self.scope, &self.found, entry);
        }
    }

    fn handle(&self, context: &'scope dyn TraversalContext, path: PathBuf) {
        self.scope.spawn(move |_| {
            context.handle_path(PgLSPath::new(path));
        });
    }
}

/// A link to a folder.
struct FolderLink {
    /// The path of the link.
    link: PathBuf,
    /// The path of the link with the links to its folder resolved. `None` for an input.
    real_link: Option<PathBuf>,
    /// The path that the folder is reported by.
    folder: PathBuf,
}

/// Follows the symbolic links of a traversal, one after the other, once everything that is
/// reachable without one was handled. So a file that is reached with and without a link has the
/// path without it, and the result doesn't depend on the order of the threads. The folder behind a
/// link is still read by all of them.
///
/// It ends: a folder is read once, by its real path, so each link is found once.
struct LinkWalk<'a, 'scope> {
    project: &'a ProjectFolder,
    found: Arc<Found<'scope>>,
    /// The folders that links lead to, by their real path, with the links to each.
    folders: FxHashMap<PathBuf, Vec<FolderLink>>,
    links_max: usize,
}

impl<'scope> LinkWalk<'_, 'scope> {
    fn run(mut self) {
        let mut links: VecDeque<Entry> = VecDeque::new();
        let mut followed = 0;
        loop {
            let mut new = std::mem::take(&mut *self.found.links.lock());
            // The threads find them in any order. The inputs come first.
            new.sort_by(|a, b| {
                (a.file_type.is_symlink(), &a.path).cmp(&(b.file_type.is_symlink(), &b.path))
            });
            links.extend(new);
            let Some(link) = links.pop_front() else {
                if self.retry_ignored() {
                    continue;
                }
                return;
            };
            if followed == self.links_max {
                self.report_limit(&link);
                return;
            }
            followed += 1;
            self.follow(link);
        }
    }

    fn report_limit(&self, first_left: &Entry) {
        first_left
            .ctx
            .push_diagnostic(Error::from(FileSystemDiagnostic {
                path: first_left.path.to_string_lossy().to_string(),
                error_kind: ErrorKind::TooManySymlinks(self.links_max),
                severity: Severity::Error,
            }));
    }

    /// Traverses the target of `link`, unless it was traversed already.
    fn follow(&mut self, link: Entry<'scope>) {
        let ctx = link.ctx;
        if !ctx.can_handle(&PgLSPath::new(link.path.clone())) {
            // An input that is ignored stays so.
            if link.file_type.is_symlink() {
                self.found.keep_ignored_outside(link);
            }
            return;
        }
        if let Some(origin_path) = &link.origin_path
            && !ctx.can_handle(&PgLSPath::new(origin_path))
        {
            self.found.ignored.lock().push(link);
            return;
        }
        let is_input = !link.file_type.is_symlink();
        let target = if is_input {
            // `path` leads through a link, but may not be one itself.
            Ok((link.path.clone(), link.file_type))
        } else {
            expand_symbolic_link(link.path.clone(), ctx)
        };
        let Ok((target_path, file_type)) = target else {
            return;
        };
        let real_path = self.project.real_path(&target_path);
        if !is_input
            && file_type.is_dir()
            && real_path.file_name().is_some_and(is_skipped_directory)
        {
            return;
        }
        let has_parent = target_path.components().any(|c| c == Component::ParentDir);
        let named_link = is_input.then(|| {
            self.project
                .path_of_named_link(ctx, &target_path, file_type, &real_path)
        });
        let path = if let Some(Some(path)) = named_link {
            path
        } else if is_input && !has_parent && self.project.path_in_folder(&real_path).is_none() {
            // The user named the folder like this, and configuration files are looked up there.
            target_path
        } else {
            self.project.path_of_target(target_path, &real_path)
        };
        if file_type.is_dir() {
            let links = self.folders.entry(real_path.clone()).or_default();
            links.push(FolderLink {
                link: link.path.clone(),
                real_link: (!is_input).then(|| link.real_path.clone()),
                folder: path.clone(),
            });
        }
        let target = Entry {
            ctx,
            file_type,
            path,
            real_path,
            // The link was checked above, so a file only has to be accepted by its own path.
            origin_path: file_type.is_dir().then_some(link.path),
        };
        scope(|scope| {
            if file_type.is_dir() {
                // The target itself only has to be accepted by the path of the link.
                handle_accepted(scope, &self.found, target);
            } else {
                handle_any_file(scope, &self.found, target);
            }
        });
    }

    /// Handles the entries that are ignored behind one link and not behind another one to the same
    /// folder, or to a folder above. Returns whether there was one.
    fn retry_ignored(&mut self) -> bool {
        let mut ignored = std::mem::take(&mut *self.found.ignored.lock());
        ignored.sort_by(|a, b| a.real_path.cmp(&b.real_path));
        let mut handled = false;
        let mut tried = 0;
        for entry in ignored {
            let Some((path, origin_path)) = self.accepting_link(&entry, &mut tried) else {
                if tried == self.links_max {
                    self.report_limit(&entry);
                    return handled;
                }
                self.kept_ignored(entry);
                continue;
            };
            handled = true;
            let entry = Entry {
                path,
                origin_path: Some(origin_path),
                ..entry
            };
            scope(|scope| handle_any_file(scope, &self.found, entry));
        }
        handled
    }

    /// Keeps `entry` for the links that are found later.
    fn kept_ignored(&self, entry: Entry<'scope>) {
        self.found.ignored.lock().push(entry);
    }

    /// The path of `entry` and its path through a link that isn't ignored, up to `links_max` tries.
    fn accepting_link(&self, entry: &Entry, tried: &mut usize) -> Option<(PathBuf, PathBuf)> {
        let accepts = |path: &Path| entry.ctx.can_handle(&PgLSPath::new(path));
        for (link, relative) in self.links_above(&entry.real_path) {
            // The first name of the link is the one that it was followed by. It has others if its
            // own folder is outside of the working directory and several links lead there.
            let others = link.real_link.iter().filter(|real| self.is_outside(real));
            let others = others.flat_map(|real| {
                self.links_above(real).filter_map(|(above, relative)| {
                    let name = above.folder.join(relative);
                    let is_other = name != link.link;
                    (is_other && Self::accepts_below(accepts, above, &above.link, relative))
                        .then_some(name)
                })
            });
            for name in std::iter::once(link.link.clone()).chain(others) {
                let origin_path = name.join(relative);
                if entry.origin_path.as_ref() == Some(&origin_path) {
                    continue;
                }
                if *tried == self.links_max {
                    return None;
                }
                *tried += 1;
                if Self::accepts_below(accepts, link, &name, relative) {
                    return Some((link.folder.join(relative), origin_path));
                }
            }
        }
        None
    }

    fn is_outside(&self, real: &Path) -> bool {
        self.project.path_in_folder(real).is_none()
    }

    /// The links to a folder above `real`, with the path from the folder to `real`.
    fn links_above<'a>(
        &'a self,
        real: &'a Path,
    ) -> impl Iterator<Item = (&'a FolderLink, &'a Path)> {
        real.ancestors()
            .filter_map(move |folder| {
                Some((self.folders.get(folder)?, real.strip_prefix(folder).ok()?))
            })
            .filter(|(_, relative)| {
                let mut between = relative.ancestors().skip(1);
                !between.any(|path| path.file_name().is_some_and(is_skipped_directory))
            })
            .flat_map(|(links, relative)| links.iter().map(move |link| (link, relative)))
    }

    /// Whether `accepts` the path `relative` in the folder behind `link`, called `name`, and the
    /// folders between them, each by its path through the link and by its own.
    fn accepts_below(
        accepts: impl Fn(&Path) -> bool,
        link: &FolderLink,
        name: &Path,
        relative: &Path,
    ) -> bool {
        relative
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .all(|path| accepts(&name.join(path)) && accepts(&link.folder.join(path)))
            && accepts(name)
    }
}

fn is_skipped_directory(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name))
}

/// Traverse a single directory
fn handle_dir<'scope>(scope: &Scope<'scope>, found: &Arc<Found<'scope>>, dir: &Entry<'scope>) {
    let (ctx, path) = (dir.ctx, &dir.path);
    let iter = match fs::read_dir(path) {
        Ok(iter) => iter,
        Err(err) => {
            ctx.push_diagnostic(IoError::from(err).with_file_path(path.display().to_string()));
            return;
        }
    };

    for entry in iter {
        match entry {
            Ok(entry) => handle_dir_entry(scope, found, &entry, dir),
            Err(err) => {
                ctx.push_diagnostic(IoError::from(err).with_file_path(path.display().to_string()));
            }
        }
    }
}

/// Traverse a single directory entry, scheduling any file to execute the context
/// handler and sub-directories for subsequent traversal
fn handle_dir_entry<'scope>(
    scope: &Scope<'scope>,
    found: &Arc<Found<'scope>>,
    entry: &DirEntry,
    dir: &Entry<'scope>,
) {
    let ctx = dir.ctx;
    let path = entry.path();
    let file_type = match entry.file_type() {
        Ok(file_type) => file_type,
        Err(err) => {
            ctx.push_diagnostic(
                IoError::from(err).with_file_path(path.to_string_lossy().to_string()),
            );
            return;
        }
    };
    // `file_type` is that of the entry itself, so a symbolic link isn't a file here, whatever its
    // name. If the file system doesn't tell the type (`DT_UNKNOWN`), `file_type()` stats the entry.
    if file_type.is_file() && !ctx.can_handle_file_name(&path) {
        return;
    }
    let file_name = entry.file_name();
    if file_type.is_dir() && is_skipped_directory(&file_name) {
        return;
    }
    let entry = Entry {
        ctx,
        file_type,
        path,
        real_path: dir.real_path.join(&file_name),
        // This is required to support ignore patterns to symbolic links.
        origin_path: dir
            .origin_path
            .as_ref()
            .map(|origin_path| origin_path.join(&file_name)),
    };
    handle_any_file(scope, found, entry);
}

fn handle_any_file<'scope>(
    scope: &Scope<'scope>,
    found: &Arc<Found<'scope>>,
    entry: Entry<'scope>,
) {
    let (ctx, file_type) = (entry.ctx, entry.file_type);
    if file_type.is_symlink() {
        found.links.lock().push(entry);
        return;
    }

    // Performing this check here let's us skip unsupported
    // files entirely, as well as silently ignore unsupported files when
    // doing a directory traversal, but printing an error message if the
    // user explicitly requests an unsupported file to be handled.
    if let Some(origin_path) = &entry.origin_path
        && !ctx.can_handle(&PgLSPath::new(origin_path))
    {
        found.ignored.lock().push(entry);
        return;
    }
    if !ctx.can_handle(&PgLSPath::new(&entry.path)) {
        found.keep_ignored_outside(entry);
        return;
    }
    // After the checks: a path that is ignored behind one link may not be ignored elsewhere.
    handle_accepted(scope, found, entry);
}

/// Reads a folder or stores a file that the context accepted, unless that happened before.
fn handle_accepted<'scope>(
    scope: &Scope<'scope>,
    found: &Arc<Found<'scope>>,
    entry: Entry<'scope>,
) {
    let (ctx, file_type) = (entry.ctx, entry.file_type);
    if !ctx.interner().intern_path(entry.real_path.clone()) {
        return;
    }

    if file_type.is_dir() {
        let found = Arc::clone(found);
        scope.spawn(move |scope| {
            handle_dir(scope, &found, &entry);
        });
        return;
    }

    if file_type.is_file() {
        scope.spawn(move |_| {
            ctx.store_path(PgLSPath::new(entry.path));
        });
        return;
    }

    ctx.push_diagnostic(Error::from(FileSystemDiagnostic {
        path: entry.path.to_string_lossy().to_string(),
        error_kind: ErrorKind::from(file_type),
        severity: Severity::Warning,
    }));
}

/// Indicates a symbolic link could not be expanded.
///
/// Has no fields, since the diagnostics are already generated inside
/// [follow_symbolic_link()] and the caller doesn't need to do anything except
/// an early return.
struct SymlinkExpansionError;

/// Expands symlinks by recursively following them up to [MAX_SYMLINK_DEPTH].
///
/// ## Returns
///
/// Returns a tuple where the first argument is the target path being pointed to
/// and the second argument is the target file type.
fn expand_symbolic_link(
    mut path: PathBuf,
    ctx: &dyn TraversalContext,
) -> Result<(PathBuf, FileType), SymlinkExpansionError> {
    let mut symlink_depth = 0;
    loop {
        symlink_depth += 1;
        if symlink_depth > MAX_SYMLINK_DEPTH {
            let path = path.to_string_lossy().to_string();
            ctx.push_diagnostic(Error::from(FileSystemDiagnostic {
                path: path.clone(),
                error_kind: ErrorKind::DeeplyNestedSymlinkExpansion(path),
                severity: Severity::Warning,
            }));
            return Err(SymlinkExpansionError);
        }

        let (target_path, target_file_type) = follow_symlink(&path, ctx)?;

        if target_file_type.is_symlink() {
            path = target_path;
            continue;
        }

        return Ok((target_path, target_file_type));
    }
}

fn follow_symlink(
    path: &Path,
    ctx: &dyn TraversalContext,
) -> Result<(PathBuf, FileType), SymlinkExpansionError> {
    let target_path = fs::read_link(path).map_err(|err| {
        ctx.push_diagnostic(IoError::from(err).with_file_path(path.to_string_lossy().to_string()));
        SymlinkExpansionError
    })?;

    // Make sure relative symlinks are resolved. `..` is relative to the real folder of the link,
    // but Windows applies it to the path as it is written, which can lead through another link.
    let target_path = match path.parent() {
        Some(parent) if target_path.components().any(|c| c == Component::ParentDir) => {
            real_path(parent)
                .unwrap_or_else(|_| parent.to_path_buf())
                .join(&target_path)
        }
        Some(parent) => parent.join(&target_path),
        None => target_path,
    };

    let target_file_type = match fs::symlink_metadata(&target_path) {
        Ok(meta) => meta.file_type(),
        Err(err) => {
            if err.kind() == IoErrorKind::NotFound {
                let path = path.to_string_lossy().to_string();
                ctx.push_diagnostic(Error::from(FileSystemDiagnostic {
                    path: path.clone(),
                    error_kind: ErrorKind::DereferencedSymlink(path),
                    severity: Severity::Warning,
                }));
            } else {
                ctx.push_diagnostic(
                    IoError::from(err).with_file_path(path.to_string_lossy().to_string()),
                );
            }
            return Err(SymlinkExpansionError);
        }
    };

    Ok((target_path, target_file_type))
}

impl From<FileType> for ErrorKind {
    fn from(_: FileType) -> Self {
        Self::UnknownFileType
    }
}

/// The lines git printed, or the first line of its error if it failed, e.g. for an unknown base.
/// An empty list would otherwise read as "no files".
fn git_output_lines(output: Output) -> io::Result<Vec<String>> {
    if !output.status.success() {
        // Outside a repository, `git diff` compares files (`--no-index`) and complains about the
        // options instead, e.g. "unknown option `staged'".
        if !is_in_git_repository() {
            return Err(io::Error::other(NotAGitRepository));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let error = stderr.lines().find(|line| !line.trim().is_empty());
        return Err(io::Error::other(format!(
            "git diff failed: {}",
            error.unwrap_or_default().trim()
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.to_string())
        .collect())
}

fn is_in_git_repository() -> bool {
    Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeSet;
    use std::os::unix::fs::symlink;

    use pgls_diagnostics::PrintDescription;

    use super::*;
    use crate::PathInterner;

    #[derive(Default)]
    struct Context {
        interner: PathInterner,
        found: Mutex<Vec<PathBuf>>,
        diagnostics: Mutex<Vec<(String, Severity)>>,
    }

    impl TraversalContext for Context {
        fn interner(&self) -> &PathInterner {
            &self.interner
        }

        fn push_diagnostic(&self, error: Error) {
            let text = PrintDescription(&error).to_string();
            self.diagnostics.lock().push((text, error.severity()));
        }

        fn can_handle(&self, _: &PgLSPath) -> bool {
            true
        }

        fn handle_path(&self, _: PgLSPath) {}

        fn store_path(&self, path: PgLSPath) {
            self.found.lock().push(path.to_path_buf());
        }

        fn evaluated_paths(&self) -> BTreeSet<PgLSPath> {
            BTreeSet::new()
        }
    }

    /// Stopping at the limit is an error, since files may be missing.
    #[test]
    fn the_limit_of_links_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let root = directory.join("project");
        fs::create_dir(&root).unwrap();
        for index in 0..4 {
            let file = directory.join(format!("{index}.sql"));
            fs::write(&file, "select 1;").unwrap();
            symlink(file, root.join(format!("link{index}"))).unwrap();
        }

        for (links_max, found, diagnostics) in [(4, 4, 0), (3, 3, 1), (0, 0, 1)] {
            let context = Context::default();
            OsTraversalScope::with(
                &ProjectFolder::new(Some(&root)),
                links_max,
                Box::new(|scope| scope.evaluate(&context, root.clone())),
            );
            assert_eq!(context.found.lock().len(), found);
            let reported = context.diagnostics.lock();
            assert_eq!(reported.len(), diagnostics, "{reported:?}");
            for (text, severity) in reported.iter() {
                assert_eq!(text, "Too many symbolic links");
                assert_eq!(*severity, Severity::Error);
            }
        }
    }
}
