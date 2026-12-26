//! The lint and typecheck analysis of a document.

use std::{borrow::Cow, cell::Cell, ops::Deref, path::Path, sync::Arc, time::Duration};

use pgls_analyse::{AnalysisFilter, RuleCategories, RuleCategoriesBuilder, RuleFilter};
use pgls_analyser::{
    AnalysableStatement, Analyser, AnalyserConfig, AnalyserParams, AnalysisCheckpoint,
    AnalysisResult, Direction, FileKind, LinterDiagnostic, Lookahead,
};
use pgls_configuration::RuleSelector;
use pgls_fs::PgLSPath;
use pgls_migrations::Role;
use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_suppressions::Suppressions;
use pgls_text_size::{TextRange, TextSize};

use super::{
    WorkspaceServer,
    document::Document,
    document_cache::{LintContext, LintResumption, MigrationContext},
};
use crate::{
    settings::{PathSettings, Settings},
    workspace::ProjectKey,
};

/// What the analyser found in a document, with what the diagnostics need to be reported.
pub(crate) struct DocumentAnalysis {
    result: AnalysisResult,
    /// The syntax errors of the statements, including the bodies of SQL functions.
    syntax_diagnostics: Vec<SyntaxDiagnostic>,
    /// The rules that the settings or the request turned off.
    disabled_rules: Vec<RuleFilter<'static>>,
    /// The migration sections that are not linted: the down sections without `lintDown`.
    skipped_sections: Vec<TextRange>,
    /// Whether it had the catalog of the database of its settings, rather than none or the one of
    /// `db.schemaFile`.
    with_database: bool,
    /// The number of top-level statements of the document, and whether it has migration
    /// sections, see [`super::document_cache::LintCache::resumption`].
    statement_count: usize,
    has_sections: bool,
}

/// How often an analysis without the catalog that was loading starts again because the catalog
/// arrived meanwhile. Once is enough unless the catalog is invalidated in the meantime; after that
/// the analysis finishes without it, and the caller asks again.
const CATALOG_ARRIVALS_MAX: usize = 3;

/// The analysis that a request gets.
pub(super) struct RequestedAnalysis {
    analysis: Arc<DocumentAnalysis>,
    /// See [`Self::is_provisional`].
    provisional: bool,
    /// See [`Self::catalog_revision`].
    catalog_revision: Option<u64>,
}

impl Deref for RequestedAnalysis {
    type Target = DocumentAnalysis;

    fn deref(&self) -> &DocumentAnalysis {
        &self.analysis
    }
}

impl RequestedAnalysis {
    /// The [`pgls_catalog::Snapshot::revision`] of the loaded catalog of the database that it had.
    /// `None` without one, or with the one from before a schema change.
    pub(super) fn catalog_revision(&self) -> Option<u64> {
        self.catalog_revision
    }

    /// Whether the catalog of the database was still loading and the request didn't wait for it,
    /// see [`crate::catalog_wait`]. The analysis with the catalog replaces this one soon. It has the
    /// catalog from before a schema change ([`DocumentAnalysis::with_database`]), or none.
    pub(super) fn is_provisional(&self) -> bool {
        self.provisional
    }

    /// The diagnostics of the lint and typecheck rules, suppressed ones included. Of a provisional
    /// analysis, only those that the one with the catalog has too: the others could show an error
    /// that disappears when the catalog arrives.
    pub(super) fn reported(&self) -> impl Iterator<Item = &LinterDiagnostic> {
        self.analysis
            .result
            .diagnostics
            .iter()
            .filter(|diagnostic| !(self.provisional && diagnostic.needs_database()))
    }
}

impl DocumentAnalysis {
    /// Whether it had the catalog of the database of its settings.
    pub(crate) fn with_database(&self) -> bool {
        self.with_database
    }

    /// The suppressions of `doc`, the analysed document, with the scopes where the pragmas and
    /// in-comment options of plpgsql_check turn the rules that port its checks off, see
    /// [`pgls_analyser::PlpgsqlCheckScope`]. A copy only where the file has such scopes.
    pub(crate) fn suppressions<'d>(&self, doc: &'d Document) -> Cow<'d, Suppressions> {
        if self.result.plpgsql_check_scopes.is_empty() {
            return Cow::Borrowed(doc.suppressions());
        }
        Cow::Owned(
            doc.suppressions()
                .clone()
                .with_plpgsql_check_scopes(&self.result.plpgsql_check_scopes),
        )
    }

    pub(crate) fn syntax_diagnostics(&self) -> &[SyntaxDiagnostic] {
        &self.syntax_diagnostics
    }

    pub(crate) fn disabled_rules(&self) -> &[RuleFilter<'static>] {
        &self.disabled_rules
    }

    /// The top-level statements whose rules looked at the statements after them, see
    /// [`AnalysisResult::lookahead`].
    pub(crate) fn lookahead(&self) -> &[(TextSize, Lookahead)] {
        &self.result.lookahead
    }

    pub(crate) fn statement_count(&self) -> usize {
        self.statement_count
    }

    pub(crate) fn has_sections(&self) -> bool {
        self.has_sections
    }

    /// Whether `offset` is in a migration section that isn't linted.
    pub(crate) fn is_skipped(&self, offset: TextSize) -> bool {
        self.skipped_sections
            .iter()
            .any(|section| section.contains(offset))
    }
}

/// Which rules a request runs, when it stops, and when it came in.
pub(super) struct AnalysisRequest<'a> {
    pub(super) categories: RuleCategories,
    pub(super) only: &'a [RuleSelector],
    pub(super) skip: &'a [RuleSelector],
    /// Checked while analysing, see [`Analyser::analyse_until`].
    pub(super) should_stop: &'a dyn Fn() -> bool,
    /// When the request came in, see [`WorkspaceServer::now`]. Its database calls are backed off
    /// and count as uses at this time.
    pub(super) now: Duration,
}

impl<'a> AnalysisRequest<'a> {
    /// Every rule category, with the rules that `only` and `skip` select.
    pub(super) fn all(
        only: &'a [RuleSelector],
        skip: &'a [RuleSelector],
        should_stop: &'a dyn Fn() -> bool,
        now: Duration,
    ) -> Self {
        Self {
            categories: RuleCategoriesBuilder::default().all().build(),
            only,
            skip,
            should_stop,
            now,
        }
    }
}

impl WorkspaceServer {
    /// Whether the file is a migration. Migration-only rules don't run on other files.
    pub(super) fn file_kind(&self, settings: &Settings, path: &Path) -> FileKind {
        let Some((tool, migrations_dir)) = settings
            .migrations
            .as_ref()
            .and_then(|migrations| Some((migrations.tool, migrations.path.as_ref()?)))
        else {
            return FileKind::Unknown;
        };
        match tool.file(path, migrations_dir).role {
            Role::Migration => FileKind::Migration,
            Role::Other => FileKind::Other,
        }
    }

    /// Runs the lint and typecheck rules that `request` asks for on a document. `None` if the
    /// request stopped it.
    ///
    /// The analysis that the editor asks for after every edit and on every code action request,
    /// with every category and no rule selection, is kept in the document's cache until its
    /// content, the settings, or the database snapshot change. After an edit, it resumes at the
    /// statement of the edit and keeps the diagnostics of the statements before it, see
    /// [`super::document_cache::LintCache`].
    ///
    /// Cost: building the input of the walk is O(statements); the walk and the rules are
    /// O(statements from the checkpoint that the analysis resumes from), all of them without
    /// one.
    ///
    /// A request that doesn't wait for the catalog that is loading analyses the document without
    /// it, and starts again once the catalog arrives before the analysis is done.
    pub(super) fn analyse_document(
        &self,
        project_key: ProjectKey,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        request: &AnalysisRequest,
    ) -> Option<RequestedAnalysis> {
        let mut arrivals = 0;
        loop {
            let (snapshot, provisional) = self.database_snapshot(settings, request.now);
            let catalog_revision = snapshot
                .as_ref()
                .map(|snapshot| snapshot.revision)
                .filter(|revision| *revision != 0 && !provisional);
            let arrived = Cell::new(false);
            let should_stop = || {
                if provisional
                    && arrivals < CATALOG_ARRIVALS_MAX
                    && self.is_catalog_loaded(&settings.db)
                {
                    arrived.set(true);
                }
                arrived.get() || (request.should_stop)()
            };
            let request = AnalysisRequest {
                should_stop: &should_stop,
                ..*request
            };
            let analysis = self.analyse_with(project_key, settings, path, doc, snapshot, &request);
            if analysis.is_none() && arrived.get() {
                arrivals += 1;
                continue;
            }
            return analysis.map(|analysis| RequestedAnalysis {
                analysis,
                provisional,
                catalog_revision,
            });
        }
    }

    /// Like [`Self::analyse_document`], with `snapshot` as the database snapshot.
    fn analyse_with(
        &self,
        project_key: ProjectKey,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        snapshot: Option<Arc<pgls_catalog::Snapshot>>,
        request: &AnalysisRequest,
    ) -> Option<Arc<DocumentAnalysis>> {
        let is_default = request.categories == RuleCategories::all()
            && request.only.is_empty()
            && request.skip.is_empty();
        if !is_default {
            return self
                .analyse(settings, path, doc, snapshot, request, None, Vec::new())
                .map(|(analysis, _)| Arc::new(analysis));
        }
        let key = self.cache_key(project_key, doc, snapshot.as_ref());
        let sections = doc.migration_sections();
        let ranges = doc.statement_ranges();
        let lint = LintContext {
            sections,
            statement_count: ranges.len(),
        };
        // The top-level statement where the last edit starts.
        let edited = doc.edited_at().and_then(|edited_at| {
            let after = ranges.partition_point(|range| range.start() <= edited_at);
            Some(ranges.get(after.checked_sub(1)?)?.start())
        });
        doc.cache().analysis(
            &key,
            doc.generation(),
            &lint,
            &MigrationContext::new(sections, ranges),
            edited,
            |resumption, checkpoints| {
                self.analyse(
                    settings,
                    path,
                    doc,
                    snapshot,
                    request,
                    resumption,
                    checkpoints,
                )
            },
        )
    }

    /// Analyses `doc`, from `resumption` on if it is set, and records checkpoints at the starts
    /// `checkpoints`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the settings, the document and how to analyse it"
    )]
    fn analyse(
        &self,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        snapshot: Option<Arc<pgls_catalog::Snapshot>>,
        request: &AnalysisRequest,
        resumption: Option<LintResumption>,
        checkpoints: Vec<TextSize>,
    ) -> Option<(DocumentAnalysis, Vec<AnalysisCheckpoint>)> {
        let AnalysisRequest {
            categories,
            only,
            skip,
            should_stop,
            now: _,
        } = *request;
        /*
         * Static analysis: the lint rules, and the typecheck rules when a database schema is
         * available. The catalog starts from the database schema and follows the DDL of the
         * file.
         */
        let with_database = snapshot.as_ref().is_some_and(|snapshot| {
            settings
                .db
                .schema_file
                .as_ref()
                .is_none_or(|schema_file| !Arc::ptr_eq(&schema_file.catalog, snapshot))
        });
        let typecheck = settings.typecheck.enabled && snapshot.is_some();
        let search_path = match snapshot.as_deref() {
            Some(snapshot) => snapshot.expand_search_path(&settings.db.search_path),
            None => settings.db.search_path.clone(),
        };
        let catalog_base = snapshot
            .as_ref()
            .map(|snapshot| self.catalog_base(snapshot));

        let rule_set = settings.linter_rule_set(only, skip);
        let enabled_rules = rule_set.enabled_rules(settings, settings.path());
        let disabled_rules = rule_set.disabled_rules.clone();

        let filter = AnalysisFilter {
            categories,
            enabled_rules: Some(enabled_rules.as_slice()),
            disabled_rules: &disabled_rules,
        };

        let analyser = Analyser::new(AnalyserConfig {
            options: &rule_set.options,
            filter,
        });
        // Which rules a lint run spends its time in, with `--log-level=trace`. Reading the clock
        // for each rule and statement is too slow for `debug`, the default of the language server,
        // and the clock isn't available in the browser.
        let time_rules = !cfg!(target_family = "wasm") && tracing::enabled!(tracing::Level::TRACE);
        let analyser = if time_rules {
            analyser.with_rule_timings()
        } else {
            analyser
        };

        /*
         * Migration tools like dbmate and goose put the up and the down migration in one file.
         * Each section is analysed as a migration of its own, and the down sections are only
         * checked with `lintDown`. Syntax errors are reported everywhere.
         */
        let sections = doc.migration_sections();
        let skipped_sections: Vec<TextRange> = sections
            .iter()
            .filter(|section| {
                section.direction == Direction::Down
                    && settings
                        .migrations
                        .as_ref()
                        .is_some_and(|migrations| !migrations.lint_down)
            })
            .map(|section| section.range)
            .collect();
        let is_skipped = |range: TextRange| {
            skipped_sections
                .iter()
                .any(|section| section.contains(range.start()))
        };

        let input = doc.document_walk_input(should_stop)?;
        // The walk only visits the statements from where it resumes, but those before it are
        // still looked at, see `WalkParams::from`.
        #[cfg(test)]
        {
            let resumes_at = resumption
                .as_ref()
                .map_or(TextSize::from(0), |resumption| resumption.from.at());
            self.analysed_statements.fetch_add(
                doc.statements()
                    .filter(|stmt| stmt.range().start() >= resumes_at)
                    .count(),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        let analysable_stmts: Arc<[AnalysableStatement]> = if skipped_sections.is_empty() {
            Arc::clone(&input.stmts)
        } else {
            // The statements of a function body, which follow the statement that creates the
            // function, are skipped with it. A marker line in the body starts a section, since
            // migration tools don't look at quotes, but it doesn't take them out of their
            // function: the analysis would see them without it.
            let mut top_level_skipped = false;
            input
                .stmts
                .iter()
                .filter(|stmt| {
                    if stmt.function.is_none() {
                        top_level_skipped = is_skipped(stmt.range);
                    }
                    !top_level_skipped
                })
                .cloned()
                .collect()
        };
        let syntax_diagnostics = input.syntax_errors.clone();
        let unparsable = input
            .unparsable
            .iter()
            .filter(|stmt| !is_skipped(stmt.range))
            .cloned()
            .collect();

        let (from, previous) = match resumption {
            Some(LintResumption { previous, from }) => (Some(from), Some(previous)),
            None => (None, None),
        };
        let resumed_at = from.as_ref().map(AnalysisCheckpoint::at);
        let mut result = analyser.analyse_until(
            AnalyserParams {
                stmts: analysable_stmts,
                unparsable,
                catalog_base,
                search_path,
                file_kind: self.file_kind(settings, path.as_path()),
                sections: sections.to_vec(),
                typecheck,
                from,
                checkpoints,
            },
            should_stop,
        );
        if result.stopped {
            return None;
        }
        let checkpoints = std::mem::take(&mut result.checkpoints);
        if let Some((previous, at)) = previous.zip(resumed_at) {
            result = result.resumed(&previous.result, at);
        }
        if !result.rule_timings.is_empty() {
            let mut timings: Vec<_> = result.rule_timings.iter().collect();
            timings.sort_unstable_by_key(|timing| std::cmp::Reverse(timing.duration));
            let timings = timings
                .iter()
                .map(|timing| {
                    format!(
                        "{}/{}: {} calls, {:?}",
                        timing.group, timing.rule, timing.calls, timing.duration
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            tracing::trace!(path = %path.as_path().display(), "Rule timings:\n{timings}");
        }

        Some((
            DocumentAnalysis {
                result,
                syntax_diagnostics,
                disabled_rules,
                skipped_sections,
                with_database,
                statement_count: doc.statement_ranges().len(),
                has_sections: !sections.is_empty(),
            },
            checkpoints,
        ))
    }

    /// The lint diagnostics of a document that are not suppressed.
    pub(super) fn lint_diagnostics(
        &self,
        project_key: ProjectKey,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        request: &AnalysisRequest,
    ) -> Vec<LinterDiagnostic> {
        let Some(analysis) = self.analyse_document(project_key, settings, path, doc, request)
        else {
            return Vec::new();
        };
        let suppressions = analysis.suppressions(doc);
        analysis
            .reported()
            .filter(|diagnostic| !suppressions.is_suppressed(*diagnostic))
            .cloned()
            .collect()
    }
}
