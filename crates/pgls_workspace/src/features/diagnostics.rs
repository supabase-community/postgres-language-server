use pgls_analyse::RuleCategories;
use pgls_configuration::RuleSelector;
use pgls_diagnostics::Diagnostic;
use pgls_fs::PgLSPath;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullFileDiagnosticsParams {
    pub project_key: crate::workspace::ProjectKey,
    pub path: PgLSPath,
    pub categories: RuleCategories,
    /// At most this many diagnostics are returned, the most severe first.
    pub max_diagnostics: u32,
    pub only: Vec<RuleSelector>,
    pub skip: Vec<RuleSelector>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullDiagnosticsResult {
    pub diagnostics: Vec<pgls_diagnostics::serde::Diagnostic>,
    /// How many diagnostics `max_diagnostics` left out.
    pub skipped_diagnostics: u32,
    /// The client's version of the document whose text the diagnostics are for. `None` if they
    /// don't depend on it: the path is ignored or no settings apply, or they are the database's.
    pub version: Option<i32>,
    /// Whether the pull stopped before it finished, because the request was cancelled or the
    /// document changed, e.g. by an edit or by a settings change. It has no diagnostics then,
    /// which doesn't mean that the document has none.
    pub stopped: bool,
    /// Whether the settings use a database that the pull couldn't use, e.g. because it can't be
    /// reached: the diagnostics lack those that need its catalog.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_database: bool,
    /// Whether the catalog of the database is still loading, see [`crate::catalog_wait`]. After a
    /// schema change, the diagnostics are those with the catalog from before it. Otherwise
    /// (`without_database`) they are only those that are the same with any catalog, and a pull once
    /// it's loaded has these and more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    /// Which loaded catalog of the database the diagnostics are from, as in
    /// [`CheckSchemaResult::catalog`]. `None` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<u64>,
    /// Which database the settings of the path use: the same number for the same database, for as
    /// long as the process lives. `None` without one. Only for callers in the same process.
    #[serde(skip)]
    pub database: Option<u64>,
}

impl PullDiagnosticsResult {
    /// The result of a pull that stopped before it finished, see [PullDiagnosticsResult::stopped].
    pub fn stopped() -> Self {
        Self {
            stopped: true,
            ..Self::default()
        }
    }

    /// At most `max_diagnostics` of `diagnostics`: if there are more, the most severe ones, each
    /// severity in the order of `diagnostics`.
    pub fn limited(
        mut diagnostics: Vec<pgls_diagnostics::serde::Diagnostic>,
        max_diagnostics: u32,
    ) -> Self {
        let max = usize::try_from(max_diagnostics).unwrap_or(usize::MAX);
        let skipped = diagnostics.len().saturating_sub(max);
        if skipped > 0 {
            // The sort is stable.
            diagnostics.sort_by_key(|diagnostic| std::cmp::Reverse(diagnostic.severity()));
            diagnostics.truncate(max);
        }
        Self {
            diagnostics,
            skipped_diagnostics: u32::try_from(skipped).unwrap_or(u32::MAX),
            version: None,
            stopped: false,
            without_database: false,
            provisional: false,
            catalog: None,
            database: None,
        }
    }
}

/// How many paths [`CheckDatabaseConnectionParams::paths`] can have. `check` sends one per folder
/// with SQL files, so only a huge repository has more. This keeps the request at about a megabyte;
/// past it, the databases of the whole project are checked, so that none is skipped silently.
pub const CONNECTION_CHECK_PATHS_MAX: usize = 10_000;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckDatabaseConnectionParams {
    /// The project whose databases are checked.
    pub project_key: crate::workspace::ProjectKey,
    /// The file whose database is checked: the one of the settings that apply to it. Without a
    /// path and `paths`, the databases of the root settings and of every nested configuration file
    /// are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PgLSPath>,
    /// More files whose databases are checked, each database once. An empty list adds none. With
    /// more than 10,000 paths, every database of the project is checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<PgLSPath>>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckDatabaseConnectionResult {
    /// Why the configured databases cannot be used, one message per database that can't.
    pub errors: Vec<String>,
    /// In how many milliseconds the first of the databases that can't be used is tried again,
    /// if they are backed off. A check before then finds them unusable without connecting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// Whether another request still loads the catalog of a database, for longer than the check
    /// waited. It's one of the errors, but says nothing about the connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loading: bool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckSchemaParams {
    pub project_key: crate::workspace::ProjectKey,
    /// The file whose database is checked: the one of the settings that apply to it.
    pub path: PgLSPath,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckSchemaResult {
    /// Which loaded catalog requests use now: another number for each that was loaded. Results of
    /// another one are outdated. `None` if none is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<u64>,
    /// Set if this request couldn't check the database, because it failed, or because another one is
    /// doing so or did a moment ago: in how many milliseconds it can be checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// Which database was checked, as in [`PullDiagnosticsResult::database`]: the settings of the
    /// path can have changed since the caller asked.
    #[serde(skip)]
    pub database: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PullDatabaseDiagnosticsParams {
    pub project_key: crate::workspace::ProjectKey,
    pub categories: RuleCategories,
    /// At most this many diagnostics are returned, the most severe first.
    pub max_diagnostics: u32,
    pub only: Vec<RuleSelector>,
    pub skip: Vec<RuleSelector>,
}
