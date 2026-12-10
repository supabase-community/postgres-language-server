use crate::cli_options::CliOptions;
use crate::commands::{Targets, enforce_exit_codes, print_diagnostics};
use crate::diagnostics::MigrateDiagnostic;
use crate::execute::run_files;
use crate::{CliDiagnostic, CliSession, ExecutionConfig, ExecutionMode, VcsIntegration};
use pgls_configuration::ConfigurationMigration;
use pgls_configuration::removed::RemovedFlag;
use pgls_diagnostics::{Error, category};
use pgls_fs::{
    AutoSearchResult, ConfigName, File, FileSystem, FindFiles, FoundFiles, OpenOptions,
    TraversalScope,
};
use pgls_workspace::DynRef;
use pgls_workspace::configuration::{find_nested_configurations, parse_configuration};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) struct MigrateArgs {
    pub write: bool,
    pub paths: Vec<OsString>,
}

/// Rewrites a project from before 1.0: renames `postgrestools.jsonc`, rewrites the removed
/// settings of the configuration files and the suppression comments in the removed forms. Without
/// `--write`, prints the changes and fails if there are any.
pub(crate) fn migrate(
    mut session: CliSession,
    cli_options: &CliOptions,
    args: MigrateArgs,
) -> Result<(), CliDiagnostic> {
    // A project without SQL files may only have a configuration file to migrate.
    let cli_options = &CliOptions {
        no_errors_on_unmatched: true,
        ..cli_options.clone()
    };
    let configurations =
        ConfigurationRewrites::new(session.fs(), cli_options, &args.paths, args.write)?;
    if configurations.failed {
        print_diagnostics(session.console(), &configurations.diagnostics);
        return Err(CliDiagnostic::check_error(category!("migrate")));
    }
    let migrates_configuration = configurations.changed;
    let mut diagnostics = configurations.diagnostics;
    if !args.write {
        // The SQL files are found with the rewritten settings, which aren't written yet.
        let fs = std::mem::replace(
            &mut session.app.fs,
            DynRef::Owned(Box::<pgls_fs::OsFileSystem>::default()),
        );
        session.app.fs = DynRef::Owned(Box::new(MigratedFileSystem {
            inner: fs,
            files: configurations.files,
        }));
    }

    let targets = Targets::Paths(args.paths);
    let configuration = session.configure_workspace(cli_options, None, VcsIntegration::Enabled)?;
    let paths = targets.resolve_paths(session.fs(), &configuration)?;
    diagnostics.extend(
        session.apply_nested_configurations(
            cli_options,
            &targets.nested_configuration_paths(&paths),
        )?,
    );
    let execution = ExecutionConfig::new(
        ExecutionMode::Migrate { write: args.write },
        u32::MAX,
        &targets,
    );
    let mut report = run_files(&mut session, &execution, paths)?;

    for (variable, removed) in pgls_env::EnvVariable::removed_names_in_use() {
        diagnostics.push(Error::from(MigrateDiagnostic::manual(
            None,
            format!(
                "The environment variable {removed} was removed in 1.0. Set {} instead.",
                variable.name()
            ),
        )));
    }
    let migrates_sql = report
        .traversal
        .as_ref()
        .is_some_and(|traversal| traversal.changed > 0)
        || report.errors > 0
        || report.warnings > 0;
    if migrates_configuration || migrates_sql {
        let flags: Vec<String> = RemovedFlag::ALL
            .iter()
            .map(|flag| format!("`{}` (use `{}`)", flag.flag, flag.replacement))
            .collect();
        diagnostics.push(Error::from(MigrateDiagnostic {
            severity: pgls_diagnostics::Severity::Information,
            ..MigrateDiagnostic::manual(
                None,
                format!(
                    "`migrate` doesn't rewrite the scripts that run the CLI. 1.0 removed the \
                     flags {}; they fail with an error that names their replacement.",
                    flags.join(", ")
                ),
            )
        }));
    }
    for diagnostic in diagnostics.into_iter().rev() {
        report.prepend_diagnostic(diagnostic);
    }

    let exit_result = enforce_exit_codes(cli_options, &report, category!("migrate"));
    session.report("migrate", cli_options, &report)?;
    exit_result
}

/// What `migrate` does to the configuration files of the project.
struct ConfigurationRewrites {
    /// The content of each rewritten configuration file by its path after the rewrite, and
    /// `None` for the path of a file that the rewrite renames.
    files: BTreeMap<PathBuf, Option<String>>,
    /// The changes without `--write`, and what `migrate` can't rewrite.
    diagnostics: Vec<Error>,
    /// Whether a file uses a removed name or setting.
    changed: bool,
    /// Whether a file can't be rewritten, or its rewrite doesn't load.
    failed: bool,
}

impl ConfigurationRewrites {
    /// Rewrites the configuration files that apply to `paths`, or the working directory: the one
    /// that the other commands use, and those below. Writes them with `write`.
    fn new(
        fs: &DynRef<'_, dyn FileSystem>,
        cli_options: &CliOptions,
        paths: &[OsString],
        write: bool,
    ) -> Result<Self, CliDiagnostic> {
        let mut rewrites = Self {
            files: BTreeMap::new(),
            diagnostics: Vec::new(),
            changed: false,
            failed: false,
        };
        for path in rewrites.find(fs, cli_options, paths) {
            rewrites.rewrite(fs, &path, write)?;
        }
        Ok(rewrites)
    }

    /// The configuration files with either name, in the folders of the configuration file that
    /// applies to the working directory or `--config-path` and of those that apply below it, like
    /// the nested configuration files of the other commands.
    fn find(
        &mut self,
        fs: &DynRef<'_, dyn FileSystem>,
        cli_options: &CliOptions,
        paths: &[OsString],
    ) -> Vec<PathBuf> {
        let working_directory = fs.working_directory().unwrap_or_default();
        let directory = match cli_options.config_path.as_deref().map(Path::new) {
            Some(path) if fs.path_is_file(&working_directory.join(path)) => {
                return vec![working_directory.join(path)];
            }
            Some(directory) => working_directory.join(directory),
            None => working_directory,
        };
        let mut directories = Vec::new();
        if let Ok(Some(AutoSearchResult { file_path, .. })) =
            fs.auto_search(&directory, &ConfigName::file_names(), false)
            && let Some(parent) = file_path.parent()
        {
            directories.push(parent.to_path_buf());
        }
        if cli_options.config_path.is_none() {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            let search = (!paths.is_empty()).then_some(paths.as_slice());
            let (nested, incomplete) = find_nested_configurations(fs, &directory, search, None);
            directories.extend(nested);
            if let Some(incomplete) = incomplete {
                self.diagnostics.push(Error::from(MigrateDiagnostic::manual(
                    None,
                    incomplete.to_string(),
                )));
            }
        }
        directories.sort();
        directories.dedup();
        directories
            .iter()
            .flat_map(|directory| {
                ConfigName::file_names()
                    .into_iter()
                    .map(|name| directory.join(name))
            })
            .filter(|path| fs.path_is_file(path))
            .collect()
    }

    /// Rewrites the configuration file at `path`, renamed to the current name. A file that can't
    /// be rewritten, or whose rewrite doesn't load, is reported and left as it is.
    fn rewrite(
        &mut self,
        fs: &DynRef<'_, dyn FileSystem>,
        path: &Path,
        write: bool,
    ) -> Result<(), CliDiagnostic> {
        let name = path.display().to_string();
        let is_removed_name = path
            .file_name()
            .and_then(|file_name| file_name.to_str())
            .is_some_and(ConfigName::is_removed);
        let target = path.with_file_name(ConfigName::pgls_jsonc());
        if is_removed_name && fs.path_exists(&target) {
            self.diagnostics.push(Error::from(MigrateDiagnostic::manual(
                Some(&name),
                format!(
                    "Both `{}` and `{}` are in this folder, and only `{}` applies. Move what you \
                     still need into it, and delete `{}`.",
                    ConfigName::removed_jsonc(),
                    ConfigName::pgls_jsonc(),
                    ConfigName::pgls_jsonc(),
                    ConfigName::removed_jsonc(),
                ),
            )));
            return Ok(());
        }

        let content = match fs.read_file_from_path(&path.to_path_buf()) {
            Ok(content) => content,
            Err(error) => {
                self.failed = true;
                self.diagnostics.push(Error::from(error));
                return Ok(());
            }
        };
        let migration = match ConfigurationMigration::new(&content) {
            Ok(migration) => migration,
            Err(error) => {
                self.failed = true;
                self.diagnostics.push(Error::from(MigrateDiagnostic {
                    severity: pgls_diagnostics::Severity::Error,
                    ..MigrateDiagnostic::manual(
                        Some(&name),
                        format!("The configuration file can't be migrated: {error}"),
                    )
                }));
                return Ok(());
            }
        };
        if let Err(error) = parse_configuration(&migration.content, Some(&target)) {
            self.failed = true;
            self.diagnostics.push(Error::from(error));
            return Ok(());
        }
        if !is_removed_name && migration.content == content {
            return Ok(());
        }
        self.changed = true;

        let target_name = target.display().to_string();
        for note in migration.notes {
            self.diagnostics
                .push(Error::from(MigrateDiagnostic::note(&target_name, note)));
        }
        if write {
            if is_removed_name {
                std::fs::rename(path, &target).map_err(CliDiagnostic::io_error)?;
            }
            if migration.content != content {
                let mut file = fs
                    .open_with_options(&target, OpenOptions::default().write(true))
                    .map_err(CliDiagnostic::io_error)?;
                file.set_content(migration.content.as_bytes())
                    .map_err(CliDiagnostic::io_error)?;
            }
            return Ok(());
        }

        let message = if is_removed_name {
            format!(
                "The configuration file could be renamed to `{}` and migrated using `--write`",
                ConfigName::pgls_jsonc()
            )
        } else {
            "The configuration file could be migrated using `--write`".to_string()
        };
        self.diagnostics.push(Error::from(MigrateDiagnostic::diff(
            &name,
            message,
            &content,
            &migration.content,
        )));
        if is_removed_name {
            self.files.insert(path.to_path_buf(), None);
        }
        self.files.insert(target, Some(migration.content));
        Ok(())
    }
}

/// The file system with the configuration files as `migrate` rewrites them, so that the
/// suppression comments are found with the rewritten settings before `--write` writes them.
struct MigratedFileSystem<'app> {
    inner: DynRef<'app, dyn FileSystem>,
    /// The content of each rewritten configuration file, and `None` for a renamed one.
    files: BTreeMap<PathBuf, Option<String>>,
}

/// A rewritten configuration file, which is only read.
struct MigratedFile(String);

impl File for MigratedFile {
    fn read_to_string(&mut self, buffer: &mut String) -> io::Result<()> {
        buffer.push_str(&self.0);
        Ok(())
    }

    fn set_content(&mut self, _content: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a rewritten configuration file is only written with `--write`",
        ))
    }

    fn file_version(&self) -> i32 {
        0
    }
}

impl FileSystem for MigratedFileSystem<'_> {
    fn open_with_options(&self, path: &Path, options: OpenOptions) -> io::Result<Box<dyn File>> {
        match self.files.get(path) {
            Some(Some(content)) => Ok(Box::new(MigratedFile(content.clone()))),
            Some(None) => Err(io::ErrorKind::NotFound.into()),
            None => self.inner.open_with_options(path, options),
        }
    }

    fn traversal<'scope>(
        &'scope self,
        func: Box<dyn FnOnce(&dyn TraversalScope<'scope>) + Send + '_>,
    ) {
        self.inner.traversal(func)
    }

    fn working_directory(&self) -> Option<PathBuf> {
        self.inner.working_directory()
    }

    fn home_directory(&self) -> Option<PathBuf> {
        self.inner.home_directory()
    }

    fn user_config_directories(&self) -> Vec<PathBuf> {
        self.inner.user_config_directories()
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.files
            .get(path)
            .map_or_else(|| self.inner.path_exists(path), Option::is_some)
    }

    fn path_is_file(&self, path: &Path) -> bool {
        self.files
            .get(path)
            .map_or_else(|| self.inner.path_is_file(path), Option::is_some)
    }

    fn path_is_dir(&self, path: &Path) -> bool {
        self.inner.path_is_dir(path)
    }

    fn path_is_symlink(&self, path: &Path) -> bool {
        self.inner.path_is_symlink(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.inner.canonicalize(path)
    }

    fn get_changed_files(&self, base: &str) -> io::Result<Vec<String>> {
        self.inner.get_changed_files(base)
    }

    fn get_staged_files(&self) -> io::Result<Vec<String>> {
        self.inner.get_staged_files()
    }

    fn resolve_configuration(
        &self,
        specifier: &str,
        path: &Path,
    ) -> Result<oxc_resolver::Resolution, oxc_resolver::ResolveError> {
        self.inner.resolve_configuration(specifier, path)
    }

    fn find_files(&self, root: &Path, search: &FindFiles) -> FoundFiles {
        self.inner.find_files(root, search)
    }
}
