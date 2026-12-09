//! The lint and typecheck analysis of a document.

use std::{borrow::Cow, path::Path, sync::Arc, time::Duration};

use pgls_analyse::{AnalysisFilter, RuleCategories, RuleCategoriesBuilder, RuleFilter};
use pgls_analyser::{
    Analyser, AnalyserConfig, AnalyserParams, AnalysisResult, Direction, FileKind,
    LinterDiagnostic, LinterOptions, STOP_CHECK_INTERVAL,
};
use pgls_configuration::RuleSelector;
use pgls_fs::PgLSPath;
use pgls_migrations::Role;
use pgls_query_ext::diagnostics::SyntaxDiagnostic;
use pgls_suppressions::Suppressions;
use pgls_text_size::{TextRange, TextSize};

use super::{
    WorkspaceServer,
    analyser::AnalyserVisitorBuilder,
    document::{Document, StatementWalkInput},
};
use crate::{
    configuration::to_analyser_rules,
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
    /// Whether it had the catalog of the database, for the rules that need one.
    with_catalog: bool,
}

impl DocumentAnalysis {
    /// The diagnostics of the lint and typecheck rules, suppressed ones included.
    pub(crate) fn lint_diagnostics(&self) -> &[LinterDiagnostic] {
        &self.result.diagnostics
    }

    /// Whether a diagnostic of the database checks of `doc` is reported. A plpgsql_check finding
    /// that has the category of the lint rule that ports its check, see
    /// `pgls_plpgsql_check::PlPgSqlCheckIssue::rule`, is that rule's check: it is dropped where the
    /// settings or the request explicitly turn the rule off, see [`Self::turns_off`], and where
    /// the rule reported a finding in the same function at one of its sites, see
    /// [`pgls_plpgsql_check::RuleSites`], which is the same finding. A rule that is only off by
    /// default, like the advice rules that aren't recommended, doesn't silence plpgsql_check: its
    /// finding stays, with the rule's category, as where the rule is silent on a case it doesn't
    /// model. It is filtered here and not when the checks run, since their results are reused
    /// while the rule configuration changes.
    ///
    /// Cost: for a finding with a rule's category, a scan of its function's text, a walk over
    /// its statements, and a scan of the lint findings.
    #[cfg(feature = "db")]
    pub(crate) fn reports_database_diagnostic(
        &self,
        doc: &Document,
        diagnostic: &impl pgls_diagnostics::Diagnostic,
    ) -> bool {
        let Some(category) = diagnostic
            .category()
            .filter(|category| category.name().starts_with("lint/"))
        else {
            return true;
        };
        if self.turns_off(category) {
            return false;
        }
        let Some(span) = diagnostic.location().span else {
            return true;
        };
        let Some((range, body, function)) = doc.plpgsql_body_at(span.start()) else {
            return true;
        };
        let Some(span) = span.checked_sub(range.start()) else {
            return true;
        };
        let sites =
            pgls_plpgsql_check::RuleSites::of(span, &body, function.as_deref(), range.len());
        !self.result.diagnostics.iter().any(|finding| {
            use pgls_diagnostics::Diagnostic;
            finding.category() == Some(category)
                && finding
                    .location()
                    .span
                    .filter(|finding| range.contains_range(*finding))
                    .and_then(|finding| finding.checked_sub(range.start()))
                    .is_some_and(|finding| sites.contains(finding))
        })
    }

    /// Whether the settings or the request explicitly turn off the lint rule whose diagnostics
    /// have `category`, like `lint/noUnreachableCode`: its level or its group's is `off`, or
    /// `skip` names it, see [`Self::disabled_rules`]. Not a rule that is only off by default.
    #[cfg(feature = "db")]
    fn turns_off(&self, category: &pgls_diagnostics::Category) -> bool {
        let Some(name) = category.name().strip_prefix("lint/") else {
            return false;
        };
        let Some(group) = pgls_analyser::METADATA.group_of(name) else {
            return false;
        };
        let rule = pgls_analyse::RuleKey::new(group, name);
        self.disabled_rules.iter().any(|filter| *filter == rule)
    }

    /// What the analyser learned about the statement at `range`, if it analysed it.
    #[cfg(feature = "db")]
    pub(crate) fn statement(&self, range: TextRange) -> Option<&pgls_analyser::StatementAnalysis> {
        self.result.statement(range)
    }

    /// Whether it had the catalog of the database.
    pub(crate) fn with_catalog(&self) -> bool {
        self.with_catalog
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
    /// content, the settings, or the database snapshot change.
    pub(super) fn analyse_document(
        &self,
        project_key: ProjectKey,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        request: &AnalysisRequest,
    ) -> Option<Arc<DocumentAnalysis>> {
        let snapshot = self.database_snapshot(settings, request.now);
        let is_default = request.categories == RuleCategories::all()
            && request.only.is_empty()
            && request.skip.is_empty();
        if !is_default {
            return self
                .analyse(settings, path, doc, snapshot, request)
                .map(Arc::new);
        }
        let key = self.cache_key(project_key, doc, snapshot.as_ref());
        doc.cache().analysis(&key, doc.generation(), || {
            self.analyse(settings, path, doc, snapshot, request)
        })
    }

    fn analyse(
        &self,
        settings: &PathSettings<'_>,
        path: &PgLSPath,
        doc: &Document,
        snapshot: Option<Arc<pgls_catalog::Snapshot>>,
        request: &AnalysisRequest,
    ) -> Option<DocumentAnalysis> {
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
        let with_catalog = snapshot.is_some();
        let typecheck = settings.typecheck.enabled && with_catalog;
        let search_path = match snapshot.as_deref() {
            Some(snapshot) => snapshot.expand_search_path(&settings.typecheck.search_path),
            None => settings.typecheck.search_path.clone(),
        };
        let catalog_base = snapshot
            .as_ref()
            .map(|snapshot| self.catalog_base(snapshot));

        let (enabled_rules, disabled_rules) = AnalyserVisitorBuilder::new(settings)
            .with_linter_rules(settings.path(), only, skip)
            .finish();

        let options = LinterOptions {
            rules: to_analyser_rules(settings),
        };

        let filter = AnalysisFilter {
            categories,
            enabled_rules: Some(enabled_rules.as_slice()),
            disabled_rules: &disabled_rules,
        };

        let analyser = Analyser::new(AnalyserConfig {
            options: &options,
            filter,
        });
        // Which rules a lint run spends its time in, with `--log-level=debug`. The clock isn't
        // available in the browser.
        let time_rules = !cfg!(target_family = "wasm") && tracing::enabled!(tracing::Level::DEBUG);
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

        let mut analysable_stmts = vec![];
        let mut syntax_diagnostics = vec![];
        let mut unparsable = vec![];
        for (i, stmt) in doc.statements().enumerate() {
            if (i + 1).is_multiple_of(STOP_CHECK_INTERVAL) && should_stop() {
                return None;
            }
            let StatementWalkInput {
                analysable,
                syntax_error,
                unparsable: unparsable_stmt,
            } = doc.walk_input(stmt);
            analysable_stmts.extend(analysable.filter(|stmt| !is_skipped(stmt.range)));
            syntax_diagnostics.extend(syntax_error);
            unparsable.extend(unparsable_stmt.filter(|stmt| !is_skipped(stmt.range)));
        }

        let result = analyser.analyse_until(
            AnalyserParams {
                stmts: analysable_stmts,
                unparsable,
                catalog_base,
                search_path,
                file_kind: self.file_kind(settings, path.as_path()),
                sections: sections.to_vec(),
                typecheck,
            },
            should_stop,
        );
        if result.stopped {
            return None;
        }
        #[cfg(feature = "db")]
        debug_assert!(
            result
                .statements
                .is_sorted_by(|a, b| a.range.start() < b.range.start()),
            "the analysed statements are in the order of the document"
        );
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
            tracing::debug!(path = %path.as_path().display(), "Rule timings:\n{timings}");
        }

        Some(DocumentAnalysis {
            result,
            syntax_diagnostics,
            disabled_rules,
            skipped_sections,
            with_catalog,
        })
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
            .lint_diagnostics()
            .iter()
            .filter(|diagnostic| !suppressions.is_suppressed(*diagnostic))
            .cloned()
            .collect()
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use pgls_analyse::RuleFilter;
    use pgls_analyser::{AnalysisResult, LinterDiagnostic};
    use pgls_diagnostics::{category, serde::Diagnostic as SDiagnostic};
    use pgls_text_size::{TextRange, TextSize};

    use super::DocumentAnalysis;
    use crate::workspace::server::document::{Document, Generations};

    /// Functions with a parameter that a rule can report in the header, a default in a `DECLARE`
    /// section, which plpgsql_check reports on the line of its `BEGIN`, and a label on its own
    /// line, which plpgsql_check reports on the line of its statement, and a statement over
    /// several lines, which plpgsql_check reports on its first line.
    const SQL: &str = "create function f(unused int) returns int language plpgsql as $$
begin
  return 1;
  return 2;
end $$;
create function g() returns int language plpgsql as $$
declare
  v int := 10 x;
begin
  return v;
end $$;
create function h() returns int language plpgsql as $$
begin
  <<outer>>
  loop
    exit outer;
  end loop;
  return 1;
end $$;
create function k(a text) returns text language plpgsql as $$
begin
  a := format('%s',
    a,
    'unused');
  return a;
end $$;";

    /// The range of the first `text` in [`SQL`] from `after` on.
    #[expect(clippy::unwrap_used, reason = "a test fails on text that isn't in SQL")]
    fn at(text: &str, after: &str) -> TextRange {
        let after = SQL.find(after).unwrap();
        let start = after + SQL[after..].find(text).unwrap();
        TextRange::at(TextSize::try_from(start).unwrap(), TextSize::of(text))
    }

    /// Whether a plpgsql_check finding at `span`, relabelled to `noUnreachableCode`, is reported
    /// next to the rule findings at `findings`, where `disabled` turns rules off explicitly.
    fn reported_with(
        span: TextRange,
        findings: &[TextRange],
        disabled: &[RuleFilter<'static>],
    ) -> bool {
        let doc = Document::new(SQL.to_string(), 1, &mut Generations::default());
        let category = category!("lint/noUnreachableCode");
        let analysis = DocumentAnalysis {
            result: AnalysisResult {
                diagnostics: findings
                    .iter()
                    .map(|span| LinterDiagnostic::new(category, Some(*span), "static"))
                    .collect(),
                ..AnalysisResult::default()
            },
            syntax_diagnostics: Vec::new(),
            disabled_rules: disabled.to_vec(),
            skipped_sections: Vec::new(),
            with_catalog: true,
        };
        let database = SDiagnostic::new(LinterDiagnostic::new(category, Some(span), "database"));
        analysis.reports_database_diagnostic(&doc, &database)
    }

    /// [`reported_with`], with the rule explicitly turned off in the configuration or not.
    fn reported(span: TextRange, findings: &[TextRange], enabled: bool) -> bool {
        let disabled = [RuleFilter::Rule("correctness", "noUnreachableCode")];
        reported_with(span, findings, if enabled { &[] } else { &disabled })
    }

    #[test]
    fn findings_of_the_rule_on_the_same_line_are_dropped() {
        let database = at("return 2;", "");
        assert!(!reported(database, &[database], true));
        // The rule is silent on that line, like on a case it doesn't model, or off by default
        // and so not run.
        assert!(reported(database, &[at("return 1;", "")], true));
        assert!(reported(database, &[], true));
    }

    /// The check is off only where the settings or the request turn the rule off explicitly:
    /// the rule's level, its group's, or `skip`, which name it by rule or by group.
    #[test]
    fn findings_of_explicitly_disabled_rules_are_dropped() {
        let database = at("return 2;", "");
        assert!(!reported(database, &[], false));
        assert!(!reported_with(
            database,
            &[],
            &[RuleFilter::Group("correctness")]
        ));
        // Another rule or group turned off.
        assert!(reported_with(
            database,
            &[],
            &[RuleFilter::Rule("correctness", "banDropColumn")]
        ));
        assert!(reported_with(database, &[], &[RuleFilter::Group("style")]));
    }

    /// plpgsql_check reports issues without a line, like an unused parameter, over the body; the
    /// rule reports them at the parameter in the header.
    #[test]
    fn findings_without_a_line_match_anywhere_in_the_function() {
        let body = at("begin\n  return 1;\n  return 2;\nend", "");
        let parameter = at("unused", "");
        assert!(!reported(body, &[parameter], true));
        assert!(reported(body, &[], true));
        // Not a finding of another function.
        assert!(reported(body, &[at("v int", "function g")], true));
        assert!(!reported(body, &[], false));
    }

    /// plpgsql_check reports a problem of a default on the line of its block's `BEGIN`; the rule
    /// reports it at the default.
    #[test]
    fn findings_on_a_begin_line_match_its_declare_section() {
        let begin = at("begin", "function g");
        assert!(!reported(begin, &[at("10 x", "")], true));
        assert!(reported(begin, &[], true));
        // A finding in the body after `BEGIN` is on another line.
        assert!(reported(begin, &[at("return v;", "")], true));
    }

    /// plpgsql_check reports a problem of a label on the line of its statement; the rule
    /// reports it at the label, here on the line before.
    #[test]
    fn findings_on_a_statement_line_match_its_label() {
        let statement = at("loop", "<<outer>>");
        assert!(!reported(statement, &[at("<<outer>>", "")], true));
        assert!(reported(statement, &[], true));
        assert!(reported(statement, &[at("return 1;", "function h")], true));
    }

    /// plpgsql_check reports a problem of a statement on its first line; the rule may report it
    /// on a later line of the statement.
    #[test]
    fn findings_on_a_statement_line_match_the_whole_statement() {
        let statement = at("a := format", "function k");
        assert!(!reported(statement, &[at("'unused'", "function k")], true));
        assert!(reported(statement, &[], true));
        // The next statement is another one.
        assert!(reported(statement, &[at("return a;", "function k")], true));
    }
}
