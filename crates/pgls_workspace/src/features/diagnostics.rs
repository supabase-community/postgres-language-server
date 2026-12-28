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
    /// The version of the schema when the pull began, if its settings use a database.
    #[serde(skip)]
    pub schema: Option<crate::workspace::maintenance::SchemaVersion>,
    /// Whether the schema was still loading, so that these are only the diagnostics that need none.
    /// `schema` has another version once the load ended, also if it failed.
    #[serde(skip)]
    pub early: bool,
    /// How much of its time the pull waited for the schema. It says nothing about how long the
    /// diagnostics of the text take.
    #[serde(skip)]
    pub waited: std::time::Duration,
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
            schema: None,
            early: false,
            waited: std::time::Duration::ZERO,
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
    /// Why the databases that rejected the login did, and how to try again: one message for each,
    /// to show to the user. `errors` has them too.
    #[serde(default)]
    pub rejected_logins: Vec<String>,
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
