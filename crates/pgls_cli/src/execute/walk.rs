use super::config::ExecutionConfig;
use super::process_file::{FileStatus, Message, process_file};
use crate::commands::check::check_database_connection;
use crate::execute::diagnostics::{PanicDiagnostic, SkippedDiagnostic};
use crate::reporter::terminal::render_diagnostic;
use crate::reporter::{Report, ReportConfig, ReportMode, TraversalData};
use crate::{CliDiagnostic, CliSession};
use crossbeam::channel::{Receiver, Sender, unbounded};
use pgls_console::LogLevel;
use pgls_diagnostics::{DiagnosticExt, DiagnosticTags, Error, Severity, SharedSourceCode};
use pgls_fs::{FileSystem, PathInterner, PgLSPath};
use pgls_fs::{TraversalContext, TraversalScope};
use pgls_workspace::Workspace;
use pgls_workspace::features::diagnostics::CONNECTION_CHECK_PATHS_MAX;
use pgls_workspace::workspace::{IsPathIgnoredParams, ProjectKey};
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::AtomicU32;
use std::sync::{PoisonError, RwLock};
use std::{
    env::current_dir,
    ffi::OsString,
    panic::catch_unwind,
    path::{Path, PathBuf},
    sync::{
        Once,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) fn traverse(
    session: &mut CliSession,
    config: &ExecutionConfig,
    mut inputs: Vec<OsString>,
) -> Result<Report, CliDiagnostic> {
    init_thread_pool();

    if inputs.is_empty() && !config.is_vcs_targeted() {
        match current_dir() {
            Ok(current_dir) => inputs.push(current_dir.into_os_string()),
            Err(err) => return Err(CliDiagnostic::io_error(err)),
        }
    }

    // The workers render the diagnostics for the terminal reporter as they go, unless the
    // console can't print colors as bytes, e.g. on the legacy Windows console.
    let prerender = config
        .report_config()
        .filter(|report| report.mode == ReportMode::Terminal)
        .and_then(|report| {
            let colors = session.console().byte_colors(LogLevel::Error)?;
            Some(Prerender {
                colors,
                report: report.clone(),
            })
        });

    let (sender, receiver) = unbounded();

    let changed = AtomicUsize::new(0);
    let unchanged = AtomicUsize::new(0);
    let skipped = AtomicUsize::new(0);

    let fs = &**session.fs();
    let workspace = session.workspace();
    let project_key = session.project_key();

    let max_diagnostics = config.max_diagnostics();

    let printer = DiagnosticsPrinter::new(max_diagnostics);

    let (traversed, (diagnostics, rendered)) = thread::scope(|s| {
        let handler = thread::Builder::new()
            .name(String::from("pgls::console"))
            .spawn_scoped(s, || printer.run(receiver))
            .map_err(CliDiagnostic::io_error)?;

        // The traversal context is scoped to ensure all the channels it
        // contains are properly closed once the traversal finishes
        let traversed = traverse_inputs(
            fs,
            inputs,
            &TraversalOptions {
                fs,
                workspace,
                project_key,
                config,
                interner: PathInterner::default(),
                changed: &changed,
                unchanged: &unchanged,
                skipped: &skipped,
                messages: sender,
                evaluated_paths: RwLock::default(),
                printer: &printer,
                prerender: prerender.as_ref(),
            },
        );
        // wait for the main thread to finish; a panic of the console thread goes on here
        let diagnostics = handler
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));

        Ok::<_, CliDiagnostic>((traversed?, diagnostics))
    })?;
    let Traversed {
        duration,
        evaluated_paths,
        database_errors,
    } = traversed;

    let changed = changed.load(Ordering::Relaxed);
    let unchanged = unchanged.load(Ordering::Relaxed);
    let skipped = skipped.load(Ordering::Relaxed);
    let suggested_fixes_skipped = printer.skipped_fixes();
    let fixable_diagnostics = printer.fixable_diagnostics.load(Ordering::Relaxed);
    let diagnostics_not_printed = printer.not_printed_diagnostics();
    let errors = printer.errors.load(Ordering::Relaxed);
    let warnings = printer.warnings.load(Ordering::Relaxed);
    let infos = printer.infos.load(Ordering::Relaxed);

    let traversal = TraversalData {
        evaluated_paths,
        changed,
        unchanged,
        skipped,
        suggested_fixes_skipped,
        fixable_diagnostics,
        writes: config.allows_writes(),
        workspace_root: session.fs().working_directory(),
        vcs_targeted: config.is_vcs_targeted(),
    };

    let mut report = Report::new(
        diagnostics,
        duration,
        diagnostics_not_printed,
        Some(traversal),
    );
    // The diagnostics beyond `--max-diagnostics` aren't printed, but still decide the exit code.
    report.errors = errors;
    report.warnings = warnings;
    report.infos = infos;
    report.rendered = rendered;
    for error in database_errors.into_iter().rev() {
        report.prepend_diagnostic(error);
    }
    Ok(report)
}

/// This function will setup the global Rayon thread pool the first time it's called
///
/// It assigns friendly debug names to the threads of the pool, and gives them the stack size of
/// the workspace's threads.
fn init_thread_pool() {
    static INIT_ONCE: Once = Once::new();
    INIT_ONCE.call_once(|| {
        // Fails only if a global pool exists already, which the traversal then uses.
        if let Err(error) = rayon::ThreadPoolBuilder::new()
            .thread_name(|index| format!("pgls::worker_{index}"))
            .stack_size(crate::WORKER_STACK_SIZE_BYTES)
            .build_global()
        {
            tracing::warn!("failed to initialize the global thread pool: {error}");
        }
    });
}

struct Traversed {
    /// How long collecting and handling the files took, without the check of the connection.
    duration: Duration,
    evaluated_paths: BTreeSet<PgLSPath>,
    /// Why the configured databases can't be used.
    database_errors: Vec<Error>,
}

/// Initiate the filesystem traversal tasks with the provided input paths and
/// run it to completion. Fails before it handles any file if the check of the database connection
/// fails; a database that can't be reached is no failure of the check.
fn traverse_inputs(
    fs: &dyn FileSystem,
    inputs: Vec<OsString>,
    ctx: &TraversalOptions,
) -> Result<Traversed, CliDiagnostic> {
    let start = Instant::now();
    fs.traversal(Box::new(move |scope: &dyn TraversalScope| {
        for input in inputs {
            scope.evaluate(ctx, PathBuf::from(input));
        }
    }));

    let paths = ctx.evaluated_paths();
    let collecting = start.elapsed();

    let database_errors = if ctx.config.checks_connection(!paths.is_empty()) {
        // Without a file, every database is checked.
        let folders = (!paths.is_empty()).then(|| one_path_per_folder(&paths));
        check_database_connection(ctx.workspace, ctx.project_key, folders)?
    } else {
        Vec::new()
    };

    let start = Instant::now();
    fs.traversal(Box::new(|scope: &dyn TraversalScope| {
        for path in &paths {
            scope.handle(ctx, path.to_path_buf());
        }
    }));

    Ok(Traversed {
        duration: collecting + start.elapsed(),
        evaluated_paths: ctx.evaluated_paths(),
        database_errors,
    })
}

/// One of `paths` per folder. The files of a folder share their configuration file, so these use
/// the same databases as `paths`. With too many folders, it returns one path more than the check
/// of the connection resolves, so that the check logs it and covers every database.
fn one_path_per_folder(paths: &BTreeSet<PgLSPath>) -> Vec<PgLSPath> {
    let mut folders = HashSet::new();
    paths
        .iter()
        .filter(|path| folders.insert(path.parent()))
        .take(CONNECTION_CHECK_PATHS_MAX + 1)
        .cloned()
        .collect()
}

struct DiagnosticsPrinter {
    /// The maximum number of diagnostics the console thread is allowed to print
    max_diagnostics: u32,
    /// Count of diagnostics that exceeded max_diagnostics and weren't printed
    not_printed_diagnostics: AtomicU32,
    printed_diagnostics: AtomicU32,
    total_skipped_suggested_fixes: AtomicU32,
    /// Count of the diagnostics that have a fix, printed or not
    fixable_diagnostics: AtomicU32,
    /// Count of the errors, printed or not
    errors: AtomicU32,
    /// Count of the warnings, printed or not
    warnings: AtomicU32,
    /// Count of the information and hint diagnostics, printed or not
    infos: AtomicU32,
}

/// How the workers render the diagnostics for the terminal reporter.
struct Prerender {
    /// Whether to render the colors as escape codes.
    colors: bool,
    report: ReportConfig,
}

impl DiagnosticsPrinter {
    fn new(max_diagnostics: u32) -> Self {
        Self {
            max_diagnostics,
            not_printed_diagnostics: AtomicU32::new(0),
            printed_diagnostics: AtomicU32::new(0),
            total_skipped_suggested_fixes: AtomicU32::new(0),
            fixable_diagnostics: AtomicU32::new(0),
            errors: AtomicU32::new(0),
            warnings: AtomicU32::new(0),
            infos: AtomicU32::new(0),
        }
    }

    /// Counts a diagnostic towards the errors, warnings or infos, whether it is printed or not.
    fn count_severity(&self, severity: Severity) {
        match severity {
            Severity::Error | Severity::Fatal => self.errors.fetch_add(1, Ordering::Relaxed),
            Severity::Warning => self.warnings.fetch_add(1, Ordering::Relaxed),
            Severity::Hint | Severity::Information => self.infos.fetch_add(1, Ordering::Relaxed),
        };
    }

    fn not_printed_diagnostics(&self) -> u32 {
        self.not_printed_diagnostics.load(Ordering::Relaxed)
    }

    fn skipped_fixes(&self) -> u32 {
        self.total_skipped_suggested_fixes.load(Ordering::Relaxed)
    }

    /// Claims one of the `max_diagnostics` diagnostics to print, and returns whether it got one.
    /// Workers claim them concurrently, so exactly `max_diagnostics` are printed.
    fn should_store(&self) -> bool {
        let should_print = self
            .printed_diagnostics
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |printed| {
                (printed < self.max_diagnostics).then_some(printed + 1)
            })
            .is_ok();
        if !should_print {
            self.not_printed_diagnostics.fetch_add(1, Ordering::Relaxed);
        }

        should_print
    }

    /// Counts the diagnostics of `msg`, and passes those to print to `store`, with their file.
    /// Returns the messages that aren't diagnostics.
    fn accept(&self, msg: Message, mut store: impl FnMut(Error)) -> Option<Message> {
        match msg {
            Message::SkippedFixes {
                skipped_suggested_fixes,
            } => {
                self.total_skipped_suggested_fixes
                    .fetch_add(skipped_suggested_fixes, Ordering::Relaxed);
                None
            }
            Message::Error(err) => {
                self.count_severity(err.severity());
                if self.should_store() {
                    store(err);
                }
                None
            }
            Message::Diagnostics {
                name,
                content,
                diagnostics: diag_list,
                skipped_diagnostics,
            } => {
                self.not_printed_diagnostics
                    .fetch_add(skipped_diagnostics, Ordering::Relaxed);

                // One copy of the file and one line index for all its diagnostics.
                let source_code = SharedSourceCode::new(content);
                for diag in diag_list {
                    self.count_severity(diag.severity());
                    if diag.tags().contains(DiagnosticTags::FIXABLE) {
                        self.fixable_diagnostics.fetch_add(1, Ordering::Relaxed);
                    }
                    if self.should_store() {
                        store(
                            diag.with_file_path(&name)
                                .with_file_source_code(&source_code),
                        );
                    }
                }
                None
            }
            msg @ Message::Rendered(_) => Some(msg),
        }
    }

    /// Counts the diagnostics of `msg` on the worker that sends it, and renders those to print
    /// for the terminal reporter, so the console thread only collects bytes. The limit and the
    /// level apply before rendering, so only the diagnostics that are printed are rendered.
    fn prerender(&self, prerender: &Prerender, msg: Message) -> Message {
        let mut bytes = Vec::new();
        match self.accept(msg, |diagnostic| {
            if prerender.report.should_emit(&diagnostic) {
                render_diagnostic(&mut bytes, prerender.colors, &diagnostic);
            }
        }) {
            Some(msg) => msg,
            None => Message::Rendered(bytes),
        }
    }

    /// Collects the messages of the workers: the diagnostics to print, and the bytes of the
    /// diagnostics that the workers rendered.
    fn run(&self, receiver: Receiver<Message>) -> (Vec<Error>, Vec<u8>) {
        let mut diagnostics = vec![];
        let mut rendered = vec![];

        while let Ok(msg) = receiver.recv() {
            if let Some(Message::Rendered(bytes)) =
                self.accept(msg, |diagnostic| diagnostics.push(diagnostic))
            {
                rendered.extend_from_slice(&bytes);
            }
        }

        (diagnostics, rendered)
    }
}

/// Context object shared between directory traversal tasks
pub(crate) struct TraversalOptions<'ctx, 'app> {
    /// Shared instance of [FileSystem]
    pub(crate) fs: &'app dyn FileSystem,
    /// Instance of [Workspace] used by this instance of the CLI
    pub(crate) workspace: &'ctx dyn Workspace,
    /// The project that every file of the traversal belongs to
    pub(crate) project_key: ProjectKey,
    /// Determines how the files should be processed
    pub(crate) config: &'ctx ExecutionConfig,
    /// File paths interner cache used by the filesystem traversal
    interner: PathInterner,
    /// Shared atomic counter storing the number of changed files
    changed: &'ctx AtomicUsize,
    /// Shared atomic counter storing the number of unchanged files
    unchanged: &'ctx AtomicUsize,
    /// Shared atomic counter storing the number of unchanged files
    /// Shared atomic counter storing the number of skipped files
    skipped: &'ctx AtomicUsize,
    /// Channel sending messages to the display thread
    pub(crate) messages: Sender<Message>,

    /// List of paths that should be processed
    pub(crate) evaluated_paths: RwLock<BTreeSet<PgLSPath>>,
    /// Counts the diagnostics of the messages, and limits those to print
    printer: &'ctx DiagnosticsPrinter,
    /// Whether to render the diagnostics on the worker that sends them
    prerender: Option<&'ctx Prerender>,
}

impl TraversalOptions<'_, '_> {
    pub(crate) fn increment_changed(&self, path: &PgLSPath) {
        self.changed.fetch_add(1, Ordering::Relaxed);
        let mut evaluated_paths = self
            .evaluated_paths
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // `was_written` is part of the order, so the written path doesn't replace the stored one.
        evaluated_paths.remove(&PgLSPath::new(path.as_path()));
        evaluated_paths.insert(path.to_written());
    }
    pub(crate) fn increment_unchanged(&self) {
        self.unchanged.fetch_add(1, Ordering::Relaxed);
    }

    /// Send a message to the display thread
    pub(crate) fn push_message(&self, msg: impl Into<Message>) {
        let msg = msg.into();
        let msg = match self.prerender {
            Some(prerender) => self.printer.prerender(prerender, msg),
            None => msg,
        };
        self.messages.send(msg).ok();
    }

    /// Skips the file at `path` for `--skip-errors` because of its syntax errors: reports that it
    /// skipped the file instead of its diagnostics. The file counts as processed, so a run that
    /// skips every file succeeds.
    pub(crate) fn skip_file(&self, path: &Path) -> FileStatus {
        self.push_message(SkippedDiagnostic.with_file_path(path.display().to_string()));
        FileStatus::Unchanged
    }
}

impl TraversalContext for TraversalOptions<'_, '_> {
    fn interner(&self) -> &PathInterner {
        &self.interner
    }

    fn evaluated_paths(&self) -> BTreeSet<PgLSPath> {
        self.evaluated_paths
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn push_diagnostic(&self, error: Error) {
        self.push_message(error);
    }

    fn can_handle(&self, pgls_path: &PgLSPath) -> bool {
        let path = pgls_path.as_path();

        // Each check stats the path, so the one that most paths pass comes first.
        if (self.can_handle_file_name(path) && self.fs.path_is_file(path))
            || self.fs.path_is_dir(path)
            || self.fs.path_is_symlink(path)
        {
            // handle:
            // - SQL files
            // - directories
            // - symlinks
            // - unresolved symlinks
            //   e.g `symlink/subdir` where symlink points to a directory that includes `subdir`.
            //   Note that `symlink/subdir` is not an existing file.
            let can_handle = !self
                .workspace
                .is_path_ignored(IsPathIgnoredParams {
                    project_key: self.project_key,
                    pgls_path: pgls_path.clone(),
                })
                .unwrap_or_else(|err| {
                    self.push_diagnostic(err.into());
                    false
                });
            return can_handle;
        }

        // bail on other files, and on fifo and socket files
        false
    }

    fn can_handle_file_name(&self, path: &Path) -> bool {
        path.extension()
            .is_some_and(|ext| ext == "sql" || ext == "pg")
    }

    fn handle_path(&self, path: PgLSPath) {
        handle_file(self, &path)
    }

    fn store_path(&self, path: PgLSPath) {
        self.evaluated_paths
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(PgLSPath::new(path.as_path()));
    }
}

/// This function wraps the [process_file] function implementing the traversal
/// in a [catch_unwind] block and emit diagnostics in case of error (either the
/// traversal function returns Err or panics)
fn handle_file(ctx: &TraversalOptions, path: &PgLSPath) {
    match catch_unwind(move || process_file(ctx, path)) {
        Ok(Ok(FileStatus::Changed)) => {
            ctx.increment_changed(path);
        }
        Ok(Ok(FileStatus::Unchanged)) => {
            ctx.increment_unchanged();
        }
        Ok(Ok(FileStatus::Message(msg))) => {
            ctx.increment_unchanged();
            ctx.push_message(msg);
        }
        Ok(Err(err)) => {
            ctx.increment_unchanged();
            ctx.skipped.fetch_add(1, Ordering::Relaxed);
            ctx.push_message(err);
        }
        Err(err) => {
            let message = match err.downcast::<String>() {
                Ok(msg) => format!("processing panicked: {msg}"),
                Err(err) => match err.downcast::<&'static str>() {
                    Ok(msg) => format!("processing panicked: {msg}"),
                    Err(_) => String::from("processing panicked"),
                },
            };

            ctx.push_message(
                PanicDiagnostic { message }.with_file_path(path.display().to_string()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One path per folder, also when the files of a folder aren't next to each other in the order
    /// of the paths.
    #[test]
    fn the_connection_check_gets_one_path_per_folder() {
        let paths = ["/r/a.sql", "/r/b/a.sql", "/r/b/b.sql", "/r/c.sql"].map(PgLSPath::new);
        let folders = one_path_per_folder(&BTreeSet::from(paths));
        assert_eq!(folders, ["/r/a.sql", "/r/b/a.sql"].map(PgLSPath::new));
    }

    /// Past the limit, the check of the connection gets too many paths, so it covers every
    /// database, but never more than one too many.
    #[test]
    fn the_paths_of_the_connection_check_are_limited() {
        let paths = (0..CONNECTION_CHECK_PATHS_MAX + 10)
            .map(|index| PgLSPath::new(format!("/r/{index}/a.sql")))
            .collect();
        assert_eq!(
            one_path_per_folder(&paths).len(),
            CONNECTION_CHECK_PATHS_MAX + 1
        );
    }
}
