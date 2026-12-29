//! Implementation of the [FileSystem] and related traits for the underlying OS filesystem
use super::{
    BoxedTraversal, ErrorKind, File, FileSystemDiagnostic, FindFiles, FoundFiles,
    NotAGitRepository, SKIPPED_DIRECTORIES, skips_directory,
};
use crate::fs::OpenOptions;
use crate::{
    FileSystem, PgLSPath, dir,
    fs::{TraversalContext, TraversalScope},
    normalize_path,
};
use oxc_resolver::{Resolution, ResolveError, ResolveOptions, Resolver};
use parking_lot::Mutex;
use pgls_diagnostics::{DiagnosticExt, Error, Severity, adapters::IoError};
use rayon::{Scope, scope};
use std::fs::{DirEntry, FileType};
use std::panic::AssertUnwindSafe;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    env, fs,
    io::{self, ErrorKind as IoErrorKind, Read, Seek, Write},
    path::{Path, PathBuf},
};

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
        OsTraversalScope::with(self, func);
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
        let canonical = std::fs::canonicalize(path)?;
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
            .arg("-z")
            .arg(format!("{base}...HEAD"))
            .output()?;

        git_output_paths(output)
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
            .arg("-z")
            .output()?;

        git_output_paths(output)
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

/// A file, folder or symbolic link that the traversal found.
struct Entry {
    /// The path that it is reported by.
    path: PathBuf,
    /// The path without symbolic links to its folder, which identifies it however it was reached.
    real_path: PathBuf,
    /// Its path through the symbolic link that led to it, which the ignore patterns for the link
    /// match.
    origin_path: Option<PathBuf>,
}

/// What the threads that read the folders leave for [OsTraversalScope::with].
#[derive(Default)]
struct Found<'scope> {
    links: Mutex<Vec<(&'scope dyn TraversalContext, Entry)>>,
    /// The inputs that lead through a symbolic link, with the type of their target.
    named_links: Mutex<Vec<(&'scope dyn TraversalContext, Entry, FileType)>>,
    /// Whether an entry was left out because of its [Entry::origin_path].
    ignored_by_link: AtomicBool,
}

pub(super) struct OsTraversalScope<'a, 'scope> {
    scope: &'a Scope<'scope>,
    fs: &'a OsFileSystem,
    found: Arc<Found<'scope>>,
}

impl<'scope> OsTraversalScope<'_, 'scope> {
    /// Runs `func`, and then follows the symbolic links that were found, one after the other. So a
    /// file that is also reachable without a link has that path. It ends, since each link is
    /// followed once.
    fn with(fs: &OsFileSystem, func: BoxedTraversal<'_, 'scope>) {
        let found = Arc::new(Found::default());
        scope(|scope| {
            func(&OsTraversalScope {
                scope,
                fs,
                found: Arc::clone(&found),
            })
        });
        for (ctx, entry, file_type) in std::mem::take(&mut *found.named_links.lock()) {
            scope(|scope| handle_any_file(scope, ctx, &found, entry, file_type));
        }
        loop {
            let mut links = std::mem::take(&mut *found.links.lock());
            if links.is_empty() {
                return;
            }
            // The threads find them in any order. A file outside of the project is only linted by a
            // path that starts in the project, so the relative links come first.
            links.sort_by_cached_key(|(_, link)| {
                let is_absolute = std::fs::read_link(&link.path).is_ok_and(|to| to.is_absolute());
                (is_absolute, link.path.clone())
            });
            for (ctx, link) in links {
                follow_link(fs, ctx, &found, link);
            }
        }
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
        let real_path = self.fs.real_path(&path);
        let in_project = self.fs.path_in_project(&real_path);
        let folder = self.fs.working_directory.as_deref();
        let absolute = normalize_path(&folder.unwrap_or(Path::new("")).join(&path));
        let is_behind_link = absolute != *in_project.as_ref().unwrap_or(&real_path);
        // It keeps the path that the user wrote, also for its settings.
        let entry = Entry {
            origin_path: is_behind_link.then(|| path.clone()),
            path,
            real_path,
        };
        if is_behind_link {
            self.found.named_links.lock().push((ctx, entry, file_type));
            return;
        }
        handle_any_file(self.scope, ctx, &self.found, entry, file_type);
    }

    fn handle(&self, context: &'scope dyn TraversalContext, path: PathBuf) {
        self.scope.spawn(move |_| {
            context.handle_path(PgLSPath::new(path));
        });
    }
}

impl OsFileSystem {
    /// `path` without symbolic links, or as it is on a drive that can't resolve it.
    fn real_path(&self, path: &Path) -> PathBuf {
        self.canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
    }

    /// The path below the working directory of the file at `real_path`, if it is there. The
    /// settings of a file are found by this path.
    fn path_in_project(&self, real_path: &Path) -> Option<PathBuf> {
        let folder = self.working_directory.as_deref()?;
        let relative = real_path.strip_prefix(self.real_path(folder)).ok()?;
        Some(folder.join(relative))
    }
}

fn is_skipped_directory(path: &Path) -> bool {
    path.file_name()
        .and_then(|file_name| file_name.to_str())
        .is_some_and(|file_name| SKIPPED_DIRECTORIES.contains(&file_name))
}

/// Traverse a single directory
fn handle_dir<'scope>(
    scope: &Scope<'scope>,
    ctx: &'scope dyn TraversalContext,
    found: &Arc<Found<'scope>>,
    dir: &Entry,
) {
    let path = &dir.path;
    if is_skipped_directory(path) {
        return;
    }
    let iter = match fs::read_dir(path) {
        Ok(iter) => iter,
        Err(err) => {
            ctx.push_diagnostic(IoError::from(err).with_file_path(path.display().to_string()));
            return;
        }
    };

    for entry in iter {
        match entry {
            Ok(entry) => handle_dir_entry(scope, ctx, found, &entry, dir),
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
    ctx: &'scope dyn TraversalContext,
    found: &Arc<Found<'scope>>,
    entry: &DirEntry,
    dir: &Entry,
) {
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
    let name = entry.file_name();
    let entry = Entry {
        path,
        real_path: dir.real_path.join(&name),
        origin_path: dir.origin_path.as_ref().map(|origin| origin.join(&name)),
    };
    handle_any_file(scope, ctx, found, entry, file_type);
}

fn handle_any_file<'scope>(
    scope: &Scope<'scope>,
    ctx: &'scope dyn TraversalContext,
    found: &Arc<Found<'scope>>,
    entry: Entry,
    file_type: FileType,
) {
    if file_type.is_symlink() {
        found.links.lock().push((ctx, entry));
        return;
    }

    // Performing this check here let's us skip unsupported
    // files entirely, as well as silently ignore unsupported files when
    // doing a directory traversal, but printing an error message if the
    // user explicitly requests an unsupported file to be handled.
    if !ctx.can_handle(&PgLSPath::new(
        entry.origin_path.as_ref().unwrap_or(&entry.path),
    )) {
        if entry.origin_path.is_some() {
            found.ignored_by_link.store(true, Ordering::Relaxed);
        }
        return;
    }

    if file_type.is_dir() {
        // A folder behind a link can be read again behind another one, which ignores other files.
        if entry.origin_path.is_none() && !ctx.interner().intern_path(entry.real_path.clone()) {
            return;
        }
        let found = Arc::clone(found);
        scope.spawn(move |scope| handle_dir(scope, ctx, &found, &entry));
        return;
    }

    if file_type.is_file() {
        if ctx.interner().intern_path(entry.real_path) {
            ctx.store_path(PgLSPath::new(entry.path));
        }
        return;
    }

    ctx.push_diagnostic(Error::from(FileSystemDiagnostic {
        path: entry.path.to_string_lossy().to_string(),
        error_kind: ErrorKind::from(file_type),
        severity: Severity::Warning,
    }));
}

/// The path to report the target of `link` by, which is outside of the project: as the link writes
/// it, if that leads to `real_path`. Windows applies a `..` in it to the path as it is written.
fn path_through_links(fs: &OsFileSystem, link: &Path, real_path: &Path) -> PathBuf {
    let mut path = link.to_path_buf();
    // A link can lead to another one. Longer chains than this are reported by the real path.
    for _ in 0..3 {
        if let (Some(folder), Ok(target)) = (path.parent(), std::fs::read_link(&path)) {
            path = folder.join(target);
        }
    }
    if !path.is_symlink() && fs.real_path(&path) == real_path {
        path
    } else {
        real_path.to_path_buf()
    }
}

/// Traverses the target of `link`, unless it was traversed already.
fn follow_link<'scope>(
    fs: &OsFileSystem,
    ctx: &'scope dyn TraversalContext,
    found: &Arc<Found<'scope>>,
    link: Entry,
) {
    if !ctx.can_handle(&PgLSPath::new(&link.path))
        || !ctx.interner().intern_path(link.real_path.clone())
    {
        return;
    }
    // By its real path: Windows applies the `..` of a relative link to the path as it is written.
    let file_type = match link.real_path.metadata() {
        Ok(meta) => meta.file_type(),
        Err(err) => {
            let path = link.path.to_string_lossy().to_string();
            ctx.push_diagnostic(if err.kind() == IoErrorKind::NotFound {
                Error::from(FileSystemDiagnostic {
                    path: path.clone(),
                    error_kind: ErrorKind::DereferencedSymlink(path),
                    severity: Severity::Warning,
                })
            } else {
                IoError::from(err).with_file_path(path)
            });
            return;
        }
    };
    let real_path = fs.real_path(&link.real_path);
    let is_dir = file_type.is_dir();
    if is_dir && !ctx.interner().intern_path(real_path.clone()) {
        return;
    }
    let target = Entry {
        path: fs
            .path_in_project(&real_path)
            .unwrap_or_else(|| path_through_links(fs, &link.path, &real_path)),
        real_path: real_path.clone(),
        origin_path: is_dir.then_some(link.path),
    };
    found.ignored_by_link.store(false, Ordering::Relaxed);
    scope(|scope| handle_any_file(scope, ctx, found, target, file_type));
    if is_dir && found.ignored_by_link.load(Ordering::Relaxed) {
        ctx.interner().forget_path(&real_path);
    }
}

impl From<FileType> for ErrorKind {
    fn from(_: FileType) -> Self {
        Self::UnknownFileType
    }
}

/// The paths git printed with `-z`, or the first line of its error if it failed, e.g. for an unknown
/// base. An empty list would otherwise read as "no files". Without `-z`, git quotes the paths that
/// aren't ASCII, like `"\303\244.sql"` for `ä.sql`.
fn git_output_paths(output: Output) -> io::Result<Vec<String>> {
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
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

fn is_in_git_repository() -> bool {
    Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .output()
        .is_ok_and(|output| output.status.success())
}
