use globset::Glob;
use pgls_configuration::StringSet;
use pgls_diagnostics::Category;
#[cfg(feature = "db")]
use std::str::FromStr;
use std::{
    borrow::Cow,
    collections::{HashMap, hash_map::Entry},
    num::NonZeroU64,
    ops::Deref,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tracing::{trace, warn};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use pgls_catalog::Snapshot;
use pgls_configuration::{
    ConfigurationDiagnostic, LinterConfiguration, PartialConfiguration, TypecheckConfiguration,
    database::PartialDatabaseConfiguration,
    diagnostics::InvalidIgnorePattern,
    files::{DEFAULT_FILE_SIZE_LIMIT, FilesConfiguration},
    format::{
        CastStyle, ClauseBodyStyle, CommaStyle, FormatConfiguration, IndentStyle, KeywordCase,
        Layout, LogicalOperatorPlacement,
    },
    inlay_hints::InlayHintsConfiguration,
    migrations::{
        MigrationTool, MigrationVersion, MigrationsConfiguration, PartialMigrationsConfiguration,
    },
    pglinter::PglinterConfiguration,
    semantic_tokens::SemanticTokensConfiguration,
    splinter::SplinterConfiguration,
    templating::{Template, TemplatingConfiguration},
};
use pgls_fs::{PgLSPath, normalize_path};
use pgls_matcher::Matcher;
use pgls_migrations::MigrationsDir;
use rustc_hash::FxHashMap;

use crate::workspace::server::analyser::{LinterRuleSet, LinterRuleSets};
#[cfg(feature = "db")]
use sqlx::postgres::PgConnectOptions;

use crate::{
    WorkspaceError,
    workspace::{ProjectKey, WorkspaceData},
};

#[derive(Debug, Default, Clone)]
/// The information tracked for each project
pub struct ProjectData {
    /// The root path of the project. This path should be **absolute**.
    path: PgLSPath,
    /// The settings of the project, usually inferred from the configuration file at or above its
    /// root.
    settings: Settings,
    /// The settings of the configuration files below the root, deepest first.
    nested: NestedSettings,
    /// The root path with symlinks resolved, if it is a symlink or below one.
    real_path: Option<PathBuf>,
}

impl ProjectData {
    /// If `path` is below the root of the project, directly or through its real path, the number
    /// of components of the folder it is below. A project without a folder contains every path.
    fn depth_of(&self, path: &Path) -> Option<usize> {
        let path = normalize_path(path);
        let folder = std::iter::once(self.path.as_path())
            .chain(self.real_path.as_deref())
            .find(|folder| path.starts_with(folder))?;
        Some(folder.components().count())
    }

    /// `path` as a path below the root of the project, if it is one: relative to the root if it is
    /// relative, without `.` and `..`, and with the root as it was registered if the path goes
    /// through its real path instead, as when the folder was opened through a symlink.
    fn resolve(&self, path: &Path) -> PathBuf {
        let path = normalize_path(&self.path.join(path));
        match &self.real_path {
            Some(real_path) if !path.starts_with(self.path.as_path()) => {
                match path.strip_prefix(real_path) {
                    Ok(relative) => self.path.join(relative),
                    Err(_) => path,
                }
            }
            _ => path,
        }
    }

    /// The settings that apply to `path`, see [ProjectData::resolve]: those of the deepest nested
    /// configuration file that contains it, or else the root settings.
    fn settings_for(&self, path: &Path) -> PathSettings<'_> {
        let path = self.resolve(path);
        let settings = self.nested.nearest(&path).unwrap_or(&self.settings);
        PathSettings { settings, path }
    }
}

/// The settings of the configuration files below the root of a project, by their folder. The
/// entries only change through [NestedSettings::insert], which keeps the index in step with them.
#[derive(Debug, Default, Clone)]
pub(crate) struct NestedSettings {
    /// In the order in which they were inserted.
    entries: Vec<(PathBuf, Settings)>,
    /// The position in `entries` of each folder.
    by_folder: FxHashMap<PathBuf, usize>,
}

impl NestedSettings {
    /// Adds the settings of `folder`, unless it has some already. `folder` is below the root of
    /// the project, so it is never the empty path, which contains every path without being one
    /// of its [Path::ancestors].
    pub(crate) fn insert(&mut self, folder: PathBuf, settings: Settings) {
        debug_assert!(!folder.as_os_str().is_empty());
        if let Entry::Vacant(entry) = self.by_folder.entry(folder) {
            let folder = entry.key().clone();
            entry.insert(self.entries.len());
            self.entries.push((folder, settings));
        }
    }

    pub(crate) fn contains(&self, folder: &Path) -> bool {
        self.by_folder.contains_key(folder)
    }

    /// The settings of the deepest folder that is `path` or contains it, as
    /// [Path::starts_with] compares them. Cost: one lookup per component of `path`, however many
    /// folders there are.
    pub(crate) fn nearest(&self, path: &Path) -> Option<&Settings> {
        if self.entries.is_empty() {
            return None;
        }
        // On Windows, a path also starts with its prefix alone, `C:` or `\\?\C:`, but its
        // ancestors end at the root of the prefix, `C:\`. The search for configuration files
        // never finds one in a bare prefix, but a client can send one for a project without a
        // folder.
        let prefix = path
            .components()
            .next()
            .filter(|component| matches!(component, Component::Prefix(_)))
            .map(|prefix| Path::new(prefix.as_os_str()));
        let index = path
            .ancestors()
            .chain(prefix)
            .find_map(|folder| self.by_folder.get(folder))?;
        self.entries.get(*index).map(|(_, settings)| settings)
    }

    fn iter(&self) -> impl Iterator<Item = (&Path, &Settings)> {
        self.entries
            .iter()
            .map(|(folder, settings)| (folder.as_path(), settings))
    }

    pub(crate) fn into_entries(self) -> Vec<(PathBuf, Settings)> {
        self.entries
    }
}

/// The settings that apply to a file, with its path as [ProjectData::resolve] resolves it: the
/// path that their `include` and `ignore` globs match, since a relative glob only matches below
/// the folder of its configuration file.
#[derive(Debug)]
pub struct PathSettings<'a> {
    settings: &'a Settings,
    path: PathBuf,
}

impl<'a> PathSettings<'a> {
    /// The settings, borrowed for as long as the settings are rather than as long as this value.
    pub fn settings(&self) -> &'a Settings {
        self.settings
    }

    /// The path of the file, below the root of the project if it is in the project.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for PathSettings<'_> {
    type Target = Settings;

    fn deref(&self) -> &Settings {
        self.settings
    }
}

#[derive(Debug, Default, Clone)]
/// Type that manages different projects inside the workspace.
pub struct WorkspaceSettings {
    /// The data of the projects
    data: WorkspaceData<ProjectData>,
}

impl WorkspaceSettings {
    /// Insert a new project using its folder. Use [WorkspaceSettings::get_settings_mut] to
    /// retrieve a mutable reference to its [Settings] and manipulate them.
    pub fn insert_project(&mut self, workspace_path: impl Into<PathBuf>) -> ProjectKey {
        let path = PgLSPath::new(workspace_path.into());
        trace!("Insert workspace folder: {:?}", path);
        self.data.insert(ProjectData {
            path,
            settings: Settings::default(),
            nested: NestedSettings::default(),
            real_path: None,
        })
    }

    /// Sets the folder of a project with symlinks resolved, if it differs from the folder, so
    /// that the paths below it belong to the project too.
    pub fn set_real_path(&mut self, key: ProjectKey, real_path: Option<PathBuf>) {
        if let Some(project) = self.data.get_mut(key) {
            project.real_path = real_path.filter(|real_path| real_path != project.path.as_path());
        }
    }

    /// Remove a project, including its nested settings, using its folder.
    pub fn remove_project(&mut self, workspace_path: &Path) {
        if let Some(key) = self.get_project_key(workspace_path) {
            self.data.remove(key);
        }
    }

    /// The project registered at exactly `path`.
    pub fn get_project_key(&self, path: &Path) -> Option<ProjectKey> {
        self.data
            .iter()
            .find(|(_, project)| project.path.as_path() == path)
            .map(|(key, _)| key)
    }

    /// The project of the deepest folder that contains `path`, directly or through the real path
    /// of the folder. A project without a folder contains every path.
    pub fn find_project(&self, path: &Path) -> Option<ProjectKey> {
        self.data
            .iter()
            .filter_map(|(key, project)| Some((key, project.depth_of(path)?)))
            .max_by_key(|(_, depth)| *depth)
            .map(|(key, _)| key)
    }

    /// The folder of a project.
    pub fn get_project_path(&self, key: ProjectKey) -> Option<&PgLSPath> {
        self.data.get(key).map(|project| &project.path)
    }

    /// The root settings of a project.
    pub fn get_settings(&self, key: ProjectKey) -> Option<&Settings> {
        self.data.get(key).map(|project| &project.settings)
    }

    /// The root settings of a project.
    pub fn get_settings_mut(&mut self, key: ProjectKey) -> Option<&mut Settings> {
        self.data.get_mut(key).map(|project| {
            project.settings.linter_rule_sets.clear();
            &mut project.settings
        })
    }

    /// The settings of a project that apply to `path`, so that a file uses the nearest
    /// configuration file.
    pub fn get_settings_for_path(&self, key: ProjectKey, path: &Path) -> Option<PathSettings<'_>> {
        self.data.get(key).map(|project| project.settings_for(path))
    }

    /// The root settings and the nested settings of every project.
    pub fn every_settings(&self) -> impl Iterator<Item = &Settings> {
        self.data.iter().flat_map(|(_, project)| {
            std::iter::once(&project.settings)
                .chain(project.nested.iter().map(|(_, settings)| settings))
        })
    }

    /// The root settings and the nested settings of a project, with the folders they apply to.
    pub fn get_all_settings(&self, key: ProjectKey) -> impl Iterator<Item = (&Path, &Settings)> {
        self.data.get(key).into_iter().flat_map(|project| {
            std::iter::once((project.path.as_path(), &project.settings))
                .chain(project.nested.iter())
        })
    }

    /// Replaces the settings of the configuration files below the root of a project.
    pub fn set_nested_settings(&mut self, key: ProjectKey, mut nested: Vec<(PathBuf, Settings)>) {
        nested.sort_by(|(a, _), (b, _)| {
            b.components()
                .count()
                .cmp(&a.components().count())
                .then_with(|| a.cmp(b))
        });
        if let Some(project) = self.data.get_mut(key) {
            project.nested = NestedSettings::default();
            for (folder, settings) in nested {
                project.nested.insert(folder, settings);
            }
        }
    }
}

/// Global settings for the entire workspace
#[derive(Debug, Default, Clone)]
pub struct Settings {
    /// Filesystem settings for the workspace
    pub files: FilesSettings,

    /// Database settings for the workspace
    pub db: DatabaseSettings,

    /// Linter settings applied to all files in the workspace
    pub linter: LinterSettings,

    /// Splinter (database linter) settings for the workspace
    pub splinter: SplinterSettings,

    /// Formatter settings applied to all files in the workspace
    pub formatter: FormatterSettings,

    /// Pglinter (database linter via pglinter extension) settings for the workspace
    pub pglinter: PglinterSettings,

    /// Type checking settings for the workspace
    pub typecheck: TypecheckSettings,

    /// Migrations settings
    pub migrations: Option<MigrationSettings>,

    /// The files that are format strings of a host language
    pub templating: TemplatingSettings,

    /// Inlay hint settings for the workspace
    pub inlay_hints: InlayHintsSettings,

    /// Semantic token settings for the workspace
    pub semantic_tokens: SemanticTokensSettings,

    /// The lint and typecheck rules of each selection, see [`Settings::linter_rule_set`].
    pub(crate) linter_rule_sets: LinterRuleSets,
}

impl Settings {
    /// The [PartialConfiguration] is merged into the workspace
    #[tracing::instrument(level = "trace", skip(self), err)]
    pub fn merge_with_configuration(
        &mut self,
        configuration: PartialConfiguration,
        working_directory: Option<PathBuf>,
        vcs_path: Option<PathBuf>,
        gitignore_matches: &[String],
    ) -> Result<(), WorkspaceError> {
        self.linter_rule_sets.clear();
        // Filesystem settings
        if let Some(files) = to_file_settings(
            working_directory.clone(),
            configuration.files.map(FilesConfiguration::from),
            vcs_path,
            gitignore_matches,
        )? {
            self.files = files;
        }

        // db settings
        if let Some(db) = configuration.db {
            self.db = db.into()
        }

        // linter part
        if let Some(linter) = configuration.linter {
            self.linter =
                to_linter_settings(working_directory.clone(), LinterConfiguration::from(linter))?;
        }

        // splinter part
        if let Some(splinter) = configuration.splinter {
            self.splinter = SplinterSettings::try_from(SplinterConfiguration::from(splinter))?;
        }

        // formatter part
        if let Some(format) = configuration.format {
            self.formatter = FormatterSettings::new(
                working_directory.clone(),
                FormatConfiguration::from(format),
            )?;
        }

        // pglinter part
        if let Some(pglinter) = configuration.pglinter {
            self.pglinter = to_pglinter_settings(PglinterConfiguration::from(pglinter));
        }

        // typecheck part
        if let Some(typecheck) = configuration.typecheck {
            self.typecheck = to_typecheck_settings(TypecheckConfiguration::from(typecheck));
        }

        // inlay hints part
        if let Some(inlay_hints) = configuration.inlay_hints {
            let inlay_hints = InlayHintsConfiguration::from(inlay_hints);
            self.inlay_hints = InlayHintsSettings {
                enabled: inlay_hints.enabled,
                parameter_names: inlay_hints.parameter_names,
            };
        }

        // semantic tokens part
        if let Some(semantic_tokens) = configuration.semantic_tokens {
            self.semantic_tokens = SemanticTokensSettings {
                enabled: SemanticTokensConfiguration::from(semantic_tokens).enabled,
            };
        }

        // templating part
        if let Some(templating) = configuration.templating {
            self.templating = TemplatingSettings::new(
                working_directory.clone(),
                TemplatingConfiguration::from(templating),
            )?;
        }

        // Migrations settings
        if let Some(migrations) = configuration.migrations {
            self.migrations = Some(to_migration_settings(
                working_directory.clone(),
                MigrationsConfiguration::from(migrations),
            ));
        }

        Ok(())
    }

    /// Retrieves the settings of the linter
    pub fn linter(&self) -> &LinterSettings {
        &self.linter
    }

    /// The lint and typecheck rules that `only` and `skip` select with these settings, built
    /// once per selection. Every change of the settings in a [`WorkspaceSettings`] goes through
    /// [`WorkspaceSettings::get_settings_mut`] or [`Settings::merge_with_configuration`], which
    /// drop them, or replaces the settings.
    pub(crate) fn linter_rule_set(
        &self,
        only: &[pgls_configuration::RuleSelector],
        skip: &[pgls_configuration::RuleSelector],
    ) -> Arc<LinterRuleSet> {
        self.linter_rule_sets.get(self, only, skip)
    }

    /// Returns the rule settings of the linter.
    pub fn as_linter_rules(&self) -> Option<pgls_configuration::LinterRuleSettings<'_>> {
        self.linter
            .rules
            .as_ref()
            .map(|rules| pgls_configuration::LinterRuleSettings::new(rules, &self.linter.groups))
    }

    /// Returns splinter rules.
    pub fn as_splinter_rules(&self) -> Option<Cow<'_, pgls_configuration::splinter::Rules>> {
        self.splinter.rules.as_ref().map(Cow::Borrowed)
    }

    /// Returns pglinter rules.
    pub fn as_pglinter_rules(&self) -> Option<Cow<'_, pgls_configuration::pglinter::Rules>> {
        self.pglinter.rules.as_ref().map(Cow::Borrowed)
    }

    /// It retrieves the severity based on the `code` of the rule and the current configuration.
    ///
    /// The code of the rule has the pattern `lint/{rule_name}`.
    ///
    /// It returns [None] if the `code` doesn't match any rule.
    pub fn get_severity_from_rule_code(
        &self,
        code: &Category,
    ) -> Option<pgls_diagnostics::Severity> {
        self.as_linter_rules()
            .and_then(|rules| rules.get_severity_from_code(code))
    }
}

fn to_linter_settings(
    working_directory: Option<PathBuf>,
    conf: LinterConfiguration,
) -> Result<LinterSettings, WorkspaceError> {
    Ok(LinterSettings {
        enabled: conf.enabled,
        rules: Some(conf.rules),
        groups: conf.groups,
        paths: PathFilter::new(working_directory, &conf.include, &conf.ignore)?,
    })
}

impl TryFrom<SplinterConfiguration> for SplinterSettings {
    type Error = WorkspaceError;

    /// ## Errors
    ///
    /// An ignore pattern that isn't a valid glob.
    fn try_from(conf: SplinterConfiguration) -> Result<Self, Self::Error> {
        conf.get_global_ignore_matcher()?;
        conf.rules.get_ignore_matchers()?;
        Ok(Self {
            enabled: conf.enabled,
            ignore: conf.ignore,
            rules: Some(conf.rules),
        })
    }
}

fn to_pglinter_settings(conf: PglinterConfiguration) -> PglinterSettings {
    PglinterSettings {
        enabled: conf.enabled,
        rules: Some(conf.rules),
    }
}

fn to_typecheck_settings(conf: TypecheckConfiguration) -> TypecheckSettings {
    TypecheckSettings {
        enabled: conf.enabled,
    }
}

fn to_file_settings(
    working_directory: Option<PathBuf>,
    config: Option<FilesConfiguration>,
    vcs_config_path: Option<PathBuf>,
    gitignore_matches: &[String],
) -> Result<Option<FilesSettings>, WorkspaceError> {
    let config = match config {
        Some(config) => Some(config),
        _ => {
            if vcs_config_path.is_some() {
                Some(FilesConfiguration::default())
            } else {
                None
            }
        }
    };
    let git_ignore = if let Some(vcs_config_path) = vcs_config_path {
        Some(to_git_ignore(vcs_config_path, gitignore_matches)?)
    } else {
        None
    };
    Ok(match config {
        Some(config) => Some(FilesSettings {
            max_size: config.max_size,
            git_ignore,
            paths: PathFilter::new(working_directory, &config.include, &config.ignore)?,
        }),
        _ => None,
    })
}

fn to_git_ignore(path: PathBuf, matches: &[String]) -> Result<Gitignore, WorkspaceError> {
    let mut gitignore_builder = GitignoreBuilder::new(path.clone());

    for the_match in matches {
        gitignore_builder
            .add_line(Some(path.clone()), the_match)
            .map_err(|err| {
                ConfigurationDiagnostic::InvalidIgnorePattern(InvalidIgnorePattern {
                    message: err.to_string(),
                    file_path: path.to_str().map(|s| s.to_string()),
                })
            })?;
    }
    let gitignore = gitignore_builder.build().map_err(|err| {
        ConfigurationDiagnostic::InvalidIgnorePattern(InvalidIgnorePattern {
            message: err.to_string(),
            file_path: path.to_str().map(|s| s.to_string()),
        })
    })?;
    Ok(gitignore)
}

/// Creates a [Matcher] from a [StringSet]
///
/// ## Errors
///
/// It can raise an error if the patterns aren't valid
pub fn to_matcher(
    working_directory: Option<PathBuf>,
    string_set: Option<&StringSet>,
) -> Result<Matcher, WorkspaceError> {
    let mut matcher = Matcher::empty();
    if let Some(working_directory) = working_directory {
        matcher.set_root(normalize_path(&working_directory))
    }
    if let Some(string_set) = string_set {
        for pattern in string_set.iter() {
            matcher.add_pattern(pattern).map_err(|err| {
                ConfigurationDiagnostic::new_invalid_ignore_pattern(
                    pattern.to_string(),
                    err.msg.to_string(),
                )
            })?;
        }
    }
    Ok(matcher)
}

/// Linter settings for the entire workspace
#[derive(Debug, Clone)]
pub struct LinterSettings {
    /// Enabled by default
    pub enabled: bool,

    /// List of rules
    pub rules: Option<pgls_configuration::linter::Rules>,

    /// The level of all rules of a group
    pub groups: pgls_configuration::linter::Groups,

    /// The files that are linted: `linter.include` and `linter.ignore`.
    pub paths: PathFilter,
}

impl LinterSettings {
    /// Whether the lint rules run on the file at `path`.
    pub fn is_linted(&self, path: &Path) -> bool {
        self.enabled && self.paths.contains(path)
    }
}

impl Default for LinterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: Some(pgls_configuration::linter::Rules::default()),
            groups: Default::default(),
            paths: PathFilter::default(),
        }
    }
}

/// Splinter (database linter) settings for the entire workspace
#[derive(Debug, Clone)]
pub struct SplinterSettings {
    /// Enabled by default
    pub enabled: bool,

    /// Global ignore patterns for database objects (applies to all rules)
    pub ignore: StringSet,

    /// List of rules
    pub rules: Option<pgls_configuration::splinter::Rules>,
}

impl Default for SplinterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            ignore: StringSet::default(),
            rules: Some(pgls_configuration::splinter::Rules::default()),
        }
    }
}

impl SplinterSettings {
    /// Convert settings back to SplinterConfiguration for use with splinter
    pub fn to_configuration(&self) -> pgls_configuration::splinter::SplinterConfiguration {
        pgls_configuration::splinter::SplinterConfiguration {
            enabled: self.enabled,
            ignore: self.ignore.clone(),
            rules: self.rules.clone().unwrap_or_default(),
        }
    }
}

/// Formatter settings for the entire workspace
#[derive(Debug, Clone)]
pub struct FormatterSettings {
    /// Enabled by default
    pub enabled: bool,

    /// Maximum line width before breaking. Default: 100.
    pub line_width: u16,

    /// Number of spaces (or tab width) for indentation. Default: 2.
    pub indent_size: u8,

    /// Indentation style: spaces or tabs. Default: spaces.
    pub indent_style: IndentStyle,

    /// Keyword casing: upper or lower. Default: lower.
    pub keyword_case: KeywordCase,

    /// Constant casing (NULL, TRUE, FALSE): upper or lower. Default: lower.
    pub constant_case: KeywordCase,

    /// Data type casing (text, varchar, int): upper or lower. Default: lower.
    pub type_case: KeywordCase,

    /// Where a comma sits when a list breaks: trailing or leading. Default: trailing.
    pub comma_style: CommaStyle,

    /// Where a boolean operator sits when a condition breaks: trailing or leading. Default: trailing.
    pub logical_operator_placement: LogicalOperatorPlacement,

    /// How a statement is laid out across lines: fit or expanded. Default: fit.
    pub layout: Layout,

    /// How VALUES rows are laid out: fit or expanded. Default: fit.
    pub values_row_layout: Layout,

    /// How an explicit cast is spelled: cast or operator. Default: cast.
    pub cast_style: CastStyle,

    /// Where the body of a clause starts: break or compact. Default: break.
    pub clause_body_style: ClauseBodyStyle,

    /// If true, the terminating semicolon goes on its own line when the statement spans several
    /// lines. Default: false.
    pub isolate_semicolon: bool,

    /// Function names mapped to the number of adjacent arguments in one logical group.
    pub function_argument_groups: pgls_configuration::FunctionArgumentGroups,

    /// If true, skip formatting of SQL and PL/pgSQL function and `DO` bodies (keep them
    /// verbatim). Default: false.
    pub skip_fn_bodies: bool,

    /// The files that are formatted: `format.include` and `format.ignore`.
    pub paths: PathFilter,
}

/// The files that are format strings of a host language.
#[derive(Debug, Default, Clone)]
pub struct TemplatingSettings {
    /// `templating.syntax`.
    pub syntax: Template,

    /// The files that are templates: `templating.include` and `templating.ignore`.
    pub paths: PathFilter,
}

impl TemplatingSettings {
    /// The settings of `templating`, with globs relative to `working_directory`.
    pub fn new(
        working_directory: Option<PathBuf>,
        conf: TemplatingConfiguration,
    ) -> Result<Self, WorkspaceError> {
        Ok(Self {
            syntax: conf.syntax,
            paths: PathFilter::new(working_directory, &conf.include, &conf.ignore)?,
        })
    }

    /// The template syntax of the file at `path`.
    pub fn template_of(&self, path: &Path) -> Template {
        if self.paths.contains(path) {
            self.syntax
        } else {
            Template::None
        }
    }
}

impl FormatterSettings {
    /// The settings of `format`, with globs relative to `working_directory`.
    pub fn new(
        working_directory: Option<PathBuf>,
        conf: FormatConfiguration,
    ) -> Result<Self, WorkspaceError> {
        let paths = PathFilter::new(working_directory, &conf.include, &conf.ignore)?;
        Ok(Self::with_paths(conf, paths))
    }

    fn with_paths(conf: FormatConfiguration, paths: PathFilter) -> Self {
        Self {
            enabled: conf.enabled,
            line_width: conf.line_width.get(),
            indent_size: conf.indent_size.get(),
            indent_style: conf.indent_style,
            keyword_case: conf.keyword_case,
            constant_case: conf.constant_case,
            type_case: conf.type_case,
            comma_style: conf.comma_style,
            logical_operator_placement: conf.logical_operator_placement,
            layout: conf.layout,
            values_row_layout: conf.values_row_layout,
            cast_style: conf.cast_style,
            clause_body_style: conf.clause_body_style,
            isolate_semicolon: conf.isolate_semicolon,
            function_argument_groups: conf.function_argument_groups,
            skip_fn_bodies: conf.skip_fn_bodies,
            paths,
        }
    }

    /// Whether the file at `path` is formatted.
    pub fn is_formatted(&self, path: &Path) -> bool {
        self.enabled && self.paths.contains(path)
    }
}

impl Default for FormatterSettings {
    /// The settings of a configuration without a `format` section: those of
    /// [`FormatConfiguration::default`], which formats every file.
    fn default() -> Self {
        Self::with_paths(FormatConfiguration::default(), PathFilter::default())
    }
}

/// Pglinter (database linter via pglinter extension) settings for the entire workspace
#[derive(Debug, Clone)]
pub struct PglinterSettings {
    /// Disabled by default (pglinter extension might not be installed)
    pub enabled: bool,

    /// List of rules
    pub rules: Option<pgls_configuration::pglinter::Rules>,
}

impl Default for PglinterSettings {
    fn default() -> Self {
        Self {
            enabled: false, // Disabled by default since pglinter extension might not be installed
            rules: Some(pgls_configuration::pglinter::Rules::default()),
        }
    }
}

/// Inlay hint settings for the entire workspace
#[derive(Debug, Clone)]
pub struct InlayHintsSettings {
    pub enabled: bool,
    pub parameter_names: pgls_configuration::inlay_hints::ParameterNameHints,
}

impl Default for InlayHintsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            parameter_names: Default::default(),
        }
    }
}

/// Semantic token settings for the entire workspace
#[derive(Debug, Clone)]
pub struct SemanticTokensSettings {
    pub enabled: bool,
}

impl Default for SemanticTokensSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Type checking settings for the entire workspace
#[derive(Debug, Clone)]
pub struct TypecheckSettings {
    /// Enabled by default
    pub enabled: bool,
}

impl Default for TypecheckSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// The password used when neither the configuration, `PGPASSWORD`, nor the password file has one.
pub const DEFAULT_DATABASE_PASSWORD: &str = "postgres";

/// Database settings for the entire workspace
#[derive(Clone)]
pub struct DatabaseSettings {
    pub enable_connection: bool,
    pub connection_string: Option<String>,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// The password from the configuration or `PGPASSWORD`. Without one, the connection looks
    /// it up in the password file and falls back to [`DEFAULT_DATABASE_PASSWORD`].
    pub password: Option<String>,
    pub database: String,
    /// The schemas that unqualified names are looked up in, from `db.searchPath`.
    pub search_path: Vec<String>,
    pub conn_timeout_secs: Duration,
    /// How long an executed statement may run. `None` keeps the `statement_timeout` of the
    /// database.
    pub statement_timeout: Option<Duration>,
    pub allow_statement_executions: bool,
    /// The server that `db.allowStatementExecutionsAgainst` is matched against: the `host`, unless
    /// `hostaddr` or a socket takes its place.
    pub statement_execution_host: String,
    /// The patterns of `db.allowStatementExecutionsAgainst` that are not valid globs.
    pub invalid_statement_execution_patterns: Vec<String>,
    /// Why `db.connectionString` is invalid. The connection is disabled then.
    pub connection_string_error: Option<String>,
    /// The catalog of `db.schemaFile`, which requests use when the database can't be. The
    /// workspace loads it when it applies the settings, see [`SchemaFiles`].
    pub schema_file: Option<SchemaFile>,
}

impl DatabaseSettings {
    /// Why statements cannot be executed against this database, or `None` if they can.
    pub fn statement_execution_disabled_reason(&self) -> Option<String> {
        if !self.enable_connection && self.schema_file.is_some() {
            return Some(format!(
                "Executing a statement {SCHEMA_FILE_NEEDS_DATABASE}"
            ));
        }
        if self.allow_statement_executions {
            return None;
        }

        let host = &self.statement_execution_host;
        let port = self.port;
        let database = &self.database;
        // A pattern can't name the port of an IPv6 address, see `pattern_names_port`.
        let (target, pattern) = if host.contains(':') {
            (format!("[{host}]:{port}/{database}"), format!("{host}/*"))
        } else {
            (
                format!("{host}:{port}/{database}"),
                format!("{host}:{port}/*"),
            )
        };
        let mut reason = format!(
            "Statement execution is disabled for `{target}`. Add a matching pattern to `db.allowStatementExecutionsAgainst`, e.g. [\"{pattern}\"]."
        );
        if !self.invalid_statement_execution_patterns.is_empty() {
            let patterns = self
                .invalid_statement_execution_patterns
                .iter()
                .map(|pattern| format!("`{pattern}`"))
                .collect::<Vec<_>>()
                .join(", ");
            reason.push_str(&format!(" Ignored invalid patterns: {patterns}."));
        }
        Some(reason)
    }
}

impl std::fmt::Debug for DatabaseSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseSettings")
            .field("enable_connection", &self.enable_connection)
            .field(
                "connection_string",
                &self.connection_string.as_ref().map(|_| "[redacted]"),
            )
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .field("database", &self.database)
            .field("search_path", &self.search_path)
            .field("conn_timeout_secs", &self.conn_timeout_secs)
            .field("statement_timeout", &self.statement_timeout)
            .field(
                "allow_statement_executions",
                &self.allow_statement_executions,
            )
            .field("statement_execution_host", &self.statement_execution_host)
            .field(
                "invalid_statement_execution_patterns",
                &self.invalid_statement_execution_patterns,
            )
            .field("connection_string_error", &self.connection_string_error)
            .field(
                "schema_file",
                &self
                    .schema_file
                    .as_ref()
                    .map(|schema_file| &schema_file.path),
            )
            .finish()
    }
}

impl Default for DatabaseSettings {
    fn default() -> Self {
        Self {
            enable_connection: false,
            connection_string: None,
            host: "127.0.0.1".to_string(),
            port: 5432,
            username: "postgres".to_string(),
            password: None,
            database: "postgres".to_string(),
            search_path: vec!["public".to_string()],
            conn_timeout_secs: Duration::from_secs(10),
            statement_timeout: Some(Duration::from_secs(60)),
            allow_statement_executions: false,
            statement_execution_host: "127.0.0.1".to_string(),
            invalid_statement_execution_patterns: Vec::new(),
            connection_string_error: None,
            schema_file: None,
        }
    }
}

impl From<PartialDatabaseConfiguration> for DatabaseSettings {
    #[cfg_attr(
        not(feature = "db"),
        allow(
            unused_mut,
            reason = "only the `db` feature reads the connection string"
        )
    )]
    fn from(value: PartialDatabaseConfiguration) -> Self {
        let d = DatabaseSettings::default();

        let connection_string = value.connection_string.and_then(|uri| {
            let trimmed = uri.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });

        let has_host = value.host.is_some();
        let mut database = value.database.unwrap_or(d.database);
        let mut host = value.host.unwrap_or(d.host);
        let mut port = value.port.unwrap_or(d.port);
        let mut username = value.username.unwrap_or(d.username);

        let disable_connection = value.disable_connection.is_some_and(|disabled| disabled);

        // Parse connection string to extract host/port/username/database (DB mode only). An
        // invalid one disables the connection instead of failing the whole configuration.
        let mut connection_string_error: Option<String> = None;
        #[cfg(feature = "db")]
        let mut socket = None;
        #[cfg(feature = "db")]
        if let Some(uri) = connection_string.as_ref() {
            match parse_connection_string(uri) {
                Ok(opts) => {
                    // we only extract the values we need for statement execution checks and connection key
                    host = opts.get_host().to_string();
                    socket = opts.get_socket().cloned();
                    port = opts.get_port();
                    username = opts.get_username().to_string();
                    // Postgres connects to the database named like the user by default, and
                    // `db.database` has no effect on a connection string.
                    database = opts
                        .get_database()
                        .unwrap_or(opts.get_username())
                        .to_string();
                }
                Err(error) if !disable_connection => {
                    warn!("{error} The database connection is disabled.");
                    connection_string_error = Some(error);
                }
                Err(_) => {}
            }
        }

        // "host" OR "connectionString" is the minimum required setting for database features
        // to be enabled.
        let enable_connection = (connection_string.is_some() || has_host)
            && !disable_connection
            && connection_string_error.is_none();

        #[cfg(feature = "db")]
        let statement_execution_host = if let Some(directory) = socket {
            directory.to_string_lossy().into_owned()
        } else if let Some(address) = connection_hostaddr(connection_string.as_deref())
            && !host.starts_with('/')
        {
            address.to_string()
        } else {
            host.clone()
        };
        #[cfg(not(feature = "db"))]
        let statement_execution_host = host.clone();

        // An invalid pattern is ignored rather than failing the whole configuration; the reason a
        // statement cannot be executed names it. A pattern that names a port only matches that
        // port, any other pattern matches every port.
        let target = format!("{statement_execution_host}/{database}");
        let target_with_port = format!("{statement_execution_host}:{port}/{database}");
        let mut allow_statement_executions = false;
        let mut invalid_statement_execution_patterns = Vec::new();
        for pattern in value
            .allow_statement_executions_against
            .iter()
            .flat_map(|set| set.iter())
        {
            match Glob::new(pattern) {
                Ok(glob) => {
                    let target = if pattern_names_port(pattern) {
                        &target_with_port
                    } else {
                        &target
                    };
                    allow_statement_executions |= glob.compile_matcher().is_match(target);
                }
                Err(err) => {
                    warn!(
                        "Ignoring invalid pattern `{pattern}` in `db.allowStatementExecutionsAgainst`: {err}"
                    );
                    invalid_statement_execution_patterns.push(pattern.clone());
                }
            }
        }

        Self {
            enable_connection,
            connection_string,

            port,
            username,
            // An empty password counts as none, as in libpq.
            password: value.password.filter(|password| !password.is_empty()),
            database,
            host,
            search_path: value
                .search_path
                .map_or(d.search_path, |set| set.into_iter().collect()),

            conn_timeout_secs: value
                .conn_timeout_secs
                .map(|s| Duration::from_secs(s.into()))
                .unwrap_or(d.conn_timeout_secs),
            statement_timeout: match value.statement_timeout_secs {
                Some(0) => None,
                Some(secs) => Some(Duration::from_secs(secs.into())),
                None => d.statement_timeout,
            },

            allow_statement_executions,
            statement_execution_host,
            invalid_statement_execution_patterns,
            connection_string_error,
            schema_file: None,
        }
    }
}

/// The end of the error of a feature that needs a database when only `db.schemaFile` is set.
pub const SCHEMA_FILE_NEEDS_DATABASE: &str = "needs a database connection: `db.schemaFile` only \
     serves the type checks, the lint rules, completions, hover and inlay hints.";

/// How large the file of `db.schemaFile` may be. The export of a database with 20,000 tables of
/// 10 columns and 20,000 functions has 90 MB and loads in 0.65 s, so a larger file is more likely
/// the wrong file than a schema, and would take seconds to load on every reload.
pub const SCHEMA_FILE_BYTES_MAX: u64 = 256 * 1024 * 1024;

/// The catalog of `db.schemaFile`, a file that `postgres-language-server schema-export` wrote.
#[derive(Clone)]
pub struct SchemaFile {
    /// The absolute path of the file.
    pub path: PathBuf,
    pub catalog: Arc<Snapshot>,
}

impl SchemaFile {
    /// The path of `db.schemaFile` in `configuration`, relative to `directory`, the folder of the
    /// configuration file.
    pub fn path_in(
        configuration: &PartialConfiguration,
        directory: Option<&Path>,
    ) -> Option<PathBuf> {
        let file = configuration
            .db
            .as_ref()?
            .schema_file
            .as_deref()
            .map(str::trim)
            .filter(|file| !file.is_empty())?;
        Some(normalize_path(&match directory {
            Some(directory) => directory.join(file),
            None => PathBuf::from(file),
        }))
    }

    /// Reads and parses the schema file at `path`.
    ///
    /// Cost: O(size of the file), once per application of the settings that name it, before the
    /// workspace locks its state: 20 ms for the 4.6 MB export of an empty database, 130 ms for
    /// 12 MB (2,000 tables of 10 columns and 2,000 functions), 650 ms for 90 MB (20,000 of each),
    /// in a release build. `check` of a file of 20,000 statements takes 0.5 s without a schema
    /// file, and 0.9 s, 1.2 s and 1.6 s with these, most of it the type checks that then run.
    ///
    /// ## Errors
    ///
    /// The file can't be read, is larger than [`SCHEMA_FILE_BYTES_MAX`], isn't a schema export,
    /// or was exported by a version before 0.27.
    fn load(path: &Path) -> Result<Self, String> {
        let size = std::fs::metadata(path)
            .map_err(|err| err.to_string())?
            .len();
        if size > SCHEMA_FILE_BYTES_MAX {
            warn!(
                "Not loading the schema file {}: {size} bytes is more than {SCHEMA_FILE_BYTES_MAX}",
                path.display()
            );
            return Err(format!(
                "it has {size} bytes, more than the {SCHEMA_FILE_BYTES_MAX} a schema file may have"
            ));
        }
        let json = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
        let catalog = Snapshot::from_json(&json)?;
        Ok(Self {
            path: path.to_path_buf(),
            catalog: Arc::new(catalog),
        })
    }
}

/// The schema files that some configurations name, loaded before they are applied, so that the
/// workspace doesn't read them while it holds the lock that requests wait for. Each file is
/// loaded once, also if several configurations name it.
#[derive(Default)]
pub struct SchemaFiles {
    files: HashMap<PathBuf, Result<SchemaFile, String>>,
}

impl SchemaFiles {
    /// Loads the schema files of `configurations`, each with the folder of its configuration file.
    pub fn load<'a>(
        configurations: impl IntoIterator<Item = (&'a PartialConfiguration, Option<&'a Path>)>,
    ) -> Self {
        let mut files = HashMap::new();
        for (configuration, directory) in configurations {
            if let Some(path) = SchemaFile::path_in(configuration, directory) {
                files
                    .entry(path)
                    .or_insert_with_key(|path| SchemaFile::load(path));
            }
        }
        Self { files }
    }

    /// The schema file of `configuration`, whose folder is `directory`, if it names one.
    ///
    /// ## Errors
    ///
    /// The schema file couldn't be loaded, or wasn't loaded by [`Self::load`].
    pub fn get(
        &self,
        configuration: &PartialConfiguration,
        directory: Option<&Path>,
    ) -> Result<Option<SchemaFile>, WorkspaceError> {
        let Some(path) = SchemaFile::path_in(configuration, directory) else {
            return Ok(None);
        };
        match self.files.get(&path) {
            Some(Ok(schema_file)) => Ok(Some(schema_file.clone())),
            Some(Err(reason)) => Err(ConfigurationDiagnostic::invalid_configuration(format!(
                "Couldn't load the schema file {} of `db.schemaFile`: {reason}",
                path.display()
            ))
            .into()),
            None => Err(WorkspaceError::runtime(&format!(
                "The schema file {} of `db.schemaFile` wasn't loaded.",
                path.display()
            ))),
        }
    }
}

/// Whether a pattern of `db.allowStatementExecutionsAgainst` names a port, as `localhost:54322/*`
/// does. That is the case if its host, the part before the first `/`, has exactly one `:`, so a
/// pattern for an IPv6 address like `::1/*` names no port.
fn pattern_names_port(pattern: &str) -> bool {
    let host = pattern.split('/').next().unwrap_or(pattern);
    host.matches(':').count() == 1
}

/// Parses `db.connectionString`. The error says why it is invalid without repeating it, as it may
/// contain a password.
#[cfg(feature = "db")]
fn parse_connection_string(uri: &str) -> Result<PgConnectOptions, String> {
    PgConnectOptions::from_str(uri).map_err(|err| {
        let reason = match err {
            sqlx::Error::Configuration(source) => source.to_string(),
            err => err.to_string(),
        };
        format!(
            "Invalid `db.connectionString`: {reason}. Expected a URL like `postgres://user:password@host:5432/database`."
        )
    })
}

/// The IP address that sqlx connects to instead of the host: `hostaddr` of the connection string,
/// or else `PGHOSTADDR`. sqlx doesn't expose it. A socket takes precedence over it.
#[cfg(feature = "db")]
pub(crate) fn connection_hostaddr(connection_string: Option<&str>) -> Option<std::net::IpAddr> {
    let url = connection_string.and_then(|uri| url::Url::parse(uri).ok());
    let parameter = url.and_then(|url| {
        url.query_pairs()
            .filter(|(key, _)| key == "hostaddr")
            .last()
            .map(|(_, value)| value.into_owned())
    });
    parameter
        .or_else(|| std::env::var("PGHOSTADDR").ok())
        .and_then(|hostaddr| hostaddr.parse().ok())
}

/// Why the `db.connectionString` of `configuration` is invalid, if it is. The database connection
/// is disabled while it is.
pub fn connection_string_error(configuration: &PartialDatabaseConfiguration) -> Option<String> {
    if configuration.disable_connection == Some(true) {
        return None;
    }
    #[cfg(feature = "db")]
    if let Some(uri) = configuration.connection_string.as_deref().map(str::trim)
        && !uri.is_empty()
    {
        return parse_connection_string(uri).err();
    }
    None
}

/// Filesystem settings for the entire workspace
#[derive(Debug, Clone)]
pub struct FilesSettings {
    /// File size limit in bytes
    pub max_size: NonZeroU64,

    /// `files.include` and `files.ignore`.
    pub paths: PathFilter,

    /// gitignore file patterns
    pub git_ignore: Option<Gitignore>,
}

/// Migration settings
#[derive(Debug, Clone)]
pub struct MigrationSettings {
    pub path: Option<MigrationsDir>,
    pub after: Option<MigrationVersion>,
    pub tool: MigrationTool,
    pub lint_down: bool,
}

impl Default for MigrationSettings {
    fn default() -> Self {
        Self {
            path: None,
            after: None,
            tool: MigrationTool::Plain,
            lint_down: true,
        }
    }
}

impl From<PartialMigrationsConfiguration> for MigrationSettings {
    fn from(value: PartialMigrationsConfiguration) -> Self {
        Self {
            tool: value.migration_tool(),
            path: value
                .migrations_dir
                .map(|migrations_dir| MigrationsDir::new(PathBuf::from(migrations_dir))),
            after: value.after,
            lint_down: value.lint_down.unwrap_or(true),
        }
    }
}

/// What is wrong with the migrations settings of a configuration that it can still apply, like an
/// `after` that isn't a version of the migration tool.
pub fn migrations_problems(configuration: &PartialConfiguration) -> Vec<String> {
    let Some(migrations) = &configuration.migrations else {
        return Vec::new();
    };
    let tool = migrations.migration_tool();
    // `0` ignores at most a first migration `0000`, so it is fine for every tool.
    migrations
        .after
        .as_ref()
        .filter(|after| **after != MigrationVersion::default())
        .map(MigrationVersion::text)
        .filter(|after| tool.version(after).is_none())
        .map(|after| {
            format!(
                "`migrations.after` is `{after}`, which is not a version of {} migrations, so no migration is ignored. Use the number that the file names start with, like `20250301120000`.",
                tool.name()
            )
        })
        .into_iter()
        .collect()
}

fn to_migration_settings(
    working_directory: Option<PathBuf>,
    conf: MigrationsConfiguration,
) -> MigrationSettings {
    MigrationSettings {
        tool: conf.migration_tool(),
        // The migrations directory is relative to the working directory.
        path: working_directory.map(|working_directory| {
            MigrationsDir::new(working_directory.join(conf.migrations_dir))
        }),
        after: conf.after,
        lint_down: conf.lint_down,
    }
}

impl FilesSettings {
    /// The files settings of a configuration, without applying the rest of it.
    pub fn from_configuration(
        configuration: &PartialConfiguration,
        working_directory: Option<PathBuf>,
        vcs_path: Option<PathBuf>,
        gitignore_matches: &[String],
    ) -> Result<Self, WorkspaceError> {
        Ok(to_file_settings(
            working_directory,
            configuration.files.clone().map(FilesConfiguration::from),
            vcs_path,
            gitignore_matches,
        )?
        .unwrap_or_default())
    }

    /// Whether a file is ignored by `files.ignore`/`files.include` or the VCS ignore file.
    pub fn is_ignored(&self, path: &Path) -> bool {
        !self.paths.contains(path)
            || self.git_ignore.as_ref().is_some_and(|ignore| {
                // `matched_path_or_any_parents` panics if `source` is not under the gitignore root.
                // This checks excludes absolute paths that are not a prefix of the base root.
                if !path.has_root() || path.starts_with(ignore.path()) {
                    // Because Postgres Language Server passes a list of paths,
                    // we use `matched_path_or_any_parents` instead of `matched`.
                    ignore
                        .matched_path_or_any_parents(path, path.is_dir())
                        .is_ignore()
                } else {
                    false
                }
            })
    }
}

fn is_dir(path: &Path) -> bool {
    path.is_dir() || (path.is_symlink() && std::fs::read_link(path).is_ok_and(|path| path.is_dir()))
}

/// The files that a section of the configuration applies to, from its `include` and `ignore`
/// globs.
#[derive(Debug, Default, Clone)]
pub struct PathFilter {
    /// The globs of `include`. Without any, every path is included.
    pub included: Matcher,
    /// The globs of `ignore`.
    pub ignored: Matcher,
}

impl PathFilter {
    /// The globs of `include` and `ignore`, relative to `working_directory`.
    pub fn new(
        working_directory: Option<PathBuf>,
        include: &StringSet,
        ignore: &StringSet,
    ) -> Result<Self, WorkspaceError> {
        Ok(Self {
            included: to_matcher(working_directory.clone(), Some(include))?,
            ignored: to_matcher(working_directory, Some(ignore))?,
        })
    }

    /// Whether the section applies to `path`: it is included and not ignored. A directory always
    /// counts as included, so that the files below it are matched on their own.
    pub fn contains(&self, path: &Path) -> bool {
        let is_included =
            self.included.is_empty() || is_dir(path) || self.included.matches_path(path);
        is_included && !self.ignored.matches_path(path)
    }
}

impl Default for FilesSettings {
    fn default() -> Self {
        Self {
            max_size: DEFAULT_FILE_SIZE_LIMIT,
            paths: PathFilter::default(),
            git_ignore: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use pgls_configuration::StringSet;
    use pgls_configuration::database::PartialDatabaseConfiguration;

    use proptest::prelude::*;

    use super::{
        DatabaseSettings, NestedSettings, Settings, SplinterSettings, WorkspaceSettings,
        migrations_problems,
    };
    use crate::workspace::ProjectKey;

    /// An invalid splinter ignore pattern is a configuration error, globally and per rule. It
    /// used to be dropped without a message.
    #[test]
    fn reports_an_invalid_splinter_ignore_pattern() {
        let settings = |json: &str| {
            let partial: pgls_configuration::splinter::PartialSplinterConfiguration =
                serde_json::from_str(json).unwrap();
            SplinterSettings::try_from(pgls_configuration::splinter::SplinterConfiguration::from(
                partial,
            ))
        };

        assert!(settings(r#"{ "ignore": ["public.my_table", "audit.*"] }"#).is_ok());
        assert!(settings(r#"{ "ignore": ["public.[a"] }"#).is_err());
        assert!(
            settings(
                r#"{ "rules": { "performance": { "noPrimaryKey": {
                    "level": "warn", "options": { "ignore": ["public.***"] }
                } } } }"#
            )
            .is_err()
        );
    }

    #[test]
    fn reports_an_after_that_is_not_a_version_of_the_tool() {
        let problems = |json: &str| migrations_problems(&serde_json::from_str(json).unwrap());
        assert!(problems(r#"{ "migrations": { "after": 20250301120000 } }"#).is_empty());
        assert!(problems(r#"{ "migrations": { "after": "0042" } }"#).is_empty());
        assert!(problems(r#"{ "migrations": { "after": 0 } }"#).is_empty());
        assert!(problems(r#"{ "migrations": { "migrationsDir": "migrations" } }"#).is_empty());
        assert_eq!(
            problems(r#"{ "migrations": { "tool": "goose", "after": "v1" } }"#),
            [
                "`migrations.after` is `v1`, which is not a version of goose migrations, so no migration is ignored. Use the number that the file names start with, like `20250301120000`."
            ]
        );
    }

    fn with_linter(enabled: bool) -> Settings {
        let mut settings = Settings::default();
        settings.linter.enabled = enabled;
        settings
    }

    /// The nested settings of the folder that contains the path, or else the root settings.
    fn linter_enabled(settings: &WorkspaceSettings, key: ProjectKey, path: &str) -> bool {
        settings
            .get_settings_for_path(key, Path::new(path))
            .unwrap()
            .linter
            .enabled
    }

    /// A file uses the deepest nested settings that contain it.
    #[test]
    fn a_path_uses_the_nearest_settings() {
        let mut settings = WorkspaceSettings::default();
        let key = settings.insert_project("/repo");
        settings.get_settings_mut(key).unwrap().linter.enabled = false;
        settings.set_nested_settings(
            key,
            vec![
                (PathBuf::from("/repo/db1"), with_linter(true)),
                (PathBuf::from("/repo/db1/legacy"), with_linter(false)),
                (PathBuf::from("/repo/db10"), with_linter(true)),
            ],
        );

        assert!(!linter_enabled(&settings, key, "/repo/a.sql"));
        assert!(linter_enabled(&settings, key, "/repo/db1/a.sql"));
        assert!(!linter_enabled(&settings, key, "/repo/db1/legacy/x/a.sql"));
        assert!(linter_enabled(&settings, key, "/repo/db10/a.sql"));
        assert!(!linter_enabled(&settings, key, "/repo/db2/a.sql"));
        // A path outside of the project uses its root settings.
        assert!(!linter_enabled(&settings, key, "/elsewhere/a.sql"));
    }

    /// A component of a path, with those that compare in a special way.
    fn component() -> impl Strategy<Value = std::ffi::OsString> {
        let names = [
            "db",
            "db",
            "db1",
            "DB",
            "a.sql",
            ".",
            "..",
            "",
            "ü",
            "C:",
            "a\\b",
            "untitled:Untitled-1",
        ];
        let names = names.map(std::ffi::OsString::from).to_vec();
        #[cfg(unix)]
        let names = {
            use std::os::unix::ffi::OsStringExt;
            let mut names = names;
            names.push(std::ffi::OsString::from_vec(b"\xff".to_vec()));
            names.push(std::ffi::OsString::from_vec(b"\xfe".to_vec()));
            names
        };
        proptest::sample::select(names)
    }

    /// Up to five components after one of `starts`, with repeated and trailing separators.
    ///
    /// Leaves out two spellings that the standard library compares as equal on Windows but hashes
    /// differently: `C:./db` for `C:db`, and `\\?\C:/db` for `\\?\C:\db`. The search for
    /// configuration files yields neither: it appends the names of folders to the root, and a
    /// verbatim root comes from Windows, with `\`.
    fn path_after(starts: &'static [&'static str]) -> impl Strategy<Value = PathBuf> {
        (
            proptest::sample::select(starts),
            proptest::collection::vec(component(), 0..6),
        )
            .prop_map(|(start, components)| {
                let is_verbatim = start.starts_with(r"\\?\");
                let separator = if is_verbatim { r"\" } else { "/" };
                let mut path = std::ffi::OsString::from(start);
                for (index, component) in components.into_iter().enumerate() {
                    if index > 0 || !start.is_empty() {
                        path.push(separator);
                    }
                    path.push(component);
                }
                PathBuf::from(path)
            })
    }

    const ROOTS: &[&str] = &[
        "/repo",
        "/repo/db",
        "/",
        "",
        r"C:\repo",
        r"\\?\C:\repo",
        r"C:\",
        r"\\?\C:\",
        r"\\server\share",
    ];
    const STARTS: &[&str] = &[
        "/repo",
        "/repo/",
        "/repo/db",
        "/private/repo",
        "/elsewhere",
        "/",
        "",
        "untitled:Untitled-1",
        r"C:\repo",
        r"c:\repo",
        r"C:\Repo",
        r"\\?\C:\repo",
        r"\\server\share",
        // The prefixes alone, which other paths start with without having them as ancestor.
        "C:",
        r"\\?\C:",
        r"\\?\UNC\server\share",
        r"\\?\UNC\server\share\repo",
        r"\\.\COM1",
    ];

    /// Settings that `number_of` recognises.
    fn numbered(number: usize) -> Settings {
        let mut settings = Settings::default();
        settings.db.conn_timeout_secs = std::time::Duration::from_secs(number as u64);
        settings
    }

    fn number_of(settings: &Settings) -> u64 {
        settings.db.conn_timeout_secs.as_secs()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        /// The index finds what a scan of every folder with `starts_with` finds, also after the
        /// configuration files are replaced, removed and added again.
        #[test]
        fn nested_settings_match_a_scan_of_every_folder(
            root in proptest::sample::select(ROOTS),
            real_path in proptest::option::of(Just(PathBuf::from("/private/repo"))),
            reloads in proptest::collection::vec(
                proptest::collection::vec(
                    prop_oneof![path_after(&[""]), path_after(STARTS)], 0..12),
                1..4,
            ),
            paths in proptest::collection::vec(path_after(STARTS), 1..12),
        ) {
            let root = Path::new(root);
            let mut settings = WorkspaceSettings::default();
            let key = settings.insert_project(root);
            settings.set_real_path(key, real_path);
            *settings.get_settings_mut(key).unwrap() = numbered(1_000);

            for folders in reloads {
                // Like `update_nested_settings`: below the root, each folder once, shallowest
                // first.
                let mut folders: Vec<PathBuf> = folders
                    .into_iter()
                    .map(|folder| root.join(folder))
                    .filter(|folder| folder != root && folder.starts_with(root))
                    .collect();
                folders.sort_by_key(|folder| (folder.components().count(), folder.clone()));

                let mut nested = NestedSettings::default();
                let mut scanned: Vec<(PathBuf, Settings)> = Vec::new();
                for (number, folder) in folders.into_iter().enumerate() {
                    let applied = scanned.iter().any(|(applied, _)| applied == &folder);
                    prop_assert_eq!(nested.contains(&folder), applied);
                    let above = scanned.iter().rev().find(|(above, _)| folder.starts_with(above));
                    prop_assert_eq!(
                        nested.nearest(&folder).map(number_of),
                        above.map(|(_, settings)| number_of(settings))
                    );
                    if !applied {
                        nested.insert(folder.clone(), numbered(number));
                        scanned.push((folder, numbered(number)));
                    }
                }
                settings.set_nested_settings(key, nested.into_entries());

                scanned.sort_by(|(a, _), (b, _)| {
                    (b.components().count().cmp(&a.components().count())).then_with(|| a.cmp(b))
                });
                let order: Vec<_> = settings.get_all_settings(key).skip(1)
                    .map(|(folder, settings)| (folder.to_path_buf(), number_of(settings)))
                    .collect();
                let expected: Vec<_> = scanned.iter()
                    .map(|(folder, settings)| (folder.clone(), number_of(settings)))
                    .collect();
                prop_assert_eq!(order, expected);

                let folders = scanned.iter().map(|(folder, _)| folder.join("a.sql"));
                for path in paths.iter().cloned().chain(folders) {
                    let found = settings.get_settings_for_path(key, &path).unwrap();
                    let scan = scanned.iter().find(|(folder, _)| found.path().starts_with(folder));
                    prop_assert_eq!(
                        number_of(&found),
                        scan.map_or(1_000, |(_, settings)| number_of(settings)),
                        "{:?} resolved to {:?}", path, found.path()
                    );
                }
            }
        }
    }

    /// A folder that is only the prefix of a Windows path contains the paths below its root.
    #[cfg(windows)]
    #[test]
    fn a_bare_prefix_contains_the_paths_below_its_root() {
        for (folder, path) in [
            ("C:", r"c:\repo\a.sql"),
            (r"\\?\C:", r"\\?\C:\repo\a.sql"),
            (r"\\server\share", r"\\server\share\a.sql"),
            (r"\\?\UNC\server\share", r"\\?\UNC\server\share\a.sql"),
        ] {
            let mut settings = WorkspaceSettings::default();
            let key = settings.insert_project("");
            settings.set_nested_settings(key, vec![(PathBuf::from(folder), with_linter(false))]);
            assert!(
                !linter_enabled(&settings, key, path),
                "{folder} contains {path}"
            );
        }
    }

    #[test]
    fn a_relative_path_is_relative_to_the_root_of_the_project() {
        let mut settings = WorkspaceSettings::default();
        let key = settings.insert_project("/repo");
        settings.set_nested_settings(key, vec![(PathBuf::from("/repo/db"), with_linter(false))]);

        assert!(!linter_enabled(&settings, key, "db/a.sql"));
        assert!(linter_enabled(&settings, key, "a.sql"));
    }

    /// Projects are independent: each one has its own nested settings.
    #[test]
    fn projects_have_their_own_nested_settings() {
        let mut settings = WorkspaceSettings::default();
        let one = settings.insert_project("/one");
        let two = settings.insert_project("/two");
        settings.set_nested_settings(one, vec![(PathBuf::from("/one/db"), with_linter(false))]);

        assert!(!linter_enabled(&settings, one, "/one/db/a.sql"));
        assert!(linter_enabled(&settings, two, "/one/db/a.sql"));
        assert_eq!(settings.get_all_settings(one).count(), 2);
        assert_eq!(settings.get_all_settings(two).count(), 1);
    }

    #[test]
    fn removing_a_project_removes_its_nested_settings() {
        let mut settings = WorkspaceSettings::default();
        let key = settings.insert_project("/repo");
        settings.set_nested_settings(key, vec![(PathBuf::from("/repo/db"), with_linter(false))]);

        settings.remove_project(Path::new("/repo"));

        assert_eq!(settings.get_project_key(Path::new("/repo")), None);
        assert_eq!(settings.get_all_settings(key).count(), 0);
        assert!(
            settings
                .get_settings_for_path(key, Path::new("/repo/db/a.sql"))
                .is_none()
        );
    }

    #[test]
    fn should_identify_not_allowed_statement_executions() {
        let partial_config = PartialDatabaseConfiguration {
            allow_statement_executions_against: Some(StringSet::from_iter(vec![String::from(
                "localhost/*",
            )])),
            host: Some("production".into()),
            database: Some("test-db".into()),
            ..Default::default()
        };

        let config = DatabaseSettings::from(partial_config);

        assert!(!config.allow_statement_executions);
        assert_eq!(
            config.statement_execution_disabled_reason().as_deref(),
            Some(
                "Statement execution is disabled for `production:5432/test-db`. Add a matching pattern to `db.allowStatementExecutionsAgainst`, e.g. [\"production:5432/*\"]."
            )
        );
    }

    #[test]
    fn ignores_invalid_statement_execution_patterns() {
        let partial_config = PartialDatabaseConfiguration {
            allow_statement_executions_against: Some(StringSet::from_iter(vec![
                String::from("local[host/*"),
                String::from("localhost/*"),
            ])),
            host: Some("localhost".into()),
            database: Some("test-db".into()),
            ..Default::default()
        };

        let config = DatabaseSettings::from(partial_config);

        assert!(config.allow_statement_executions);
        assert_eq!(
            config.invalid_statement_execution_patterns,
            ["local[host/*"]
        );
    }

    #[test]
    fn names_invalid_statement_execution_patterns_in_disabled_reason() {
        let partial_config = PartialDatabaseConfiguration {
            allow_statement_executions_against: Some(StringSet::from_iter(vec![String::from(
                "local[host/*",
            )])),
            host: Some("localhost".into()),
            database: Some("test-db".into()),
            ..Default::default()
        };

        let config = DatabaseSettings::from(partial_config);

        assert!(!config.allow_statement_executions);
        assert!(
            config
                .statement_execution_disabled_reason()
                .unwrap()
                .ends_with("Ignored invalid patterns: `local[host/*`.")
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn connection_string_enables_statement_executions_matching_host() {
        let partial_config = PartialDatabaseConfiguration {
            connection_string: Some(
                "postgres://postgres:postgres@localhost:5432/test-db".to_string(),
            ),
            allow_statement_executions_against: Some(StringSet::from_iter(vec![String::from(
                "localhost/*",
            )])),
            ..Default::default()
        };

        let config = DatabaseSettings::from(partial_config);

        assert!(config.enable_connection);
        assert!(config.allow_statement_executions)
    }

    #[cfg(feature = "db")]
    #[test]
    fn connection_string_respects_statement_execution_filters() {
        let partial_config = PartialDatabaseConfiguration {
            connection_string: Some(
                "postgres://postgres:postgres@prod-host:5432/prod-db".to_string(),
            ),
            allow_statement_executions_against: Some(StringSet::from_iter(vec![String::from(
                "localhost/*",
            )])),
            ..Default::default()
        };

        let config = DatabaseSettings::from(partial_config);

        assert!(!config.allow_statement_executions)
    }

    /// Without a database, the connection goes to the one named like the user, whatever
    /// `db.database` says.
    #[cfg(feature = "db")]
    #[test]
    fn connection_string_without_a_database_is_matched_with_the_user() {
        // sqlx takes the database from the environment first.
        if std::env::var_os("PGDATABASE").is_some() {
            eprintln!("skipped: PGDATABASE is set");
            return;
        }
        let settings = |pattern: &str, database: Option<&str>| {
            DatabaseSettings::from(PartialDatabaseConfiguration {
                connection_string: Some("postgres://prod@localhost:5432/".to_string()),
                database: database.map(str::to_string),
                allow_statement_executions_against: Some(StringSet::from_iter(vec![
                    pattern.to_string(),
                ])),
                ..Default::default()
            })
        };

        assert_eq!(settings("*", None).database, "prod");
        assert!(!settings("localhost/postgres", None).allow_statement_executions);
        assert!(!settings("localhost/dev", Some("dev")).allow_statement_executions);
        assert!(settings("localhost/prod", None).allow_statement_executions);
    }

    #[cfg(feature = "db")]
    #[test]
    fn invalid_connection_string_disables_the_connection() {
        let partial_config = PartialDatabaseConfiguration {
            connection_string: Some(
                "postgres://postgres:hunter2@localhost:not-a-port/test-db".to_string(),
            ),
            allow_statement_executions_against: Some(StringSet::from_iter(vec![String::from(
                "*/*",
            )])),
            ..Default::default()
        };

        let error = super::connection_string_error(&partial_config);
        let config = DatabaseSettings::from(partial_config);

        assert!(!config.enable_connection);
        assert_eq!(config.connection_string_error, error);
        assert_eq!(
            error.as_deref(),
            Some(
                "Invalid `db.connectionString`: invalid port number. Expected a URL like `postgres://user:password@host:5432/database`."
            )
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn disabled_connection_ignores_invalid_connection_string() {
        let partial_config = PartialDatabaseConfiguration {
            connection_string: Some("host=localhost".to_string()),
            disable_connection: Some(true),
            ..Default::default()
        };

        assert_eq!(super::connection_string_error(&partial_config), None);
        let config = DatabaseSettings::from(partial_config);
        assert!(!config.enable_connection);
        assert_eq!(config.connection_string_error, None);
    }

    fn allows(patterns: &[&str], host: &str, port: u16, database: &str) -> bool {
        DatabaseSettings::from(PartialDatabaseConfiguration {
            allow_statement_executions_against: Some(StringSet::from_iter(
                patterns.iter().map(|pattern| pattern.to_string()),
            )),
            host: Some(host.into()),
            port: Some(port),
            database: Some(database.into()),
            ..Default::default()
        })
        .allow_statement_executions
    }

    #[test]
    fn patterns_with_a_port_only_match_that_port() {
        assert!(allows(
            &["127.0.0.1:54322/*"],
            "127.0.0.1",
            54322,
            "postgres"
        ));
        assert!(!allows(
            &["127.0.0.1:54322/*"],
            "127.0.0.1",
            5432,
            "postgres"
        ));
        assert!(allows(&["localhost:*/dev"], "localhost", 6543, "dev"));
        assert!(!allows(&["localhost:*/dev"], "localhost", 6543, "prod"));
        assert!(allows(&["*:5432/*"], "db.internal", 5432, "app"));
    }

    #[test]
    fn patterns_without_a_port_match_every_port() {
        assert!(allows(&["localhost/*"], "localhost", 5432, "postgres"));
        assert!(allows(&["localhost/*"], "localhost", 15432, "postgres"));
        assert!(allows(&["*"], "production", 5432, "postgres"));
        assert!(allows(&["::1/*"], "::1", 5432, "postgres"));
    }

    #[test]
    fn disabled_reason_suggests_a_pattern_with_the_port() {
        let config = DatabaseSettings::from(PartialDatabaseConfiguration {
            host: Some("::1".into()),
            port: Some(5433),
            database: Some("postgres".into()),
            ..Default::default()
        });

        assert_eq!(
            config.statement_execution_disabled_reason().as_deref(),
            Some(
                "Statement execution is disabled for `[::1]:5433/postgres`. Add a matching pattern to `db.allowStatementExecutionsAgainst`, e.g. [\"::1/*\"]."
            )
        );
    }

    #[cfg(feature = "db")]
    #[test]
    fn connection_string_port_is_matched() {
        let allows = |connection_string: &str| {
            DatabaseSettings::from(PartialDatabaseConfiguration {
                connection_string: Some(connection_string.to_string()),
                allow_statement_executions_against: Some(StringSet::from_iter([String::from(
                    "localhost:54322/*",
                )])),
                ..Default::default()
            })
            .allow_statement_executions
        };

        assert!(allows(
            "postgres://postgres:postgres@localhost:54322/postgres"
        ));
        // A production database reached through a tunnel on another local port.
        assert!(!allows(
            "postgres://postgres:postgres@localhost:15432/postgres"
        ));
    }

    /// `hostaddr` and a socket take the place of the host, so a pattern for the host doesn't allow
    /// them.
    #[cfg(feature = "db")]
    #[test]
    fn statement_executions_are_matched_with_the_server_connected_to() {
        let settings = |connection_string: &str, pattern: &str| {
            DatabaseSettings::from(PartialDatabaseConfiguration {
                connection_string: Some(connection_string.to_string()),
                allow_statement_executions_against: Some(StringSet::from_iter([
                    pattern.to_string()
                ])),
                ..Default::default()
            })
        };

        let address = "postgres://postgres@localhost:5432/app?hostaddr=10.0.0.5";
        assert!(!settings(address, "localhost/*").allow_statement_executions);
        assert!(settings(address, "10.0.0.5/*").allow_statement_executions);
        assert!(settings(address, "10.0.0.5:5432/app").allow_statement_executions);
        assert!(
            settings(address, "localhost/*")
                .statement_execution_disabled_reason()
                .is_some_and(|reason| reason.contains("`10.0.0.5:5432/app`"))
        );

        // sqlx prefers the socket.
        let socket = "postgres://postgres@localhost:5432/app?hostaddr=10.0.0.5&host=/run/prod";
        assert!(!settings(socket, "localhost/*").allow_statement_executions);
        assert!(!settings(socket, "10.0.0.5/*").allow_statement_executions);
        assert!(settings(socket, "/run/prod/app").allow_statement_executions);
    }

    #[test]
    fn statement_executions_are_disallowed_by_default() {
        assert!(!DatabaseSettings::default().allow_statement_executions);
    }
}
