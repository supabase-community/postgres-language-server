use std::{
    ops::Range,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use pgls_analyse::{AnalysisFilter, AppliesTo, MetadataRegistry};
use pgls_catalog::{CatalogBase, prevents_transaction_block};
use pgls_diagnostics::DiagnosticTags;
use pgls_query_ext::function_body::EmbeddedKind;
use pgls_text_size::{TextRange, TextSize};
pub use registry::visit_registry;

mod fix;
mod lint;
mod linter_context;
mod linter_options;
mod linter_registry;
mod linter_rule;
pub mod options;
mod plpgsql_check_scope;
mod registry;
mod transaction_block;

// Re-export linter-specific types
pub use linter_context::{
    FileKind, LinterRuleContext, PlpgsqlAssignment, PlpgsqlDynamicQuery, PlpgsqlFunctionContext,
    PlpgsqlReturn, PlpgsqlReturnValue, PlpgsqlRowTarget, PlpgsqlTarget, ResolvedExpression,
    StatementContext,
};
pub use linter_options::{LinterOptions, LinterRules, RuleOptions};
pub use linter_registry::{
    LinterRegistryRuleParams, LinterRuleRegistry, LinterRuleRegistryBuilder,
};
pub use linter_rule::{LinterDiagnostic, LinterRule, RuleFix, RuleScope};
pub use pgls_walk::{
    AnalysableStatement, AnalysedFileContext, CollectReferences, Direction, Lookahead,
    ResolveOptions, STOP_CHECK_INTERVAL, Unit, UnparsableStatement, Walk, WalkParams, WalkState,
    is_plain_query, walk_statements,
};
pub use plpgsql_check_scope::PlpgsqlCheckScope;

pub static METADATA: LazyLock<MetadataRegistry> = LazyLock::new(|| {
    let mut metadata = MetadataRegistry::default();
    // Use a separate visitor for metadata that implements pgls_analyse::RegistryVisitor
    visit_metadata_registry(&mut metadata);
    metadata
});

// Separate function for visiting metadata registry (uses pgls_analyse::RegistryVisitor)
fn visit_metadata_registry<V: pgls_analyse::RegistryVisitor>(registry: &mut V) {
    registry.record_category::<crate::lint::Lint>();
}

/// Main entry point to the analyser.
pub struct Analyser<'a> {
    /// Holds all rule options
    options: &'a LinterOptions,

    /// Holds all rules
    registry: LinterRuleRegistry,

    /// Whether to time the rules, see [`Analyser::with_rule_timings`].
    rule_timings: bool,
}

/// The group of the typecheck rules. They only run when typechecking is enabled and a database
/// snapshot is available.
pub const TYPECHECK_GROUP: &str = "typecheck";

/// Released rules that were merged into another rule, with the rule that replaces them. 1.0
/// removed their names, see [`replacement_of_removed_id`].
pub const REMOVED_RULES: &[(&str, &str)] = &[
    ("preferBigintOverInt", "preferBigInt"),
    ("preferBigintOverSmallint", "preferBigInt"),
    (
        "concurrentRefreshMatviewLock",
        "requireConcurrentRefreshMatview",
    ),
];

/// The ID to write instead of `id`, if `id` names linter rules in a form that 1.0 removed:
/// - `lint/<group>/<rule>` and `<group>/<rule>`, from before rule IDs were flat: `<rule>`;
/// - `lint/<group>`: `<group>`;
/// - `lint/safety`, which stood for every rule since all rules used to be in `safety`: `lint`;
/// - the name of a rule of [`REMOVED_RULES`], with or without `lint/`: the rule that replaces it.
///
/// Suppression comments and rule selectors that use one are errors that name the replacement,
/// so that they don't silently select other rules than they used to.
pub fn replacement_of_removed_id(id: &str) -> Option<String> {
    let merged = |name: &str| {
        REMOVED_RULES
            .iter()
            .find(|(removed, _)| *removed == name)
            .map(|(_, replacement)| *replacement)
    };
    let is_group = |name: &str| name == "nursery" || METADATA.groups().contains(&name);
    match id.split('/').collect::<Vec<_>>().as_slice() {
        ["lint", "safety"] => Some("lint".into()),
        ["lint", name] if is_group(name) => Some((*name).into()),
        ["lint", name] | [name] => merged(name).map(Into::into),
        ["lint", _group, name] | [_group, name] => merged(name)
            .or_else(|| METADATA.group_of(name).map(|_| *name))
            .map(Into::into),
        _ => None,
    }
}

#[derive(Default)]
pub struct AnalyserParams {
    /// The statements of the file, shared with the caller, like the workspace's cache of what the
    /// walks over a document take of it.
    pub stmts: Arc<[AnalysableStatement]>,
    /// The top-level statements that don't parse, in file order. Once one of them may have
    /// changed the catalog, nothing is known to be missing.
    pub unparsable: Vec<UnparsableStatement>,
    /// The database snapshot the catalog starts from. Without it, typecheck rules are silent.
    pub catalog_base: Option<Arc<CatalogBase>>,
    /// Explicit search path at the start of the file.
    pub search_path: Vec<String>,
    pub file_kind: FileKind,
    /// The sections of a migration file, like dbmate's up and down migrations. Each section is
    /// analysed as a migration of its own. Without sections, the whole file is one migration.
    pub sections: Vec<Unit>,
    /// Whether the rules of the typecheck group run.
    pub typecheck: bool,
    /// Resumes an analysis at a checkpoint that an analysis of the same text before it recorded,
    /// with the same parameters other than the statements. The statements are still all of
    /// them, but only those from [`AnalysisCheckpoint::at`] on are analysed, see
    /// [`AnalysisResult::resumed`].
    pub from: Option<AnalysisCheckpoint>,
    /// The starts of top-level statements where to record a checkpoint, in file order, see
    /// [`AnalysisResult::checkpoints`].
    pub checkpoints: Vec<TextSize>,
}

/// The state of an analysis before a top-level statement, to resume it from, see
/// [`AnalyserParams::from`]. Like a [`WalkState`], it only depends on the text before the
/// statement and the parameters of the analysis other than the statements.
#[derive(Clone)]
pub struct AnalysisCheckpoint {
    walk: WalkState,
    /// Whether the typecheck rules still run, see [`Analyser::analyse_until`].
    typecheck: bool,
}

impl std::fmt::Debug for AnalysisCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalysisCheckpoint")
            .field("at", &self.at())
            .field("typecheck", &self.typecheck)
            .finish_non_exhaustive()
    }
}

impl AnalysisCheckpoint {
    /// The start of the statement before which it was recorded.
    pub fn at(&self) -> TextSize {
        self.walk.at()
    }

    /// See [`WalkState::fits`].
    pub fn fits(&self, sections: &[Unit]) -> bool {
        self.walk.fits(sections)
    }
}

#[derive(Debug, Default)]
pub struct AnalysisResult {
    pub diagnostics: Vec<LinterDiagnostic>,
    /// Set when [`Analyser::analyse_until`] stopped before the end, so the result covers only
    /// the statements before that.
    pub stopped: bool,
    /// How often each rule that ran was called and how long it took, in the order the rules
    /// ran. Empty unless the analyser was built [`Analyser::with_rule_timings`].
    pub rule_timings: Vec<RuleTiming>,
    /// Where the pragmas and in-comment options of plpgsql_check in the PL/pgSQL functions of
    /// the file turn checks off, in the order in which they start, see [`PlpgsqlCheckScope`]. The
    /// suppressions of the file apply them.
    pub plpgsql_check_scopes: Vec<PlpgsqlCheckScope>,
    /// The start of the top-level statement of each diagnostic of [`Self::diagnostics`]: the
    /// statement, or the function whose body it is in. In file order.
    pub diagnostic_statements: Vec<TextSize>,
    /// The top-level statements whose rules looked at the statements after them, in file
    /// order. Their diagnostics may change with an edit after them, see [`Lookahead`].
    pub lookahead: Vec<(TextSize, Lookahead)>,
    /// The states at [`AnalyserParams::checkpoints`] that the analysis got to.
    pub checkpoints: Vec<AnalysisCheckpoint>,
}

impl AnalysisResult {
    /// The result of an analysis resumed at `at` ([`AnalyserParams::from`]), `self`, with what
    /// `previous`, an analysis of the same text before `at`, found before it: the result of an
    /// analysis of the whole file, if no statement before `at` looked at the statements after
    /// it in a way that the text after `at` changes, see [`Self::lookahead`]. The caller checks
    /// that.
    ///
    /// Cost: a copy of the diagnostics of `previous` before `at`.
    pub fn resumed(mut self, previous: &AnalysisResult, at: TextSize) -> AnalysisResult {
        debug_assert!(
            self.diagnostic_statements.iter().all(|start| *start >= at),
            "a resumed analysis has no diagnostics before where it resumed"
        );
        let diagnostics = previous
            .diagnostic_statements
            .partition_point(|start| *start < at);
        self.diagnostics = previous
            .diagnostics
            .get(..diagnostics)
            .unwrap_or_default()
            .iter()
            .cloned()
            .chain(self.diagnostics)
            .collect();
        self.diagnostic_statements = previous
            .diagnostic_statements
            .get(..diagnostics)
            .unwrap_or_default()
            .iter()
            .copied()
            .chain(self.diagnostic_statements)
            .collect();
        // A scope lies inside its statement, and statements don't overlap.
        let scopes = previous
            .plpgsql_check_scopes
            .partition_point(|scope| scope.range.start() < at);
        self.plpgsql_check_scopes = previous
            .plpgsql_check_scopes
            .get(..scopes)
            .unwrap_or_default()
            .iter()
            .cloned()
            .chain(self.plpgsql_check_scopes)
            .collect();
        let lookahead = previous.lookahead.partition_point(|(start, _)| *start < at);
        self.lookahead = previous
            .lookahead
            .get(..lookahead)
            .unwrap_or_default()
            .iter()
            .copied()
            .chain(self.lookahead)
            .collect();
        self
    }
}

/// How often a rule was called in one analysis, and how long the calls took in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleTiming {
    pub group: &'static str,
    pub rule: &'static str,
    pub calls: u32,
    pub duration: Duration,
}

pub struct AnalyserConfig<'a> {
    pub options: &'a LinterOptions,
    pub filter: AnalysisFilter<'a>,
}

impl<'a> Analyser<'a> {
    pub fn new(conf: AnalyserConfig<'a>) -> Self {
        let mut builder = LinterRuleRegistry::builder(&conf.filter);
        visit_registry(&mut builder);
        let registry = builder.build();

        Self {
            registry,
            options: conf.options,
            rule_timings: false,
        }
    }

    /// Times each call of a rule, see [`AnalysisResult::rule_timings`]. It reads the clock twice
    /// per rule and statement, and [`Instant::now`] panics on `wasm32-unknown-unknown`.
    pub fn with_rule_timings(mut self) -> Self {
        self.rule_timings = true;
        self
    }

    /// Runs the rules statement by statement, while the catalog and the session follow the
    /// effects of the statements, see [`walk_statements`].
    pub fn analyse(&self, params: AnalyserParams) -> AnalysisResult {
        self.analyse_until(params, &|| false)
    }

    /// Like [`Analyser::analyse`], but checks `should_stop` every [`STOP_CHECK_INTERVAL`]
    /// statements and stops when it returns `true`, e.g. because the document changed or the
    /// request was cancelled.
    pub fn analyse_until(
        &self,
        params: AnalyserParams,
        should_stop: &dyn Fn() -> bool,
    ) -> AnalysisResult {
        let mut result = AnalysisResult::default();

        let mut typecheck = match &params.from {
            Some(from) => from.typecheck,
            None => params.typecheck && params.catalog_base.is_some(),
        };
        let typecheck_before = typecheck;
        // The start of the statement that turned the typecheck rules off.
        let mut typecheck_off_at: Option<TextSize> = None;
        // The start of the top-level statement of the current statement.
        let mut top_start = TextSize::from(0);
        let from_at = params.from.as_ref().map(AnalysisCheckpoint::at);

        let rules: Vec<_> = self
            .registry
            .rules
            .iter()
            .filter(|rule| {
                let runs_on_file =
                    rule.applies_to != AppliesTo::Migration || params.file_kind != FileKind::Other;
                let runs_typecheck = rule.group != TYPECHECK_GROUP || typecheck;
                runs_on_file && runs_typecheck
            })
            .collect();
        let collect_lookups = rules.iter().any(|rule| rule.reads_lookups);
        let collect_references = rules
            .iter()
            .map(|rule| rule.reads_references)
            .max()
            .unwrap_or_default();
        let function_rules = rules.iter().any(|rule| rule.scope != RuleScope::Statement);
        if self.rule_timings {
            result.rule_timings = rules
                .iter()
                .map(|rule| RuleTiming {
                    group: rule.group,
                    rule: rule.name,
                    calls: 0,
                    duration: Duration::ZERO,
                })
                .collect();
        }

        let mut statement_ranges: Vec<TextRange> = params
            .stmts
            .iter()
            .filter(|stmt| stmt.function.is_none())
            .map(|stmt| stmt.range)
            .chain(params.unparsable.iter().map(|skipped| skipped.range))
            .collect();
        statement_ranges.sort_unstable_by_key(|range| range.start());
        let walk = WalkParams {
            stmts: &params.stmts,
            unparsable: &params.unparsable,
            statement_ranges: &statement_ranges,
            catalog_base: params.catalog_base.clone(),
            search_path: &params.search_path,
            sections: &params.sections,
            end: TextSize::from(u32::MAX),
            best_effort: false,
            from: params.from.map(|from| from.walk),
            checkpoints: &params.checkpoints,
            resolve: ResolveOptions {
                collect_references,
                collect_lookups,
            },
            should_stop,
        };
        let walk = walk_statements(walk, |stmt, file_context| {
            debug_assert!(
                from_at.is_none_or(|at| stmt.range.start() >= at),
                "a resumed walk only visits the statements from where it resumed"
            );
            let root = &*stmt.root;
            if stmt.function.is_none() {
                top_start = stmt.range.start();
            }
            // The catalog can't follow statements on placeholder names, like `drop table :name`,
            // so the rest of the file isn't typechecked.
            if stmt.has_identifier_parameters && !is_plain_query(root) {
                if typecheck {
                    typecheck_off_at = Some(stmt.range.start());
                }
                typecheck = false;
            }
            // Postgres doesn't validate the body of a SQL function created while
            // `check_function_bodies` is off, e.g. one whose statements use a table that an
            // earlier statement of the body creates ([`fmgr_sql_validator`]). PL/pgSQL bodies are
            // typechecked when it is on, too: their statements see the changes of those before
            // them, see [`AnalysedFileContext::apply_body_statement`]. The body of a `DO` block
            // is compiled and run whatever the setting ([`plpgsql_inline_handler`]).
            //
            // [`fmgr_sql_validator`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/pg_proc.c#L890
            // [`plpgsql_inline_handler`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_handler.c#L316
            let validated = stmt.function.is_none()
                || file_context.in_do_block()
                || file_context.session().check_function_bodies();
            let typecheck_statement = typecheck
                && !stmt.has_identifier_parameters
                && !stmt.has_unknown_values
                && validated;

            // The rules over whole PL/pgSQL functions run once per function, on the statement
            // that creates it.
            let plpgsql_body = (function_rules && stmt.function.is_none())
                .then(|| stmt.plpgsql_body())
                .flatten();
            let body = if plpgsql_body.is_some() {
                stmt.body_statements(&params.stmts)
            } else {
                &[]
            };
            let statement = StatementContext::new(stmt, collect_lookups)
                .with_plpgsql(plpgsql_body.as_deref(), body);
            // Code written for plpgsql_check turns its checks off with pragmas and in-comment
            // options, which suppress the rules that port them.
            if let Some(sql) = stmt
                .sql
                .as_deref()
                .filter(|sql| stmt.function.is_none() && PlpgsqlCheckScope::mentioned_in(sql))
            {
                // The body was only read for the rules over whole functions if one is on.
                let unread = match plpgsql_body {
                    Some(_) => None,
                    None => stmt.plpgsql_body(),
                };
                let len = TextSize::of(sql);
                let scopes = match statement.plpgsql() {
                    Some(plpgsql) => Some(PlpgsqlCheckScope::of(plpgsql, len)),
                    None => unread
                        .as_deref()
                        .and_then(|unread| PlpgsqlFunctionContext::new(stmt, unread, body))
                        .map(|plpgsql| PlpgsqlCheckScope::of(&plpgsql, len)),
                };
                if let Some(scopes) = scopes {
                    result
                        .plpgsql_check_scopes
                        .extend(scopes.into_iter().map(|mut scope| {
                            scope.range = stmt.document_range(scope.range);
                            scope
                        }));
                }
            }
            let plpgsql = stmt.is_plpgsql();
            // A `DO` block runs with the migration, so the migration rules see the statements of
            // its body. Not its expressions, and not the statements that Postgres can't run in a
            // function, like `CREATE INDEX CONCURRENTLY` ([`PreventInTransactionBlock`]).
            //
            // [`PreventInTransactionBlock`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/transam/xact.c#L3648
            let runs_with_migration = plpgsql
                && file_context.in_do_block()
                && stmt.kind != Some(EmbeddedKind::PlpgsqlExpression)
                && prevents_transaction_block(
                    root,
                    file_context.catalog(),
                    file_context.session().search_path(),
                )
                .is_none();
            // The pragmas of plpgsql_check in a PL/pgSQL body are calls of its function, like
            // `PERFORM plpgsql_check_pragma('disable:check')`, which no rule reports.
            let is_pragma = plpgsql
                && matches!(root, pgls_query::NodeEnum::SelectStmt(select) if select.is_plpgsql_check_pragma(true));

            let rule_params = LinterRegistryRuleParams {
                root,
                options: self.options,
                analysed_file_context: file_context,
                statement: &statement,
            };
            for (index, rule) in rules.iter().enumerate() {
                if (rule.group == TYPECHECK_GROUP && !typecheck_statement)
                    || (plpgsql
                        && !rule.in_plpgsql_bodies
                        && !(runs_with_migration && rule.applies_to == AppliesTo::Migration))
                    || is_pragma
                    || (rule.scope == RuleScope::PlpgsqlFunction && statement.plpgsql().is_none())
                {
                    continue;
                }
                let started = self.rule_timings.then(Instant::now);
                let mut diagnostics = (rule.run)(&rule_params);
                // Whether the rule sees the statement of a `DO` block took a look at the catalog.
                if runs_with_migration
                    && !rule.in_plpgsql_bodies
                    && !file_context.catalog().has_base()
                {
                    for diagnostic in &mut diagnostics {
                        diagnostic.needs_database = true;
                    }
                }
                if let Some(started) = started
                    && let Some(timing) = result.rule_timings.get_mut(index)
                {
                    timing.calls = timing.calls.saturating_add(1);
                    timing.duration += started.elapsed();
                }

                result
                    .diagnostic_statements
                    .extend(std::iter::repeat_n(top_start, diagnostics.len()));
                result
                    .diagnostics
                    .extend(diagnostics.into_iter().map(|mut diagnostic| {
                        debug_assert_in_statement(&diagnostic, stmt);
                        diagnostic.move_into_file(stmt);
                        // Fixes are computed on the statement text, which only matches the source
                        // if it is the source as written. Whether a fix keeps the SQL valid is
                        // checked where it is used, see `RuleFix::keeps_sql_valid`.
                        let text_is_source = stmt.sql.as_ref().is_some_and(|sql| {
                            stmt.offsets.is_verbatim()
                                && TextSize::of(sql.as_str()) == stmt.range.len()
                        });
                        if !text_is_source {
                            diagnostic.fix = None;
                        }
                        if let Some(fix) = &mut diagnostic.fix {
                            fix.move_into_file(stmt.range);
                            diagnostic.tags |= DiagnosticTags::FIXABLE;
                        }
                        diagnostic
                    }));
            }
            // What the rules and the resolution of the statement looked at.
            let lookahead = file_context.take_lookahead();
            if lookahead.any() {
                match result.lookahead.last_mut() {
                    Some((start, seen)) if *start == top_start => {
                        seen.later_statements |= lookahead.later_statements;
                        seen.statement_count |= lookahead.statement_count;
                    }
                    _ => result.lookahead.push((top_start, lookahead)),
                }
            }
        });
        result.stopped = walk.stopped;
        result.checkpoints = walk
            .checkpoints
            .into_iter()
            .map(|walk| AnalysisCheckpoint {
                typecheck: typecheck_before && typecheck_off_at.is_none_or(|off| off >= walk.at()),
                walk,
            })
            .collect();

        result
    }
}

/// The span, the detail spans and the fix edits of a rule's diagnostic are relative to the
/// statement and must lie on char boundaries of its text. Fix edits may also start at or after
/// its end, e.g. to add a `COMMIT` after it. They are moved into the file next, and checked again
/// where they are used.
fn debug_assert_in_statement(diagnostic: &LinterDiagnostic, stmt: &AnalysableStatement) {
    if !cfg!(debug_assertions) {
        return;
    }
    let in_statement = |range: TextRange| match &stmt.sql {
        Some(sql) => sql.get(Range::<usize>::from(range)).is_some(),
        None => range.end() <= stmt.range.len(),
    };
    let category = diagnostic.category.name();
    let details = diagnostic
        .rule_advice
        .details
        .iter()
        .filter_map(|detail| detail.range);
    for span in diagnostic.span.into_iter().chain(details) {
        debug_assert!(
            in_statement(span),
            "{category}: span {span:?} is not inside the statement at {:?}",
            stmt.range
        );
    }
    let len = stmt.sql.as_deref().map_or(stmt.range.len(), TextSize::of);
    for edit in diagnostic.fix.iter().flat_map(RuleFix::edits) {
        debug_assert!(
            edit.range.start() >= len || in_statement(edit.range),
            "{category}: fix edit {:?} is not on char boundaries of the statement at {:?}",
            edit.range,
            stmt.range
        );
    }
}

#[cfg(test)]
pub(crate) fn spanned_texts(group: &str, rule: &str, sql: &str) -> Vec<String> {
    spanned_texts_of(group, rule, sql, false, None)
}

/// Like [`spanned_texts`], with the statements of function bodies after their function, like the
/// workspace passes them.
#[cfg(test)]
pub(crate) fn spanned_texts_with_bodies(group: &str, rule: &str, sql: &str) -> Vec<String> {
    spanned_texts_of(group, rule, sql, true, None)
}

/// Like [`spanned_texts`], with `catalog` as the database.
#[cfg(test)]
pub(crate) fn spanned_texts_with_catalog(
    group: &str,
    rule: &str,
    sql: &str,
    catalog: Arc<CatalogBase>,
) -> Vec<String> {
    spanned_texts_of(group, rule, sql, false, Some(catalog))
}

#[cfg(test)]
fn spanned_texts_of(
    group: &str,
    rule: &str,
    sql: &str,
    bodies: bool,
    catalog_base: Option<Arc<CatalogBase>>,
) -> Vec<String> {
    let rule_filter = pgls_analyse::RuleFilter::Rule(group, rule);
    let options = LinterOptions::default();
    let analyser = Analyser::new(AnalyserConfig {
        options: &options,
        filter: AnalysisFilter {
            enabled_rules: Some(std::slice::from_ref(&rule_filter)),
            ..Default::default()
        },
    });
    // Each statement, so that later ones see the objects that earlier ones create, followed by
    // the statements of its function body if `bodies`.
    let stmts = pgls_query::parse(sql)
        .unwrap()
        .protobuf
        .stmts
        .into_iter()
        .flat_map(|raw| {
            let start = usize::try_from(raw.stmt_location).unwrap();
            let end = match raw.stmt_len {
                0 => sql.len(),
                len => start + usize::try_from(len).unwrap(),
            };
            let text = sql[start..end].trim_start();
            let start = TextSize::from(u32::try_from(end - text.len()).unwrap());
            let range = TextRange::at(start, TextSize::of(text));
            let root = pgls_query::parse(text).unwrap().into_root().unwrap();
            let body = if bodies {
                AnalysableStatement::function_body(&root, text, range)
            } else {
                Vec::new()
            };
            std::iter::once(AnalysableStatement::new(root, range).with_sql(text)).chain(body)
        })
        .collect();
    analyser
        .analyse(AnalyserParams {
            stmts,
            catalog_base,
            search_path: vec!["public".into()],
            ..Default::default()
        })
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let span = pgls_diagnostics::Diagnostic::location(diagnostic)
                .span
                .unwrap();
            sql[span].to_owned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use core::slice;

    use crate::LinterOptions;
    use pgls_analyse::{AnalysisFilter, RuleFilter};
    use pgls_console::{
        Markup,
        fmt::{Formatter, Termcolor},
        markup,
    };
    use pgls_diagnostics::PrintDiagnostic;
    use pgls_test_utils::scaling::{CpuTime, LinearTime};
    use pgls_text_size::TextRange;
    use termcolor::NoColor;

    use crate::{AnalysableStatement, Analyser, LinterDiagnostic, RuleFix};
    use pgls_diagnostics::category;

    #[test]
    fn fixes_must_keep_the_statement_valid() {
        let sql = "create index users_email_idx on users (email)";
        let at = |offset: u32| pgls_text_size::TextSize::from(offset);
        let statement = TextRange::new(at(0), pgls_text_size::TextSize::of(sql));
        let valid = |mut fix: RuleFix| {
            fix.move_into_file(statement);
            fix.keeps_sql_valid(sql, &[statement])
        };
        assert!(valid(RuleFix::new("").insert(at(12), " concurrently")));
        assert!(!valid(RuleFix::new("").insert(at(12), " concurrently (")));
        // At the end of the statement, the edit is checked with it.
        assert!(valid(
            RuleFix::new("").insert(at(45), " where email is not null")
        ));
        assert!(!valid(RuleFix::new("").insert(at(45), " where")));
        // Past the end of the file, the fix can't be checked.
        assert!(valid(RuleFix::new("").insert(at(47), "\ncommit;")));
    }

    #[test]
    fn fixes_after_the_statement_are_checked_on_the_file() {
        let source = "begin;\ncreate table t (id int);\ncreate table u (id int)";
        let at = |offset: u32| pgls_text_size::TextSize::from(offset);
        let statements = [
            TextRange::new(at(0), at(5)),
            TextRange::new(at(7), at(30)),
            TextRange::new(at(32), at(55)),
        ];
        // A fix of `begin`.
        let valid = |offset: u32, text: &str| {
            let mut fix = RuleFix::new("").insert(at(offset), text);
            fix.move_into_file(statements[0]);
            fix.keeps_sql_valid(source, &statements)
        };
        // After `create table t (id int);`.
        assert!(valid(31, "\ncommit;"));
        assert!(!valid(30, "\ncommit"));
        // After the last statement, which has no semicolon.
        assert!(valid(55, ";\ncommit;"));
        assert!(!valid(55, "\ncommit;"));
        // Inside `create table t`.
        assert!(!valid(14, "\ncommit;"));
        // Text that doesn't parse can't be checked.
        let statements = [TextRange::new(at(0), at(5)), TextRange::new(at(7), at(30))];
        let mut fix = RuleFix::new("").insert(at(30), "\ncommit;");
        fix.move_into_file(statements[0]);
        assert!(fix.keeps_sql_valid("begin;\ncreate tabel t (id int)", &statements));
    }

    #[test]
    fn diagnostics_move_into_the_file() {
        let at = |offset: u32| pgls_text_size::TextSize::from(offset);
        let statement = AnalysableStatement::new(
            pgls_query::parse("select 1").unwrap().into_root().unwrap(),
            TextRange::new(at(10), at(30)),
        );
        let mut diagnostic = LinterDiagnostic::new(
            category!("lint/banDropColumn"),
            Some(TextRange::new(at(2), at(4))),
            "",
        )
        .detail(Some(TextRange::new(at(5), at(7))), "here")
        .detail(None, "no span");
        diagnostic.move_into_file(&statement);
        assert_eq!(diagnostic.span, Some(TextRange::new(at(12), at(14))));
        let details: Vec<_> = diagnostic
            .rule_advice
            .details
            .iter()
            .map(|detail| detail.range)
            .collect();
        assert_eq!(details, [Some(TextRange::new(at(15), at(17))), None]);

        // Without a span, the diagnostic points at the statement.
        let mut diagnostic = LinterDiagnostic::new(category!("lint/banDropColumn"), None, "");
        diagnostic.move_into_file(&statement);
        assert_eq!(diagnostic.span, Some(statement.range));
    }

    /// Placeholders are converted to parameters before the fixed statement is parsed, like
    /// before the statement itself is parsed.
    #[test]
    fn fixes_of_statements_with_placeholders_are_checked_with_parameters() {
        let at = |offset: u32| pgls_text_size::TextSize::from(offset);
        for sql in [
            "create index users_tenant_idx on users (email) where tenant = :tenant",
            "create index users_tenant_idx on users (email) where tenant = :'tenant'",
            "create index users_tenant_idx on users (email) where tenant = $tenant",
            "create index users_tenant_idx on :\"table\" (email)",
        ] {
            let statement = TextRange::new(at(0), pgls_text_size::TextSize::of(sql));
            let valid = |mut fix: RuleFix| {
                fix.move_into_file(statement);
                fix.keeps_sql_valid(sql, &[statement])
            };
            assert!(
                valid(RuleFix::new("").insert(at(12), " concurrently")),
                "{sql}"
            );
            assert!(
                !valid(RuleFix::new("").insert(at(12), " concurrently (")),
                "{sql}"
            );
        }
    }

    /// A fix that edits after its statement is checked on the text of the file, with the
    /// placeholders of all statements in it converted to parameters.
    #[test]
    fn fixes_after_statements_with_placeholders_are_checked_with_parameters() {
        let source = "insert into t values (:'v');\nupdate :\"schema\".t set id = $id;";
        let at = |offset: usize| pgls_text_size::TextSize::from(u32::try_from(offset).unwrap());
        let first = TextRange::new(at(0), at(source.find(';').unwrap()));
        let second = TextRange::new(at(source.find("update").unwrap()), at(source.len() - 1));
        // A fix of the first statement.
        let valid = |offset: usize, text: &str| {
            let mut fix = RuleFix::new("").insert(at(offset), text);
            fix.move_into_file(first);
            fix.keeps_sql_valid(source, &[first, second])
        };
        // After the last statement.
        assert!(valid(source.len(), "\ncommit;"));
        // Before the semicolon of the last statement. Without the placeholders converted, the
        // text wouldn't parse without the fix either, and the fix would be kept.
        assert!(!valid(source.len() - 1, "\ncommit"));
    }

    /// The pragmas of plpgsql_check in a PL/pgSQL body are calls of its function, which no rule
    /// reports, even where the extension isn't installed or the call isn't schema-qualified.
    #[test]
    fn plpgsql_check_pragmas_are_not_reported() {
        let rule_filter = RuleFilter::Rule("style", "requireFunctionSchema");
        let options = LinterOptions::default();
        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter: AnalysisFilter {
                enabled_rules: Some(slice::from_ref(&rule_filter)),
                ..Default::default()
            },
        });
        let create = "create function f() returns void language plpgsql as $$
            begin perform plpgsql_check_pragma('disable:check'); end $$";
        let sql = create;
        let create = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = pgls_query_ext::plpgsql_body::PlpgsqlBody::of(&create, sql).unwrap();
        let (_, scope) = pgls_resolve::FunctionContext::plpgsql(&create, &body, &[])
            .unwrap()
            .remove(0);
        let reported = |function: Option<pgls_resolve::FunctionContext>| {
            // The query that PL/pgSQL makes of the `PERFORM`.
            let sql = "SELECT plpgsql_check_pragma('disable:check')";
            let root = pgls_query::parse(sql).unwrap().into_root().unwrap();
            let range = TextRange::new(0.into(), u32::try_from(sql.len()).unwrap().into());
            let stmt = AnalysableStatement::new(root, range)
                .with_sql(sql)
                .with_function(function);
            analyser
                .analyse(crate::AnalyserParams {
                    stmts: vec![stmt].into(),
                    ..Default::default()
                })
                .diagnostics
                .len()
        };
        assert_eq!(reported(None), 1);
        assert_eq!(reported(Some(scope)), 0);
    }

    #[ignore]
    #[test]
    fn debug_test() {
        fn markup_to_string(markup: Markup) -> String {
            let mut buffer = Vec::new();
            let mut write = Termcolor(NoColor::new(&mut buffer));
            let mut fmt = Formatter::new(&mut write);
            fmt.write_markup(markup).unwrap();

            String::from_utf8(buffer).unwrap()
        }

        const SQL: &str = r#"alter table test drop column id;"#;
        let rule_filter = RuleFilter::Rule("destructive", "banDropColumn");

        let filter = AnalysisFilter {
            enabled_rules: Some(slice::from_ref(&rule_filter)),
            ..Default::default()
        };

        let ast = pgls_query::parse(SQL).expect("failed to parse SQL");
        let range = TextRange::new(0.into(), u32::try_from(SQL.len()).unwrap().into());

        let options = LinterOptions::default();

        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter,
        });

        let results = analyser
            .analyse(crate::AnalyserParams {
                stmts: vec![AnalysableStatement::new(ast.into_root().unwrap(), range)].into(),
                ..Default::default()
            })
            .diagnostics;

        println!("*******************");
        for result in &results {
            let text = markup_to_string(markup! {
                {PrintDiagnostic::simple(result)}
            });
            eprintln!("{text}");
        }
        println!("*******************");

        // assert_eq!(results, vec![]);
    }

    #[test]
    fn analysis_stops_when_asked() {
        const SQL: &str = "alter table test drop column id;";
        let rule_filter = RuleFilter::Rule("destructive", "banDropColumn");
        let filter = AnalysisFilter {
            enabled_rules: Some(slice::from_ref(&rule_filter)),
            ..Default::default()
        };
        let options = LinterOptions::default();
        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter,
        });
        let params = || crate::AnalyserParams {
            stmts: (0..200u32)
                .map(|i| {
                    let start = i * 40;
                    AnalysableStatement::new(
                        pgls_query::parse(SQL).unwrap().into_root().unwrap(),
                        TextRange::at(start.into(), u32::try_from(SQL.len()).unwrap().into()),
                    )
                })
                .collect(),
            ..Default::default()
        };

        let all = analyser.analyse(params());
        assert!(!all.stopped);
        assert_eq!(all.diagnostics.len(), 200);

        // Asked to stop at the second check.
        let checks = std::cell::Cell::new(0);
        let stopped = analyser.analyse_until(params(), &|| {
            checks.set(checks.get() + 1);
            checks.get() == 2
        });
        assert!(stopped.stopped);
        assert_eq!(stopped.diagnostics.len(), 127);
    }

    /// Findings in PL/pgSQL bodies are at their text in the file, also in an expression, which
    /// is analysed as a `SELECT` of its value, and in a body quoted with `'`.
    #[test]
    fn findings_in_plpgsql_bodies_are_at_their_text() {
        let sql = "create function f(n int) returns int language plpgsql as $$
declare
  total int;
begin
  select count(*) into total from pg_class where relpages = missing_a;
  total := total + missing_b;
  if missing_c > 0 then return total; end if;
  return 0;
end $$;
create function g() returns void language plpgsql as 'begin perform ''x'' || missing_d; end';";
        let mut stmts = Vec::new();
        for range in pgls_statement_splitter::split(sql).ranges {
            let text = &sql[range];
            let root = pgls_query::parse(text).unwrap().into_root().unwrap();
            let body = AnalysableStatement::function_body(&root, text, range);
            stmts.push(AnalysableStatement::new(root, range).with_sql(text));
            stmts.extend(body);
        }
        let rule_filter = RuleFilter::Rule("typecheck", "unknownColumn");
        let options = LinterOptions::default();
        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter: AnalysisFilter {
                enabled_rules: Some(slice::from_ref(&rule_filter)),
                ..Default::default()
            },
        });
        let result = analyser.analyse(crate::AnalyserParams {
            stmts: stmts.into(),
            catalog_base: Some(regress_catalog()),
            search_path: vec!["public".into()],
            typecheck: true,
            ..Default::default()
        });
        let texts: Vec<_> = result
            .diagnostics
            .iter()
            .map(|diagnostic| {
                &sql[pgls_diagnostics::Diagnostic::location(diagnostic)
                    .span
                    .unwrap()]
            })
            .collect();
        assert_eq!(texts, ["missing_a", "missing_b", "missing_c", "missing_d"]);
    }

    /// Every rule gets the catalog, and `typecheck` only switches the typecheck rules: here
    /// `avoidAlterEnumAddValue` reads the server version from it either way.
    #[test]
    fn every_rule_gets_the_catalog() {
        let sql = "alter type my_enum add value 'new_value';\nselect * from missing;";
        let rules = [
            RuleFilter::Rule("correctness", "avoidAlterEnumAddValue"),
            RuleFilter::Rule("typecheck", "unknownRelation"),
        ];
        let options = LinterOptions::default();
        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter: AnalysisFilter::from_enabled_rules(&rules),
        });
        let postgres_11 = pgls_catalog::Snapshot {
            version: pgls_catalog::Version {
                version_num: Some(110_000),
                major_version: Some(11),
                ..Default::default()
            },
            ..Default::default()
        };
        let catalog_base = std::sync::Arc::new(pgls_catalog::CatalogBase::new(
            std::sync::Arc::new(postgres_11),
        ));
        let rules_reported = |typecheck: bool| {
            let stmts = pgls_statement_splitter::split(sql)
                .ranges
                .into_iter()
                .map(|range| {
                    let text = &sql[range];
                    let root = pgls_query::parse(text).unwrap().into_root().unwrap();
                    AnalysableStatement::new(root, range).with_sql(text)
                })
                .collect();
            let mut rules: Vec<_> = analyser
                .analyse(crate::AnalyserParams {
                    stmts,
                    catalog_base: Some(catalog_base.clone()),
                    search_path: vec!["public".into()],
                    typecheck,
                    ..Default::default()
                })
                .diagnostics
                .iter()
                .map(LinterDiagnostic::get_category_name)
                .collect();
            rules.sort_unstable();
            rules
        };
        assert_eq!(
            rules_reported(true),
            ["lint/avoidAlterEnumAddValue", "lint/unknownRelation"]
        );
        assert_eq!(rules_reported(false), ["lint/avoidAlterEnumAddValue"]);
    }

    /// The catalog of a fresh database of the newest Postgres of the regression fixtures.
    fn regress_catalog() -> std::sync::Arc<pgls_catalog::CatalogBase> {
        let version = pgls_postgres_regress::versions().pop().unwrap();
        let snapshot: pgls_catalog::Snapshot =
            serde_json::from_str(&version.catalog_json()).unwrap();
        std::sync::Arc::new(pgls_catalog::CatalogBase::new(std::sync::Arc::new(
            snapshot,
        )))
    }

    /// Linting a PL/pgSQL function costs O(statements and expressions of its body): each is
    /// resolved once with the names in scope at it, and its scope costs a copy of the function's
    /// parameters. The rules over whole functions read the statements that the walk parsed, and
    /// don't parse them again. Functions with four statements and expressions each, with every
    /// rule and typechecking on. In a release build, 20,000 such functions (100,000 statements)
    /// take 5.3 s.
    #[test]
    fn plpgsql_bodies_are_linted_in_linear_time() {
        let catalog_base = regress_catalog();
        // The analyser takes the statements, so each run parses them again.
        LinearTime::new(
            "linting PL/pgSQL functions",
            |functions| functions,
            |&functions| lint_plpgsql_functions(functions, &catalog_base),
        )
        .calibrated_to(std::time::Duration::from_millis(30))
        .assert();
    }

    /// `noUnassignedRecord` follows each read of a field of a record that a statement assigns
    /// back to the last assignment, in O(depth of the statement × log of the assignments), and
    /// resolves the expressions of a statement only where it reports one.
    #[test]
    fn field_reads_before_an_assignment_are_checked_in_linear_time() {
        use pgls_text_size::TextSize;

        LinearTime::new(
            "following the reads of a record",
            |reads| {
                let sql = format!(
                    "create function f() returns int language plpgsql as $$
declare
  r record;
begin
{}  select 1 as id into r;
  return r.id;
end $$",
                    "  raise notice '%', r.id;\n".repeat(reads)
                );
                (reads, sql)
            },
            |(reads, sql)| {
                // The analyser takes the statements, so each run parses them again.
                let range = TextRange::at(TextSize::from(0), TextSize::of(sql.as_str()));
                let root = pgls_query::parse(sql).unwrap().into_root().unwrap();
                let body = AnalysableStatement::function_body(&root, sql, range);
                let mut stmts = vec![AnalysableStatement::new(root, range).with_sql(sql)];
                stmts.extend(body);
                let rule_filter = RuleFilter::Rule("correctness", "noUnassignedRecord");
                let options = LinterOptions::default();
                let analyser = Analyser::new(crate::AnalyserConfig {
                    options: &options,
                    filter: AnalysisFilter {
                        enabled_rules: Some(slice::from_ref(&rule_filter)),
                        ..Default::default()
                    },
                });
                let started = CpuTime::now();
                let result = analyser.analyse(crate::AnalyserParams {
                    stmts: stmts.into(),
                    search_path: vec!["public".into()],
                    ..Default::default()
                });
                let elapsed = started.elapsed();
                assert_eq!(result.diagnostics.len(), *reads);
                elapsed
            },
        )
        .assert();
    }

    /// `noUnassignedRecord` checks each default that reads a field of a record and each
    /// `RETURN NEXT` of a record like a read of its field: a `NULL` assigned last is found by a
    /// binary search. Each default is in a block of its own: libpg_query's compile looks each
    /// declared name up in a list of the names before it in its block (`plpgsql_ns_lookup`),
    /// which is quadratic in the declarations of a block. With all of them in one block, the
    /// nightly run spent 20 minutes compiling up to 131,072 of them, and the analyser 1.2 s.
    #[test]
    fn defaults_and_returned_records_are_checked_in_linear_time() {
        use pgls_text_size::TextSize;

        LinearTime::new(
            "following the defaults and returns of a record",
            |uses| {
                let sql = format!(
                    "create function f() returns setof record language plpgsql as $$
declare
  r record;
begin
{}  select 1 as id into r;
{}end $$",
                    "  declare x int := r.id; begin end;\n".repeat(uses),
                    "  r := null;\n  return next r;\n".repeat(uses)
                );
                (uses, sql)
            },
            |(uses, sql)| {
                // The analyser takes the statements, so each run parses them again. The body is
                // compiled before the timing, as the workspace passes it.
                let range = TextRange::at(TextSize::from(0), TextSize::of(sql.as_str()));
                let root = pgls_query::parse(sql).unwrap().into_root().unwrap();
                let body = AnalysableStatement::function_body(&root, sql, range);
                let plpgsql = pgls_query_ext::plpgsql_body::PlpgsqlBody::of(&root, sql)
                    .map(std::sync::Arc::new);
                let mut stmts = vec![
                    AnalysableStatement::new(root, range)
                        .with_sql(sql)
                        .with_plpgsql(plpgsql),
                ];
                stmts.extend(body);
                let rule_filter = RuleFilter::Rule("correctness", "noUnassignedRecord");
                let options = LinterOptions::default();
                let analyser = Analyser::new(crate::AnalyserConfig {
                    options: &options,
                    filter: AnalysisFilter {
                        enabled_rules: Some(slice::from_ref(&rule_filter)),
                        ..Default::default()
                    },
                });
                let started = CpuTime::now();
                let result = analyser.analyse(crate::AnalyserParams {
                    stmts: stmts.into(),
                    search_path: vec!["public".into()],
                    ..Default::default()
                });
                let elapsed = started.elapsed();
                assert_eq!(result.diagnostics.len(), 2 * *uses);
                elapsed
            },
        )
        .assert();
    }

    /// Lints `functions` PL/pgSQL functions, checks what is reported and returns how long the
    /// analyser took by [`CpuTime`], without parsing them.
    fn lint_plpgsql_functions(
        functions: usize,
        catalog_base: &std::sync::Arc<pgls_catalog::CatalogBase>,
    ) -> std::time::Duration {
        use pgls_text_size::TextSize;

        let function = |i: usize| {
            format!(
                "create function f{i}(a int4) returns int4 language plpgsql as $$
declare
  b int4 := a + {i};
begin
  if b > 0 then
    return (select count(*)::int4 from pg_class where relpages > b);
  end if;
  return a * 2;
end $$;\n"
            )
        };
        let sql: String = (0..functions).map(function).collect();
        let mut stmts = Vec::new();
        let mut start = 0;
        for i in 0..functions {
            let text = function(i);
            let text = text.trim_end();
            let range = TextRange::at(start.try_into().unwrap(), TextSize::of(text));
            let root = pgls_query::parse(text).unwrap().into_root().unwrap();
            let body = AnalysableStatement::function_body(&root, text, range);
            assert_eq!(body.len(), 4, "{body:?}");
            stmts.push(AnalysableStatement::new(root, range).with_sql(text));
            stmts.extend(body);
            start += text.len() + 1;
        }
        assert_eq!(start, sql.len());
        let options = LinterOptions::default();
        let analyser = Analyser::new(crate::AnalyserConfig {
            options: &options,
            filter: AnalysisFilter::default(),
        });
        let started = CpuTime::now();
        let result = analyser.analyse(crate::AnalyserParams {
            stmts: stmts.into(),
            catalog_base: Some(catalog_base.clone()),
            search_path: vec!["public".into()],
            typecheck: true,
            ..Default::default()
        });
        let elapsed = started.elapsed();
        // Each function only reads, so it could be STABLE.
        let could_be_stable = |diagnostic: &&LinterDiagnostic| {
            diagnostic.get_category_name() == "lint/preferLowerVolatility"
        };
        assert_eq!(
            result.diagnostics.iter().filter(could_be_stable).count(),
            functions
        );
        let in_bodies = result
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                !diagnostic.get_category_name().starts_with("lint/require")
                    && !could_be_stable(diagnostic)
            })
            .count();
        assert_eq!(in_bodies, 0, "{:?}", result.diagnostics.first());
        elapsed
    }
}
