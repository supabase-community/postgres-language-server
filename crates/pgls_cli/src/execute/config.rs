use crate::commands::Targets;
use crate::reporter::ReportConfig;
use pgls_configuration::RuleSelector;
use pgls_diagnostics::{Diagnostic, category};
use pgls_workspace::features::code_actions::FixFileMode;
#[derive(Debug, Clone)]
pub(crate) struct ExecutionConfig {
    pub(crate) mode: ExecutionMode,
    max_diagnostics: u32,
    /// Whether the files to process come from git, with `--staged` or `--changed`.
    vcs_targeted: bool,
    /// Skip files with syntax errors instead of reporting them (`--skip-errors`).
    pub(crate) skip_errors: bool,
    /// How the diagnostics are reported, if the traversal may render them for the terminal
    /// reporter as it goes.
    report: Option<ReportConfig>,
    connection_check: ConnectionCheck,
}

impl ExecutionConfig {
    pub(crate) fn new(mode: ExecutionMode, max_diagnostics: u32, targets: &Targets) -> Self {
        Self {
            mode,
            max_diagnostics,
            vcs_targeted: targets.is_vcs(),
            skip_errors: false,
            report: None,
            connection_check: ConnectionCheck::Never,
        }
    }

    pub(crate) fn with_skip_errors(mut self, skip_errors: bool) -> Self {
        self.skip_errors = skip_errors;
        self
    }

    /// Lets the traversal render the diagnostics as it goes if `report` prints them to the
    /// terminal.
    pub(crate) fn with_report_config(mut self, report: ReportConfig) -> Self {
        self.report = Some(report);
        self
    }

    pub(crate) fn with_connection_check(mut self, connection_check: ConnectionCheck) -> Self {
        self.connection_check = connection_check;
        self
    }

    /// Whether to check the database connection before handling the files, of which there are
    /// some with `has_files`.
    pub(crate) fn checks_connection(&self, has_files: bool) -> bool {
        match self.connection_check {
            ConnectionCheck::Never => false,
            ConnectionCheck::WithFiles => has_files,
            ConnectionCheck::Always => true,
        }
    }

    pub(crate) fn report_config(&self) -> Option<&ReportConfig> {
        self.report.as_ref()
    }

    /// Whether `--skip-errors` skips a file with `diagnostics`: they contain a syntax error.
    pub(crate) fn skips<'a, D: Diagnostic + 'a>(
        &self,
        diagnostics: impl IntoIterator<Item = &'a D>,
    ) -> bool {
        self.skip_errors
            && diagnostics
                .into_iter()
                .any(|diagnostic| diagnostic.category() == Some(category!("syntax")))
    }

    pub(crate) fn max_diagnostics(&self) -> u32 {
        self.max_diagnostics
    }

    pub(crate) fn allows_writes(&self) -> bool {
        match &self.mode {
            ExecutionMode::Check { fix, .. } => fix.is_some(),
            ExecutionMode::Format { write } | ExecutionMode::Migrate { write } => *write,
        }
    }

    /// Whether the files to process come from git, with `--staged` or `--changed`.
    pub(crate) fn is_vcs_targeted(&self) -> bool {
        self.vcs_targeted
    }
}

/// When a run checks the database connection, which loads the schema of the whole database.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ConnectionCheck {
    Never,
    /// Only if there is a file to process.
    WithFiles,
    Always,
}

#[derive(Debug, Clone)]
pub(crate) enum ExecutionMode {
    Check {
        /// Which fixes to apply and write, if any.
        fix: Option<FixFileMode>,
        /// The rules to run, if not those of the configuration.
        only: Vec<RuleSelector>,
        /// The rules to skip.
        skip: Vec<RuleSelector>,
    },
    Format {
        write: bool,
    },
    /// Rewrites the suppression comments in the forms that 1.0 removed.
    Migrate {
        write: bool,
    },
}
