use crate::cli_options::CliOptions;
use crate::commands::{Targets, enforce_exit_codes, print_diagnostics};
use crate::diagnostics::MigrateDiagnostic;
use crate::execute::run_files;
use crate::{CliDiagnostic, CliSession, ExecutionConfig, ExecutionMode, VcsIntegration};
use pgls_configuration::ConfigurationMigration;
use pgls_configuration::PartialConfiguration;
use pgls_configuration::removed::RemovedFlag;
use pgls_diagnostics::{Error, category};
use pgls_fs::{
    AutoSearchResult, ConfigName, File, FileSystem, FindFiles, FoundFiles, OpenOptions,
    SKIPPED_DIRECTORIES, TraversalScope, normalize_path,
};
use pgls_workspace::DynRef;
use pgls_workspace::configuration::{
    PartialConfigurationExt, find_nested_configurations, parse_configuration,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
    if !configurations.files.is_empty() {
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

/// How many configuration files `migrate` reads through `extends`. A project extends a few; the
/// walk skips the files it has read, so this only stops a project that extends very many.
const EXTENDED_FILES_MAX: usize = 100;

/// What `migrate` does to the configuration files of the project.
struct ConfigurationRewrites {
    /// The folder of the configuration file that applies to the working directory, or the
    /// working directory. `--write` only writes the configuration files in it.
    project: PathBuf,
    /// The content of each configuration file that is rewritten but not written, by its path after
    /// the rewrite, and `None` for the path of a file that the rewrite renames.
    files: BTreeMap<PathBuf, Option<String>>,
    /// The configuration files that the rewrite renames, by their path before.
    renamed: BTreeSet<PathBuf>,
    /// What `--write` writes once every file is rewritten: the path of each configuration file
    /// in the project, its path after the rewrite and its content, `None` if only its name
    /// changes.
    writes: Vec<(PathBuf, PathBuf, Option<String>)>,
    /// The changes without `--write`, and what `migrate` can't rewrite.
    diagnostics: Vec<Error>,
    /// Whether a file uses a removed name or setting.
    changed: bool,
    /// Whether a file can't be rewritten, or its rewrite doesn't load.
    failed: bool,
}

/// A configuration file that `migrate` rewrites.
struct FoundConfiguration {
    path: PathBuf,
    /// Where the packages in its `extends` are resolved from, like when it is loaded.
    package_resolution_base_path: PathBuf,
    /// Whether it was found through `extends`, which names it by its path, so that it keeps its
    /// name.
    is_extended: bool,
}

impl ConfigurationRewrites {
    /// Rewrites the configuration files that apply to `paths`, or the working directory: the one
    /// that the other commands use, those below, the user configuration and the files they
    /// extend. With `write`, writes those in the project.
    ///
    /// Cost: a read and a rewrite per configuration file, at most [EXTENDED_FILES_MAX] of them
    /// through `extends`.
    fn new(
        fs: &DynRef<'_, dyn FileSystem>,
        cli_options: &CliOptions,
        paths: &[OsString],
        write: bool,
    ) -> Result<Self, CliDiagnostic> {
        let mut rewrites = Self {
            project: PathBuf::new(),
            files: BTreeMap::new(),
            renamed: BTreeSet::new(),
            writes: Vec::new(),
            diagnostics: Vec::new(),
            changed: false,
            failed: false,
        };
        let found = rewrites.find(fs, cli_options, paths);
        let mut read: BTreeSet<PathBuf> = found.iter().map(|file| file.path.clone()).collect();
        // The files whose `extends` are still to be followed, after the files that were found,
        // so that the files they rename are known.
        let mut extending = VecDeque::new();
        for file in found {
            if let Some(configuration) = rewrites.rewrite(fs, &file, write)? {
                extending.push_back((file, configuration));
            }
        }
        let mut extended_files = 0;
        'walk: while let Some((file, configuration)) = extending.pop_front() {
            let extends = configuration.extends_paths(
                fs,
                file.path.parent().unwrap_or(Path::new("")),
                &file.package_resolution_base_path,
            );
            let extends = match extends {
                Ok(extends) => extends,
                Err(error) => {
                    rewrites.diagnostics.push(Error::from(error));
                    continue;
                }
            };
            for path in extends {
                if rewrites.renamed.contains(&path) {
                    rewrites.failed = true;
                    rewrites.diagnostics.push(Error::from(MigrateDiagnostic {
                        severity: pgls_diagnostics::Severity::Error,
                        ..MigrateDiagnostic::manual(
                            Some(&file.path.display().to_string()),
                            format!(
                                "`extends` names {}, which `migrate` renames to `{}`. Change \
                                 the entry to the new name, and run `migrate` again.",
                                path.display(),
                                ConfigName::pgls_jsonc()
                            ),
                        )
                    }));
                    continue;
                }
                if !read.insert(path.clone()) {
                    continue;
                }
                if extended_files >= EXTENDED_FILES_MAX {
                    let message = format!(
                        "The configuration files extend more than {EXTENDED_FILES_MAX} files, so \
                         `migrate` stopped before this one."
                    );
                    let file_name = path.display().to_string();
                    rewrites
                        .diagnostics
                        .push(Error::from(MigrateDiagnostic::manual(
                            Some(&file_name),
                            message,
                        )));
                    break 'walk;
                }
                extended_files += 1;
                let extended = FoundConfiguration {
                    package_resolution_base_path: path
                        .parent()
                        .unwrap_or(Path::new(""))
                        .to_path_buf(),
                    path,
                    is_extended: true,
                };
                if let Some(configuration) = rewrites.rewrite(fs, &extended, write)? {
                    extending.push_back((extended, configuration));
                }
            }
        }
        if !rewrites.failed {
            rewrites.write(fs)?;
        }
        Ok(rewrites)
    }

    /// Writes the configuration files that `--write` rewrites in the project.
    fn write(&self, fs: &DynRef<'_, dyn FileSystem>) -> Result<(), CliDiagnostic> {
        for (path, target, content) in &self.writes {
            if path != target {
                std::fs::rename(path, target).map_err(CliDiagnostic::io_error)?;
            }
            if let Some(content) = content {
                let mut file = fs
                    .open_with_options(target, OpenOptions::default().write(true))
                    .map_err(CliDiagnostic::io_error)?;
                file.set_content(content.as_bytes())
                    .map_err(CliDiagnostic::io_error)?;
            }
        }
        Ok(())
    }

    /// The configuration files with either name, in the folders of the configuration file that
    /// applies to the working directory or `--config-path` and of those that apply below it, like
    /// the nested configuration files of the other commands, and the user configuration. Sets
    /// the project folder.
    fn find(
        &mut self,
        fs: &DynRef<'_, dyn FileSystem>,
        cli_options: &CliOptions,
        paths: &[OsString],
    ) -> Vec<FoundConfiguration> {
        let working_directory = fs.working_directory().unwrap_or_default();
        let directory = match cli_options.config_path.as_deref().map(Path::new) {
            Some(path) if fs.path_is_file(&working_directory.join(path)) => {
                let path = normalize_path(&working_directory.join(path));
                self.project = path.parent().unwrap_or(Path::new("")).to_path_buf();
                return vec![FoundConfiguration {
                    path,
                    package_resolution_base_path: working_directory,
                    is_extended: false,
                }];
            }
            Some(directory) => working_directory.join(directory),
            None => working_directory.clone(),
        };
        self.project = normalize_path(&directory);
        let mut directories = Vec::new();
        if let Ok(Some(AutoSearchResult { file_path, .. })) =
            fs.auto_search(&directory, &ConfigName::file_names(), false)
            && let Some(parent) = file_path.parent()
        {
            self.project = normalize_path(parent);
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
        let mut found = Vec::new();
        for directory in directories {
            let directory = normalize_path(&directory);
            // Nested configuration files resolve packages from their folder.
            let package_resolution_base_path = if directory == self.project {
                working_directory.clone()
            } else {
                directory.clone()
            };
            found.extend(
                ConfigName::file_names()
                    .into_iter()
                    .map(|name| directory.join(name))
                    .filter(|path| fs.path_is_file(path))
                    .map(|path| FoundConfiguration {
                        path,
                        package_resolution_base_path: package_resolution_base_path.clone(),
                        is_extended: false,
                    }),
            );
        }
        // The user configuration applies to the projects without a configuration file.
        if cli_options.config_path.is_none() {
            for directory in fs.user_config_directories() {
                let path = normalize_path(&directory.join(ConfigName::pgls_jsonc()));
                if fs.path_is_file(&path) && !found.iter().any(|file| file.path == path) {
                    found.push(FoundConfiguration {
                        path,
                        package_resolution_base_path: working_directory.clone(),
                        is_extended: false,
                    });
                }
            }
        }
        found
    }

    /// Whether `path` is in the project and not in a folder like `node_modules`, so that
    /// `--write` writes it. The files outside it may be shared with other projects, which may
    /// still use a release before 1.0.
    fn is_in_project(&self, path: &Path) -> bool {
        path.strip_prefix(&self.project).is_ok_and(|relative| {
            !relative.iter().any(|component| {
                component
                    .to_str()
                    .is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name))
            })
        })
    }

    /// Rewrites a configuration file, renamed to the current name unless `extends` names it.
    /// With `write`, [Self::write] writes it if it is in the project, and else it is reported. A file that can't be
    /// rewritten, or whose rewrite doesn't load, is reported and left as it is. Returns the
    /// rewrite, if it loads.
    fn rewrite(
        &mut self,
        fs: &DynRef<'_, dyn FileSystem>,
        file: &FoundConfiguration,
        write: bool,
    ) -> Result<Option<PartialConfiguration>, CliDiagnostic> {
        let path = file.path.as_path();
        let name = path.display().to_string();
        let is_removed_name = !file.is_extended
            && path
                .file_name()
                .and_then(|file_name| file_name.to_str())
                .is_some_and(ConfigName::is_removed);
        let target = if is_removed_name {
            path.with_file_name(ConfigName::pgls_jsonc())
        } else {
            path.to_path_buf()
        };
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
            return Ok(None);
        }

        let content = match fs.read_file_from_path(&path.to_path_buf()) {
            Ok(content) => content,
            Err(error) => {
                self.failed = true;
                self.diagnostics.push(Error::from(error));
                return Ok(None);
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
                return Ok(None);
            }
        };
        let configuration = match parse_configuration(&migration.content, Some(&target)) {
            Ok(configuration) => configuration,
            Err(error) => {
                self.failed = true;
                self.diagnostics.push(Error::from(error));
                return Ok(None);
            }
        };
        if !is_removed_name && migration.content == content {
            return Ok(Some(configuration));
        }
        self.changed = true;
        if is_removed_name {
            self.renamed.insert(path.to_path_buf());
        }
        let is_in_project = self.is_in_project(path);

        let target_name = target.display().to_string();
        for note in migration.notes {
            self.diagnostics
                .push(Error::from(MigrateDiagnostic::note(&target_name, note)));
        }
        if write && is_in_project {
            let changed = (migration.content != content).then_some(migration.content);
            self.writes.push((path.to_path_buf(), target, changed));
            return Ok(Some(configuration));
        }

        let message = if !is_in_project {
            format!(
                "The configuration file is outside the project, so `migrate` doesn't write it: \
                 other projects may use it with a release before 1.0. Migrate it where it is \
                 maintained, or with `postgres-language-server migrate --write --config-path \
                 {name}`"
            )
        } else if is_removed_name {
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
        Ok(Some(configuration))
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
