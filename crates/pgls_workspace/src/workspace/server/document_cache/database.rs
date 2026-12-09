//! What the checks against the database found for each statement of a document.
//!
//! This is the interim step of the owner's decision OD5: the language server runs the database
//! checks when a file is opened or saved, and a pull while the user types reuses their results
//! for the statements whose text is unchanged. The statement table (plan item P16) replaces this
//! storage with a column of the statement.

use std::sync::{Arc, Weak};

use pgls_catalog::Snapshot;
use pgls_diagnostics::{Diagnostic, DiagnosticExt, category, serde::Diagnostic as SDiagnostic};
use pgls_suppressions::PendingDiagnostic;
use pgls_text_size::TextRange;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{settings::PlPgSqlCheckSettings, workspace::StatementId};

/// What the checks against the database found for one statement.
#[derive(Default, Clone)]
pub(crate) struct StatementDatabaseResult {
    /// The diagnostics, with spans relative to the start of the statement.
    pub(crate) diagnostics: Vec<SDiagnostic>,
    /// Whether plpgsql_check checked the statement. It locates the syntax errors of a PL/pgSQL
    /// body, so the syntax error of libpg_query, which spans the whole body, isn't reported.
    pub(crate) plpgsql_checked: bool,
}

impl StatementDatabaseResult {
    fn is_empty(&self) -> bool {
        self.diagnostics.is_empty() && !self.plpgsql_checked
    }
}

/// What the last run of the database checks found for the top-level statements of a document,
/// by statement text: the results of the occurrences of the text, in document order. Statements
/// without a result aren't kept, so it holds at most one entry per statement of the document at
/// the last run.
///
/// The versions of a document share what the run found: an edit copies only what it changed
/// since, so that an edit while a read holds the previous version doesn't copy the diagnostics.
#[derive(Default, Clone)]
pub(crate) struct DatabaseResults {
    statements: Arc<FxHashMap<StatementId, Vec<StatementDatabaseResult>>>,
    /// The texts of `statements` that edits removed from the document since the last run. They
    /// have no results, also when an edit adds them again. At most the entries of `statements`.
    removed: FxHashSet<StatementId>,
    /// The statements that edits added since the last run, which it didn't check. At most the
    /// statements of the document: an edit drops the ones it removed.
    unchecked: FxHashSet<StatementId>,
    /// The snapshot and the settings that the last run ran plpgsql_check with. The snapshot only
    /// for its identity: a `Weak` keeps the allocation, so that no other snapshot can have its
    /// address, but not the snapshot.
    pub(crate) checked_with: Option<(Weak<Snapshot>, PlPgSqlCheckSettings)>,
}

/// What [`DatabaseResults::reuse`] finds for the statements of a document.
#[derive(Default)]
pub(crate) struct DatabaseDiagnostics {
    pub(crate) diagnostics: Vec<SDiagnostic>,
    /// The ranges of the statements that plpgsql_check checked.
    pub(crate) plpgsql_checked: Vec<TextRange>,
    /// The ranges of the statements that the last run didn't check, because an edit added them
    /// since. Their database diagnostics aren't known.
    pub(crate) unchecked: Vec<TextRange>,
}

impl DatabaseDiagnostics {
    /// The diagnostics that the database checks may report for the statements they haven't
    /// checked yet, so that a suppression of one isn't reported as unused before they do.
    pub(crate) fn pending(&self) -> Vec<PendingDiagnostic> {
        let categories = [category!("typecheck"), category!("plpgsql_check")];
        self.unchecked
            .iter()
            .flat_map(|span| {
                categories.map(|category| PendingDiagnostic {
                    span: *span,
                    category,
                })
            })
            .collect()
    }
}

impl DatabaseResults {
    /// The results of the checked top-level statements, `(statement, range, result)` in document
    /// order. Each one has its own diagnostics, also when the document repeats a statement's text.
    pub(crate) fn new(
        checked: impl IntoIterator<Item = (StatementId, TextRange, StatementDatabaseResult)>,
    ) -> Self {
        let checked: Vec<_> = checked.into_iter().collect();
        // The texts with a result keep the results of all of their occurrences, so that
        // `reuse` finds an occurrence's result by its position.
        let with_results: FxHashSet<StatementId> = checked
            .iter()
            .filter(|(_, _, result)| !result.is_empty())
            .map(|(id, _, _)| id.clone())
            .collect();
        let mut statements: FxHashMap<StatementId, Vec<StatementDatabaseResult>> =
            FxHashMap::default();
        for (id, range, result) in checked {
            if !with_results.contains(&id) {
                continue;
            }
            debug_assert!(
                result.diagnostics.iter().all(|diagnostic| diagnostic
                    .span()
                    .is_none_or(|span| span.end() <= range.len())),
                "the spans are relative to the statement"
            );
            statements.entry(id).or_default().push(result);
        }
        Self {
            statements: Arc::new(statements),
            removed: FxHashSet::default(),
            unchecked: FxHashSet::default(),
            checked_with: None,
        }
    }

    /// The result of the first occurrence of the statement with the text `text`, for the
    /// recording of the simulated database.
    #[cfg(feature = "testing")]
    pub(crate) fn first_result(&self, text: &StatementId) -> Option<&StatementDatabaseResult> {
        self.statements.get(text)?.first()
    }

    /// The plpgsql_check diagnostics that the last run found for the statement with the text
    /// `text`, if it checked it. They depend only on the text, the snapshot and the settings, so
    /// every occurrence of the text has those of the first.
    pub(crate) fn plpgsql_check_diagnostics(&self, text: &StatementId) -> Option<Vec<SDiagnostic>> {
        if self.removed.contains(text) {
            return None;
        }
        let result = self.statements.get(text)?.first()?;
        result.plpgsql_checked.then(|| {
            result
                .diagnostics
                .iter()
                .filter(|diagnostic| {
                    // plpgsql_check's own category, or the category of the lint rule that ports
                    // the check, see `pgls_plpgsql_check::PlPgSqlCheckIssue::rule`.
                    diagnostic.category().is_some_and(|category| {
                        category == category!("plpgsql_check")
                            || category.name().starts_with("lint/")
                    })
                })
                .cloned()
                .collect()
        })
    }

    /// The results for the top-level statements `statements`, `(text, range)` in document order,
    /// with the spans moved to where each statement is now. They must be the statements that a
    /// run checks, as in [`Self::new`], so that the occurrences of a text match. A text whose
    /// number of occurrences changed has none, since its occurrences can't be told apart.
    pub(crate) fn reuse<'a>(
        &self,
        statements: impl IntoIterator<Item = (&'a str, TextRange)>,
    ) -> DatabaseDiagnostics {
        let mut reused = DatabaseDiagnostics::default();
        if self.statements.is_empty() && self.unchecked.is_empty() {
            return reused;
        }

        // The statements with results, and how often each text occurs in the document.
        let mut found: Vec<(&StatementId, &[StatementDatabaseResult], usize, TextRange)> =
            Vec::new();
        let mut occurrences: FxHashMap<&StatementId, usize> = FxHashMap::default();
        for (text, range) in statements {
            let statement = StatementId::new(text);
            if self.unchecked.contains(&statement) {
                reused.unchecked.push(range);
            }
            if let Some((id, results)) = self.statements.get_key_value(&statement)
                && !self.removed.contains(&statement)
            {
                let occurrence = occurrences.entry(id).or_default();
                found.push((id, results.as_slice(), *occurrence, range));
                *occurrence += 1;
            }
        }

        for (id, results, occurrence, range) in found {
            if occurrences.get(id) != Some(&results.len()) {
                continue;
            }
            let Some(result) = results.get(occurrence) else {
                continue;
            };
            if result.plpgsql_checked {
                reused.plpgsql_checked.push(range);
            }
            reused
                .diagnostics
                .extend(result.diagnostics.iter().map(|diagnostic| {
                    let span = diagnostic.span().map(|span| span + range.start());
                    debug_assert!(span.is_none_or(|span| range.contains_range(span)));
                    SDiagnostic::new(diagnostic.clone().with_file_span(span))
                }));
        }
        reused
    }

    /// An edit added the top-level statements with the texts `texts`, which the last run didn't
    /// check.
    pub(crate) fn edited<'a>(&mut self, texts: impl IntoIterator<Item = &'a str>) {
        self.unchecked
            .extend(texts.into_iter().map(StatementId::new));
    }

    /// Drops the results of the statements with the texts `removed`, which the document no longer
    /// has.
    pub(crate) fn remove(&mut self, removed: &[&str]) {
        if removed.is_empty() {
            return;
        }
        for text in removed {
            let statement = StatementId::new(text);
            self.unchecked.remove(&statement);
            if self.statements.contains_key(&statement) {
                self.removed.insert(statement);
            }
        }
        self.unchecked.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use pgls_diagnostics::{Diagnostic, DiagnosticExt, Error, serde::Diagnostic as SDiagnostic};
    use pgls_text_size::TextRange;

    use super::{DatabaseResults, StatementDatabaseResult};
    use crate::workspace::StatementId;

    #[derive(Debug, Diagnostic)]
    #[diagnostic(category = "plpgsql_check", message = "not found")]
    struct NotFound;

    impl StatementDatabaseResult {
        /// A statement that plpgsql_check checked, with a diagnostic at `span` of the statement.
        fn checked_with_diagnostic(span: TextRange) -> Self {
            Self {
                diagnostics: vec![SDiagnostic::new(Error::from(NotFound).with_file_span(span))],
                plpgsql_checked: true,
            }
        }
    }

    /// The results move with their statement, and a statement whose text changed has none.
    #[test]
    fn reuses_the_results_of_unchanged_statements() {
        let results = DatabaseResults::new([
            (
                StatementId::new("select 1;"),
                TextRange::new(0.into(), 9.into()),
                StatementDatabaseResult::default(),
            ),
            (
                StatementId::new("select a;"),
                TextRange::new(10.into(), 19.into()),
                StatementDatabaseResult::checked_with_diagnostic(TextRange::new(
                    7.into(),
                    8.into(),
                )),
            ),
            (
                StatementId::new("select b;"),
                TextRange::new(20.into(), 29.into()),
                StatementDatabaseResult::checked_with_diagnostic(TextRange::new(
                    7.into(),
                    8.into(),
                )),
            ),
        ]);

        // A statement was added before them, and `select b;` changed.
        let reused = results.reuse([
            ("select 0;", TextRange::new(0.into(), 9.into())),
            ("select 1;", TextRange::new(10.into(), 19.into())),
            ("select a;", TextRange::new(20.into(), 29.into())),
            ("select c;", TextRange::new(30.into(), 39.into())),
        ]);

        assert_eq!(
            reused
                .diagnostics
                .iter()
                .map(SDiagnostic::span)
                .collect::<Vec<_>>(),
            [Some(TextRange::new(27.into(), 28.into()))]
        );
        assert_eq!(
            reused.plpgsql_checked,
            [TextRange::new(20.into(), 29.into())]
        );
    }

    /// Each occurrence of a repeated statement keeps its own results, as long as the number of
    /// occurrences is unchanged.
    #[test]
    fn reuses_the_results_of_each_occurrence() {
        let results = DatabaseResults::new([
            (
                StatementId::new("select a;"),
                TextRange::new(0.into(), 9.into()),
                StatementDatabaseResult::default(),
            ),
            (
                StatementId::new("select a;"),
                TextRange::new(10.into(), 19.into()),
                StatementDatabaseResult::checked_with_diagnostic(TextRange::new(
                    7.into(),
                    8.into(),
                )),
            ),
        ]);

        let moved = results.reuse([
            ("select a;", TextRange::new(5.into(), 14.into())),
            ("select a;", TextRange::new(20.into(), 29.into())),
        ]);
        assert_eq!(
            moved
                .diagnostics
                .iter()
                .map(SDiagnostic::span)
                .collect::<Vec<_>>(),
            [Some(TextRange::new(27.into(), 28.into()))]
        );

        let removed = results.reuse([("select a;", TextRange::new(0.into(), 9.into()))]);
        assert_eq!(
            removed
                .diagnostics
                .iter()
                .map(SDiagnostic::span)
                .collect::<Vec<_>>(),
            []
        );
        assert!(removed.plpgsql_checked.is_empty());
    }

    /// A statement that an edit added since the last run is unchecked until it's removed or the
    /// next run.
    #[test]
    fn reports_the_statements_edited_since_the_last_run() {
        let mut results = DatabaseResults::new([]);
        results.edited(["select 2;"]);
        let statements = [
            ("select 1;", TextRange::new(0.into(), 9.into())),
            ("select 2;", TextRange::new(10.into(), 19.into())),
        ];

        let reused = results.reuse(statements);
        assert_eq!(reused.unchecked, [TextRange::new(10.into(), 19.into())]);
        assert_eq!(reused.pending().len(), 2);

        results.remove(&["select 2;"]);
        assert!(results.reuse(statements).unchecked.is_empty());
    }

    /// A statement that an edit removed has no results, also when an edit adds it again, while
    /// the copy of the results from before the edit keeps them.
    #[test]
    fn a_removed_statement_has_no_results() {
        let statement = [("select a;", TextRange::new(0.into(), 9.into()))];
        let before = DatabaseResults::new([(
            StatementId::new("select a;"),
            TextRange::new(0.into(), 9.into()),
            StatementDatabaseResult::checked_with_diagnostic(TextRange::new(7.into(), 8.into())),
        )]);
        let mut results = before.clone();
        results.remove(&["select a;"]);
        results.edited(["select a;"]);

        let reused = results.reuse(statement);
        assert!(reused.diagnostics.is_empty());
        assert_eq!(reused.unchecked, [TextRange::new(0.into(), 9.into())]);
        assert!(
            results
                .plpgsql_check_diagnostics(&StatementId::new("select a;"))
                .is_none()
        );
        assert_eq!(before.reuse(statement).diagnostics.len(), 1);
    }
}
