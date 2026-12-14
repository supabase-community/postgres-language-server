//! Migration tools: everything the language server knows about a tool is one [`MigrationTool`].
//!
//! Every method of the enum matches every tool, so one place shows what each tool does. What is
//! longer than a line lives in the tool's module, like the markers of dbmate in `dbmate.rs`. What
//! tools share is written once: the file names here, the marker comments and the units of a file
//! in `markers.rs`, and finding projects in [`detect`].
//!
//! The workspace asks the tool of a file's settings two things, and keeps the answers:
//! - [`MigrationTool::file`]: what the path says, like the version of the migration.
//! - [`MigrationTool::read`]: what the text says, like its up and down sections, and what the
//!   tool replaces in it before it runs it, like goose's `ENVSUB`.
//!
//! For the diagnostics of a migration, it also asks [`MigrationTool::psql_diagnostics`]: the psql
//! syntax that the tool can't run.
//!
//! `init` asks every tool for its projects with [`detect::find_projects`].
//!
//! The tools:
//! - [`MigrationTool::Plain`]: no tool, every file is one migration.
//! - [`MigrationTool::Supabase`]: the Supabase CLI. Every file is one migration.
//! - [`MigrationTool::Dbmate`] and [`MigrationTool::Goose`]: up and down sections in one file,
//!   separated by marker comments.

mod dbmate;
pub mod detect;
mod goose;
mod markers;
mod psql;
mod supabase;

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use pgls_fs::FileSystem;
use pgls_text_size::TextRange;
use serde::{Deserialize, Serialize};

pub use detect::{Detected, LocalDatabase, Root};
pub use markers::{Direction, SectionMarkerDiagnostic, Unit};
pub use pgls_templating::Preprocessed;
pub use psql::PsqlSyntaxDiagnostic;

// The value of `migrations.tool`: the doc comments are the documentation of the setting.
/// The migration tool that runs the migration files.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum MigrationTool {
    /// The whole file is one migration (default).
    #[default]
    #[serde(rename = "none")]
    Plain,
    /// The Supabase CLI. Every file is one migration.
    Supabase,
    /// `-- migrate:up` and `-- migrate:down` of dbmate. `transaction:false` runs the section
    /// without a transaction, but still as one query.
    Dbmate,
    /// `-- +goose Up` and `-- +goose Down` of goose. `-- +goose NO TRANSACTION` runs the file
    /// without a transaction, statement by statement.
    Goose,
}

/// The value of `--migration-tool`.
impl FromStr for MigrationTool {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "none" => Ok(Self::Plain),
            "supabase" => Ok(Self::Supabase),
            "dbmate" => Ok(Self::Dbmate),
            "goose" => Ok(Self::Goose),
            _ => Err(
                "Value not supported for the migration tool. Use 'none', 'supabase', 'dbmate' or 'goose'.",
            ),
        }
    }
}

impl MigrationTool {
    /// The tools, in the order `init` reports their projects.
    pub const ALL: [MigrationTool; 4] = [Self::Supabase, Self::Dbmate, Self::Goose, Self::Plain];

    /// The name of the tool, as its users know it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain SQL",
            Self::Supabase => "Supabase",
            Self::Dbmate => "dbmate",
            Self::Goose => "goose",
        }
    }

    /// The project of the tool in `root`, for `init`, if the tool has a reliable sign of its
    /// projects.
    pub fn detect(self, fs: &dyn FileSystem, root: &Root) -> Option<Detected> {
        match self {
            // Plain SQL files have no sign of a project.
            Self::Plain => None,
            Self::Supabase => supabase::detect(fs, root),
            Self::Dbmate => dbmate::detect(fs, root),
            // goose has no configuration file and no migrations folder of its own.
            Self::Goose => None,
        }
    }

    /// What the tool keeps in the database it migrates.
    pub fn database(self) -> Database {
        let history = match self {
            // Plain SQL files are run by hand, which records nothing.
            Self::Plain => None,
            // The Supabase CLI keeps its migrations and seed files in the schema.
            Self::Supabase => Some(History::Schema("supabase_migrations")),
            // The default of `--migrations-table`.
            Self::Dbmate => Some(History::Table("schema_migrations")),
            Self::Goose => Some(History::Table("goose_db_version")),
        };
        Database { history }
    }

    /// The folder of the migrations in a project of the tool, relative to the project, if the
    /// tool has one by default.
    pub fn default_dir(self) -> Option<&'static str> {
        match self {
            Self::Plain | Self::Goose => None,
            Self::Supabase => Some("supabase/migrations"),
            Self::Dbmate => Some(dbmate::DBMATE_MIGRATIONS_DIR),
        }
    }

    /// What the path of a file says, given `migrations.migrationsDir`: whether it is a
    /// migration, and its version.
    ///
    /// Every tool names its files the same way, `<version>_<name>.sql`, see [`numbered`].
    pub fn file(self, path: &Path, migrations_dir: &MigrationsDir) -> FileInfo {
        numbered(path, migrations_dir, |text| self.version(text))
    }

    /// The version of a migration in the tool's format, like the number that starts the name of
    /// its file.
    ///
    /// Every tool numbers its migrations, see [`number`].
    pub fn version(self, text: &str) -> Option<Version> {
        number(text)
    }

    /// How the tool runs the text of a migration file: its units, the problems with its markers,
    /// and what the tool replaces in it.
    ///
    /// Markers are found line by line, like the migration tools do, without looking at the SQL.
    pub fn read(self, text: &str) -> Script {
        match self {
            // The file is one migration, whatever its comments say.
            Self::Plain => Script::default(),
            // The Supabase CLI runs every migration file as one migration.
            Self::Supabase => Script::default(),
            Self::Dbmate => dbmate::read(text),
            Self::Goose => goose::read(text),
        }
    }

    /// `text` as the tool would run it, with a sample value for each part that it replaces, like
    /// an expansion of goose's `ENVSUB`, see [`pgls_templating::Expansion::render`].
    #[cfg(feature = "testing")]
    pub fn render(self, text: &str) -> String {
        match self {
            Self::Goose => {
                pgls_templating::Expansion::render(text, &goose::envsub_expansions(text))
            }
            Self::Plain | Self::Supabase | Self::Dbmate => text.to_string(),
        }
    }

    /// The psql meta-commands and variables in the text of a migration, if the tool runs it
    /// without psql. Postgres receives them as written and rejects them.
    pub fn psql_diagnostics(self, text: &str) -> Vec<PsqlSyntaxDiagnostic> {
        match self {
            // Plain SQL files are run by hand, often with psql.
            Self::Plain => Vec::new(),
            // The Supabase CLI sends the statements one by one:
            // https://github.com/supabase/cli/blob/4917b23eca3248faa5bda108a7f7c71093a9b5c9/apps/cli/src/command-internal/migration-apply.ts#L431-L436
            // dbmate sends each section as one query:
            // https://github.com/amacneil/dbmate/blob/744050a0e7b3c10f3831c3039e18a9c8d1a2c00d/pkg/dbmate/db.go#L438-L440
            // goose sends the statements one by one:
            // https://github.com/pressly/goose/blob/e1ba75a648286c2b1224f3b3d1e0b15280e4c45d/migration_sql.go#L37-L39
            Self::Supabase | Self::Dbmate | Self::Goose => {
                PsqlSyntaxDiagnostic::all_in(text, self.name())
            }
        }
    }
}

/// What a migration tool keeps in the database it migrates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Database {
    /// Where the tool records the migrations it ran, if it does.
    pub history: Option<History>,
}

/// Where a migration tool records the migrations it ran. Completions rank it low, since a
/// migration rarely queries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum History {
    /// A table of this name, in any schema.
    Table(&'static str),
    /// Every table of this schema.
    Schema(&'static str),
}

/// What the path of a file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub role: Role,
    /// The version of a migration whose name has one. `migrations.after` compares it.
    pub version: Option<Version>,
}

/// What a file is to the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A migration, in the migrations folder. Migration-only rules run on it.
    Migration,
    /// Any other file.
    Other,
}

/// The version of a migration. Versions of one tool are ordered.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    /// A number, like the timestamp of `20240101120000_init.sql` or the `1` of `0001_init.sql`.
    Number(u64),
}

/// How a tool runs the text of a migration file.
#[derive(Debug, Default, Clone)]
pub struct Script {
    /// The parts of the file that the tool runs on their own, in file order. A file without
    /// markers has none, and is one migration.
    pub units: Vec<Unit>,
    /// Lines that look like markers, but that the tool reads differently, with what the tool
    /// does with them.
    look_alikes: Vec<(TextRange, &'static str)>,
    /// What the tool says about statements before the first unit, if it rejects them.
    before_first_unit: Option<String>,
    /// What the tool replaces in the file before it runs it, like goose's `ENVSUB`, or `None` if
    /// it runs the file as written. Its text is what the analysis splits and parses.
    pub preprocessed: Option<Preprocessed>,
}

impl Script {
    /// The problems with the markers of the file, given its statements: statements before the
    /// first marker, which the tools reject, and lines that look like markers but that the tools
    /// read as plain comments.
    pub fn marker_diagnostics(&self, statements: &[TextRange]) -> Vec<SectionMarkerDiagnostic> {
        let mut diagnostics: Vec<SectionMarkerDiagnostic> = self
            .look_alikes
            .iter()
            .map(|(span, message)| SectionMarkerDiagnostic::new(*span, message))
            .collect();
        if let (Some(first), Some(message)) = (self.units.first(), &self.before_first_unit) {
            diagnostics.extend(
                statements
                    .iter()
                    .take_while(|statement| statement.start() < first.range.start())
                    .map(|statement| SectionMarkerDiagnostic::new(*statement, message)),
            );
        }
        diagnostics.sort_by_key(|diagnostic| diagnostic.span.start());
        diagnostics
    }
}

/// The migrations folder of a project, `migrations.migrationsDir`, with its symlinks resolved
/// once. [`MigrationTool::file`] is asked about every file several times per run, and resolving
/// both paths each time took about a tenth of `check` on 20,000 files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationsDir {
    path: PathBuf,
    /// The real path of the folder, `None` if it didn't exist when the settings were read: it is
    /// then resolved on each use, so that a folder created later is found.
    canonical: Option<PathBuf>,
}

impl MigrationsDir {
    pub fn new(path: PathBuf) -> Self {
        let canonical = path.canonicalize().ok();
        Self { path, canonical }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn canonical(&self) -> Option<Cow<'_, Path>> {
        match &self.canonical {
            Some(canonical) => Some(Cow::Borrowed(canonical)),
            None => self.path.canonicalize().ok().map(Cow::Owned),
        }
    }
}

/// A file in the migrations folder is a migration. Its version is the number that starts its
/// name, `<version>_<name>.sql`, or the name of its folder, `<version>_<name>/up.sql`.
fn numbered(
    path: &Path,
    migrations_dir: &MigrationsDir,
    version: impl Fn(&str) -> Option<Version>,
) -> FileInfo {
    if !is_in_migrations_dir(path, migrations_dir) {
        return FileInfo {
            role: Role::Other,
            version: None,
        };
    }

    // In the "root" pattern, all files are directly within the migrations directory, and their
    // names follow <timestamp>_<name>.sql. This is used by Supabase. In the "subdirectory"
    // pattern, each migration is in a subdirectory named <timestamp>_<name>. This is used by
    // Prisma and Drizzle.
    let version_of = |name: Option<&std::ffi::OsStr>| {
        let (number, _name) = name?.to_str()?.split_once('_')?;
        version(number)
    };
    FileInfo {
        role: Role::Migration,
        version: version_of(path.file_name())
            .or_else(|| version_of(path.parent().and_then(Path::file_name))),
    }
}

/// A number with leading zeros, like `000201`, `0000` or `20240101120000`.
fn number(text: &str) -> Option<Version> {
    text.parse().ok().map(Version::Number)
}

/// Whether the path is inside the migrations directory: below it as written, or relative to the
/// working directory, or else once the symlinks of both are resolved.
fn is_in_migrations_dir(path: &Path, migrations_dir: &MigrationsDir) -> bool {
    if path.starts_with(&migrations_dir.path) {
        return true;
    }
    // The CLI names the files relative to the working directory, while the folder is absolute.
    // Without `..`, the absolute path is below the folder exactly when the relative one is.
    if path.is_relative()
        && migrations_dir.path.is_absolute()
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
        && std::path::absolute(path)
            .is_ok_and(|absolute| absolute.starts_with(&migrations_dir.path))
    {
        return true;
    }
    let Some(canonical_dir) = migrations_dir.canonical() else {
        return false;
    };
    path.canonicalize()
        .is_ok_and(|canonical_child| canonical_child.starts_with(&canonical_dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn psql_syntax_is_reported_for_the_tools_that_run_migrations_without_psql() {
        let text = "\\set ON_ERROR_STOP on\ncreate table t (a int[]);\nselect a[1:n], :'v', '\\' from t;\n";
        for tool in [
            MigrationTool::Supabase,
            MigrationTool::Dbmate,
            MigrationTool::Goose,
        ] {
            let spans: Vec<&str> = tool
                .psql_diagnostics(text)
                .iter()
                .map(|diagnostic| &text[diagnostic.span])
                .collect();
            assert_eq!(spans, ["\\set ON_ERROR_STOP on", ":'v'"], "{}", tool.name());
        }
        assert!(MigrationTool::Plain.psql_diagnostics(text).is_empty());
    }

    pub(crate) fn sections(text: &str, tool: MigrationTool) -> Vec<(&str, Direction, bool)> {
        tool.read(text)
            .units
            .into_iter()
            .map(|unit| (&text[unit.range], unit.direction, unit.transaction))
            .collect()
    }

    pub(crate) fn marker_problems(text: &str, tool: MigrationTool) -> Vec<(&str, String)> {
        let statements: Vec<TextRange> = pgls_statement_splitter::split(text).ranges;
        tool.read(text)
            .marker_diagnostics(&statements)
            .into_iter()
            .map(|diagnostic| (&text[diagnostic.span], diagnostic.message.to_string()))
            .collect()
    }

    #[test]
    fn plain_sql_has_no_markers() {
        let text = "-- migrate:up\nselect 1;\n-- +goose Down\n";
        assert!(sections(text, MigrationTool::Plain).is_empty());
        assert!(marker_problems(text, MigrationTool::Plain).is_empty());
        assert!(sections("select 1;", MigrationTool::Dbmate).is_empty());
    }

    fn setup() -> TempDir {
        TempDir::new().expect("Failed to create temp dir")
    }

    fn version_of(path: &Path, migrations_dir: &Path) -> Option<Version> {
        let file = numbered(
            path,
            &MigrationsDir::new(migrations_dir.to_path_buf()),
            number,
        );
        assert_eq!(file.role == Role::Migration, file.version.is_some());
        file.version
    }

    #[test]
    fn test_get_migration_root_pattern() {
        let temp_dir = setup();
        let migrations_dir = temp_dir.path().to_path_buf();
        let path = migrations_dir.join("1234567890_create_users.sql");
        fs::write(&path, "").unwrap();

        assert_eq!(
            version_of(&path, &migrations_dir),
            Some(Version::Number(1234567890))
        );
    }

    #[test]
    fn test_get_migration_subdirectory_pattern() {
        let temp_dir = setup();
        let migrations_dir = temp_dir.path().to_path_buf();
        let subdir = migrations_dir.join("1234567890_create_users");
        fs::create_dir(&subdir).unwrap();
        let path = subdir.join("up.sql");
        fs::write(&path, "").unwrap();

        assert_eq!(
            version_of(&path, &migrations_dir),
            Some(Version::Number(1234567890))
        );
    }

    #[test]
    fn test_get_migration_prefix_number() {
        let temp_dir = setup();
        let migrations_dir = temp_dir.path().to_path_buf();
        let path = migrations_dir.join("000201_a_migration.sql");
        fs::write(&path, "").unwrap();

        assert_eq!(
            version_of(&path, &migrations_dir),
            Some(Version::Number(201))
        );
    }

    #[test]
    fn test_get_migration_prefix_zero() {
        let temp_dir = setup();
        let migrations_dir = temp_dir.path().to_path_buf();
        let path = migrations_dir.join("0000_init.sql");
        fs::write(&path, "").unwrap();

        assert_eq!(version_of(&path, &migrations_dir), Some(Version::Number(0)));
    }

    #[test]
    fn test_get_migration_not_timestamp_in_filename() {
        let migrations_dir = PathBuf::from("/tmp/migrations");
        let path = migrations_dir.join("not_a_migration.sql");

        let file = numbered(&path, &MigrationsDir::new(migrations_dir), number);
        assert_eq!(file.role, Role::Migration);
        assert_eq!(file.version, None);
    }

    #[test]
    fn test_get_migration_outside_migrations_dir() {
        let migrations_dir = PathBuf::from("/tmp/migrations");
        let path = PathBuf::from("/tmp/other/1234567890_create_users.sql");

        let file = numbered(&path, &MigrationsDir::new(migrations_dir), number);
        assert_eq!(file.role, Role::Other);
        assert_eq!(file.version, None);
    }

    #[test]
    fn a_relative_path_below_the_working_directory_is_in_it() {
        let working_directory = std::env::current_dir().unwrap();
        let migrations_dir = MigrationsDir::new(working_directory.join("migrations"));
        let file = numbered(
            Path::new("migrations/0001_init.sql"),
            &migrations_dir,
            number,
        );
        assert_eq!(file.role, Role::Migration);
        assert_eq!(file.version, Some(Version::Number(1)));

        let file = numbered(Path::new("other/0001_init.sql"), &migrations_dir, number);
        assert_eq!(file.role, Role::Other);
        // `..` can leave the folder, so it is only below it once resolved.
        let file = numbered(
            Path::new("migrations/../other/0001_init.sql"),
            &migrations_dir,
            number,
        );
        assert_eq!(file.role, Role::Other);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_reached_through_a_symlink_is_in_the_folder() {
        let temp_dir = setup();
        let migrations_dir = temp_dir.path().join("migrations");
        fs::create_dir(&migrations_dir).unwrap();
        fs::write(migrations_dir.join("0001_init.sql"), "").unwrap();
        let link = temp_dir.path().join("link");
        std::os::unix::fs::symlink(&migrations_dir, &link).unwrap();

        let migrations_dir = MigrationsDir::new(migrations_dir);
        let file = numbered(&link.join("0001_init.sql"), &migrations_dir, number);
        assert_eq!(file.role, Role::Migration);
        // A folder created after the settings were read is still found.
        let later = MigrationsDir::new(temp_dir.path().join("later"));
        fs::create_dir(temp_dir.path().join("later")).unwrap();
        fs::write(temp_dir.path().join("later/0002_b.sql"), "").unwrap();
        std::os::unix::fs::symlink(temp_dir.path().join("later"), temp_dir.path().join("link2"))
            .unwrap();
        let file = numbered(&temp_dir.path().join("link2/0002_b.sql"), &later, number);
        assert_eq!(file.role, Role::Migration);
    }
}
