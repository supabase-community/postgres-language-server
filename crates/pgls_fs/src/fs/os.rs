//! Implementation of the [FileSystem] and related traits for the underlying OS filesystem
use super::{
    BoxedTraversal, ErrorKind, File, FileSystemDiagnostic, FindFiles, FoundFiles,
    NotAGitRepository, SKIPPED_DIRECTORIES, skips_directory,
};
use crate::fs::OpenOptions;
use crate::{
    FileSystem, PgLSPath, dir,
    fs::{TraversalContext, TraversalScope},
    path::normalize_path,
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

const MAX_SYMLINK_DEPTH: u8 = 3;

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
        OsTraversalScope::with(ProjectFolder::new(folder), func);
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

    /// The path to report the target of a symbolic link by, whose real path is `real`: `path`,
    /// which is made of the link and its target, unless the target is below the folder and `path`
    /// doesn't say so, e.g. because the link has the path of the folder through another link. The
    /// settings of a file are found by its path, so it has to be the one below the folder.
    fn path_of_target(&self, path: PathBuf, real: &Path) -> PathBuf {
        let Some((folder, real_folder)) = &self.paths else {
            return path;
        };
        let Ok(relative) = real.strip_prefix(real_folder) else {
            return path;
        };
        let in_folder = folder.join(relative);
        if normalize_path(&folder.join(&path)) == in_folder {
            path
        } else {
            in_folder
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
struct Entry {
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

/// The symbolic links that the traversal found and didn't follow yet.
type Links<'scope> = Mutex<Vec<(&'scope dyn TraversalContext, Entry)>>;

pub(super) struct OsTraversalScope<'a, 'scope> {
    scope: &'a Scope<'scope>,
    links: Arc<Links<'scope>>,
}

impl<'scope> OsTraversalScope<'_, 'scope> {
    /// Runs `func`, and then follows the symbolic links that it found, until no link leads to a
    /// folder that wasn't traversed. The links wait, so that a file that is reached with and
    /// without a link always has the path without it. Each round follows links that no round
    /// followed before, so there are at most as many rounds as links.
    fn with(project: ProjectFolder, func: BoxedTraversal<'_, 'scope>) {
        let links = Arc::new(Links::default());
        scope(|scope| {
            func(&OsTraversalScope {
                scope,
                links: Arc::clone(&links),
            });
        });
        loop {
            let mut found = std::mem::take(&mut *links.lock());
            if found.is_empty() {
                return;
            }
            // The threads find them in any order.
            found.sort_by(|(_, a), (_, b)| a.path.cmp(&b.path));
            scope(|scope| {
                for (ctx, link) in found {
                    follow_link(scope, ctx, &links, &project, link);
                }
            });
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
        let entry = Entry {
            real_path: real_path(&path).unwrap_or_else(|_| path.clone()),
            path,
            origin_path: None,
        };
        handle_any_file(self.scope, ctx, &self.links, entry, file_type);
    }

    fn handle(&self, context: &'scope dyn TraversalContext, path: PathBuf) {
        self.scope.spawn(move |_| {
            context.handle_path(PgLSPath::new(path));
        });
    }
}

/// Traverse a single directory
fn handle_dir<'scope>(
    scope: &Scope<'scope>,
    ctx: &'scope dyn TraversalContext,
    links: &Arc<Links<'scope>>,
    dir: &Entry,
) {
    let path = &dir.path;
    if path
        .file_name()
        .and_then(|file_name| file_name.to_str())
        .is_some_and(|file_name| SKIPPED_DIRECTORIES.contains(&file_name))
    {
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
            Ok(entry) => handle_dir_entry(scope, ctx, links, &entry, dir),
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
    links: &Arc<Links<'scope>>,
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
    let file_name = entry.file_name();
    let real_path = dir.real_path.join(&file_name);
    // `file_type` is that of the entry itself, so a symbolic link isn't a file here, whatever its
    // name. If the file system doesn't tell the type (`DT_UNKNOWN`), `file_type()` stats the entry.
    if file_type.is_file() && !ctx.can_handle_file_name(&path) {
        // Still counts as seen, for the symbolic links to it.
        ctx.interner().intern_path(real_path);
        return;
    }
    let entry = Entry {
        path,
        real_path,
        // This is required to support ignore patterns to symbolic links.
        origin_path: dir
            .origin_path
            .as_ref()
            .map(|origin_path| origin_path.join(&file_name)),
    };
    handle_any_file(scope, ctx, links, entry, file_type);
}

fn handle_any_file<'scope>(
    scope: &Scope<'scope>,
    ctx: &'scope dyn TraversalContext,
    links: &Arc<Links<'scope>>,
    entry: Entry,
    file_type: FileType,
) {
    if file_type.is_symlink() {
        if ctx.interner().intern_path(entry.real_path.clone()) {
            links.lock().push((ctx, entry));
        }
        return;
    }

    // Performing this check here let's us skip unsupported
    // files entirely, as well as silently ignore unsupported files when
    // doing a directory traversal, but printing an error message if the
    // user explicitly requests an unsupported file to be handled.
    // This check also works for symbolic links.
    if let Some(origin_path) = &entry.origin_path
        && !ctx.can_handle(&PgLSPath::new(origin_path))
    {
        return;
    }
    // A folder behind a symbolic link only has to be accepted by the path of the link.
    let is_dir_behind_link = entry.origin_path.is_some() && file_type.is_dir();
    if !is_dir_behind_link && !ctx.can_handle(&PgLSPath::new(&entry.path)) {
        return;
    }

    // After the checks: a path that is ignored behind one link may not be ignored elsewhere.
    if !ctx.interner().intern_path(entry.real_path.clone()) {
        return;
    }

    if file_type.is_dir() {
        let links = Arc::clone(links);
        scope.spawn(move |scope| {
            handle_dir(scope, ctx, &links, &entry);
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

/// Traverses the target of the symbolic link `link`, unless it was traversed already.
fn follow_link<'scope>(
    scope: &Scope<'scope>,
    ctx: &'scope dyn TraversalContext,
    links: &Arc<Links<'scope>>,
    project: &ProjectFolder,
    link: Entry,
) {
    let paths = std::iter::once(&link.path).chain(&link.origin_path);
    if !paths.map(PgLSPath::new).all(|path| ctx.can_handle(&path)) {
        return;
    }
    let Ok((target_path, file_type)) = expand_symbolic_link(link.path.clone(), ctx) else {
        return;
    };
    let real_path = real_path(&target_path).unwrap_or_else(|_| target_path.clone());
    let path = project.path_of_target(target_path, &real_path);
    if !file_type.is_dir() {
        let target = Entry {
            path,
            real_path,
            // The checks above were of the link, the one of the file is of its own path.
            origin_path: None,
        };
        handle_any_file(scope, ctx, links, target, file_type);
        return;
    }

    if !ctx.interner().intern_path(real_path.clone()) {
        return;
    }
    let target = Entry {
        path,
        real_path,
        origin_path: Some(link.path),
    };
    let links = Arc::clone(links);
    scope.spawn(move |scope| {
        handle_dir(scope, ctx, &links, &target);
    });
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

    // Make sure relative symlinks are resolved:
    let target_path = path
        .parent()
        .map(|parent_dir| parent_dir.join(&target_path))
        .unwrap_or(target_path);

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
