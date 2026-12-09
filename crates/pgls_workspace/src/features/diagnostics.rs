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
    /// Whether to check the statements against the database. Defaults to
    /// [`DatabaseChecks::Run`].
    #[serde(default)]
    pub database_checks: DatabaseChecks,
}

/// Whether a diagnostics pull checks the statements against the database: EXPLAIN for the
/// statements whose references all come unchanged from the database, and plpgsql_check for
/// PL/pgSQL functions. The checks take a round trip per statement, seconds on long files, so the
/// language server runs them when a file is opened or saved, and reuses their results while the
/// user types.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum DatabaseChecks {
    /// Check against the database, and keep the results of each statement for
    /// [`DatabaseChecks::Reuse`].
    #[default]
    Run,
    /// Don't query the database: report what the last [`DatabaseChecks::Run`] found for the
    /// statements whose text is unchanged since. An edited statement has no results until the
    /// next run.
    Reuse,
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
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckDatabaseConnectionParams {
    /// The project whose databases are checked: the one of its root settings and of every
    /// nested configuration file.
    pub project_key: crate::workspace::ProjectKey,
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
