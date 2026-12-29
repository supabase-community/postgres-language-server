//! Checks of the document caches against a computation from scratch, in builds with debug
//! assertions: the tests, the simulations and the fuzzers. What an edit keeps is only right if
//! nothing it depends on changed, and a dependency that nobody recorded shows as a stale result,
//! which looks like any other. So whatever a request took from the cache is computed again from
//! the start of the file, and the two have to be the same.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pgls_analyser::{AnalysisCheckpoint, AnalysisResult};
use pgls_catalog::renumber_file_types;
use pgls_text_size::TextSize;
use pgls_walk::{AnalysableStatement, WalkState};

use super::{
    WorkspaceServer, document::Document, document_cache::ResolvedStatement, walk::EditorRequest,
};

/// The number of statements, with those of function bodies, up to which a document is checked.
/// The check walks the whole file once per edit and keeps a state per statement, each with the
/// objects before it, so its cost grows with the square of the file. The dependencies between
/// statements that it is there for don't need a long file. Longer ones aren't checked, so the
/// tests that measure time and memory on them measure the real work.
pub(super) const SELF_CHECK_STATEMENTS_MAX: usize = 200;

/// Whether a document with the statements `stmts` is short enough to check.
pub(super) fn is_checked(stmts: &[AnalysableStatement]) -> bool {
    stmts.len() <= SELF_CHECK_STATEMENTS_MAX
}

/// A walk over a whole document from its start, and which entries of the [`WalkCache`] were
/// compared with it.
pub(crate) struct ScratchWalk {
    /// What each top-level statement resolved, by its start, see [`resolved_state`].
    resolved: BTreeMap<TextSize, String>,
    /// The state at each top-level statement, and at each other place that a checkpoint is at.
    states: BTreeMap<TextSize, WalkState>,
    checked_resolved: BTreeSet<TextSize>,
    checked_body_snapshot: Option<TextSize>,
}

impl ScratchWalk {
    /// The entry of the top-level statement at `at` is another one now.
    pub(crate) fn uncheck_resolved(&mut self, at: TextSize) {
        self.checked_resolved.remove(&at);
    }
}

/// What a statement resolved, as text that two walks have in common.
fn resolved_state<'a>(
    statements: impl Iterator<Item = (&'a AnalysableStatement, String)>,
) -> String {
    statements
        .map(|(stmt, references)| {
            let function = renumber_file_types(&format!("{:?}", stmt.function));
            format!("{:?} in {function}\n{references}\n", stmt.range)
        })
        .collect()
}

fn references_state(references: &[pgls_resolve::Reference]) -> String {
    renumber_file_types(&format!("{references:?}"))
}

fn assert_same(what: &str, at: TextSize, doc: &Document, kept: &str, scratch: &str) {
    if kept == scratch {
        return;
    }
    let first = kept
        .lines()
        .zip(scratch.lines())
        .find(|(kept, scratch)| kept != scratch);
    panic!(
        "the document cache kept a stale {what} at {at:?}.\nfirst difference: {first:#?}\nkept:\n{kept}\nfrom scratch:\n{scratch}\ndocument:\n{}",
        doc.text()
    );
}

/// Checks `result`, of an analysis that resumed at a checkpoint and kept what the one before found
/// up to there, and `checkpoints`, the one it resumed at and those it recorded, against
/// `scratch`, the analysis of the same text from its start.
///
/// Cost: that of the analysis from the start, which the caller made, and formatting the results.
pub(super) fn check_analysis<'c>(
    result: &AnalysisResult,
    checkpoints: impl Iterator<Item = &'c AnalysisCheckpoint>,
    scratch: &AnalysisResult,
    doc: &Document,
) {
    let state = |result: &AnalysisResult| {
        // No rest pattern, so that a new field has to be added here or left out on purpose.
        let AnalysisResult {
            diagnostics,
            stopped,
            // Of the statements that were analysed, not of the file.
            rule_timings: _,
            plpgsql_check_scopes,
            diagnostic_statements,
            lookahead,
            // Compared by the state they are at.
            checkpoints: _,
        } = result;
        let diagnostics: Vec<String> = diagnostic_statements
            .iter()
            .zip(diagnostics)
            .map(|(at, diagnostic)| format!("{at:?}: {diagnostic:?}\n"))
            .collect();
        let lookahead: Vec<String> = lookahead
            .iter()
            .map(|(at, lookahead)| format!("{at:?} looked at {lookahead:?}\n"))
            .collect();
        renumber_file_types(&format!(
            "stopped {stopped}, {} diagnostics\n{}{}scopes {plpgsql_check_scopes:?}",
            diagnostics.len(),
            diagnostics.concat(),
            lookahead.concat(),
        ))
    };
    let start = TextSize::from(0);
    assert_same("analysis", start, doc, &state(result), &state(scratch));
    for checkpoint in checkpoints {
        let from_scratch = scratch
            .checkpoints
            .iter()
            .find(|scratch| scratch.at() == checkpoint.at())
            .map(AnalysisCheckpoint::debug_state)
            .unwrap_or_default();
        assert_same(
            "analysis checkpoint",
            checkpoint.at(),
            doc,
            &checkpoint.debug_state(),
            &from_scratch,
        );
    }
}

impl WorkspaceServer {
    /// Checks everything that the walk cache holds for `request`, see the module documentation.
    /// A request on an outdated generation has an empty cache.
    ///
    /// Cost: a walk of the file per edit, if the cache kept anything over it, and per request
    /// formatting the checkpoints and what was resolved since the last check.
    pub(super) fn check_walk_cache(&self, request: &EditorRequest, doc: &Document) {
        // Only what an edit kept, or what was computed from that, can be stale.
        if !request.with_walk(doc, |walk| walk.outlived_an_edit()) {
            return;
        }
        let Some(input) = doc.document_walk_input(&|| false) else {
            return;
        };
        if !is_checked(&input.stmts) {
            return;
        }
        let places = request.with_walk(doc, |walk| match &walk.scratch {
            Some(scratch)
                if walk
                    .checkpoints()
                    .iter()
                    .all(|checkpoint| scratch.states.contains_key(&checkpoint.at())) =>
            {
                None
            }
            _ => Some(
                walk.checkpoints()
                    .iter()
                    .map(WalkState::at)
                    .collect::<Vec<_>>(),
            ),
        });
        if let Some(places) = places {
            let scratch = self.scratch_walk(request, doc, &input.stmts, &input.unparsable, places);
            request.with_walk(doc, |walk| walk.scratch = Some(scratch));
        }
        // Compared without the lock, which an edit waits for.
        type Resolved = Vec<(TextSize, Arc<[ResolvedStatement]>)>;
        let (checkpoints, resolved, snapshot, scratch) = request.with_walk(doc, |walk| {
            let checked = walk
                .scratch
                .as_ref()
                .map(|scratch| scratch.checked_resolved.clone())
                .unwrap_or_default();
            let resolved: Resolved = walk
                .all_resolved()
                .filter(|(at, _)| !checked.contains(at))
                .map(|(at, statements)| (at, Arc::clone(statements)))
                .collect();
            (
                walk.checkpoints().to_vec(),
                resolved,
                walk.statement_snapshot(),
                walk.scratch.take(),
            )
        });
        // Another request may be comparing with it.
        let Some(mut scratch) = scratch else {
            return;
        };
        for checkpoint in &checkpoints {
            if let Some(state) = scratch.states.get(&checkpoint.at()) {
                assert_same(
                    "checkpoint",
                    checkpoint.at(),
                    doc,
                    &checkpoint.debug_state(),
                    &state.debug_state(),
                );
            }
        }
        for (at, statements) in &resolved {
            let kept = resolved_state(
                statements
                    .iter()
                    .map(|resolved| (&resolved.stmt, references_state(&resolved.references))),
            );
            let from_scratch = scratch.resolved.get(at).map_or("", String::as_str);
            assert_same("resolved statement", *at, doc, &kept, from_scratch);
            scratch.checked_resolved.insert(*at);
        }
        if let Some((at, catalog)) = snapshot
            && let Some(state) = scratch.states.get(&at)
        {
            assert_same(
                "snapshot",
                at,
                doc,
                &catalog.debug_state(),
                &state.debug_catalog(),
            );
        }
        request.with_walk(doc, |walk| {
            walk.scratch.get_or_insert(scratch);
        });
    }

    /// Checks `catalog`, which the cache has for the statements of the function body of the
    /// top-level statement at `top`, against a walk to `stmt_start`, a statement of the body.
    pub(super) fn check_body_catalog(
        &self,
        request: &EditorRequest,
        doc: &Document,
        top: TextSize,
        stmt_start: TextSize,
        catalog: &pgls_catalog::Catalog,
    ) {
        let unchecked = request.with_walk(doc, |walk| {
            walk.outlived_an_edit()
                && walk
                    .scratch
                    .as_mut()
                    .is_some_and(|scratch| scratch.checked_body_snapshot.replace(top) != Some(top))
        });
        if !unchecked {
            return;
        }
        let Some(input) = doc.document_walk_input(&|| false) else {
            return;
        };
        let walk = self.walk_from_scratch(
            request,
            doc,
            &input.stmts,
            &input.unparsable,
            stmt_start,
            &[],
            |_, _| {},
        );
        assert_same(
            "snapshot of a function body",
            top,
            doc,
            &catalog.debug_state(),
            &walk.catalog.debug_state(),
        );
    }

    fn scratch_walk(
        &self,
        request: &EditorRequest,
        doc: &Document,
        stmts: &[AnalysableStatement],
        unparsable: &[pgls_walk::UnparsableStatement],
        mut places: Vec<TextSize>,
    ) -> ScratchWalk {
        let ranges = doc.statement_ranges();
        places.extend(ranges.iter().map(|range| range.start()));
        places.sort_unstable();
        places.dedup();
        let mut resolved: BTreeMap<TextSize, Vec<(AnalysableStatement, String)>> = ranges
            .iter()
            .map(|range| (range.start(), Vec::new()))
            .collect();
        let end = TextSize::from(u32::MAX);
        let walk = self.walk_from_scratch(
            request,
            doc,
            stmts,
            unparsable,
            end,
            &places,
            |stmt, file_context| {
                if stmt.sql.is_none() || stmt.has_identifier_parameters {
                    return;
                }
                let references = references_state(&file_context.resolution(stmt).references);
                let mut stmt = stmt.clone();
                if stmt.is_plpgsql()
                    && let Some(row) = file_context.body_trigger_row()
                {
                    stmt.function = stmt
                        .function
                        .map(|function| function.with_trigger_row(row.clone()));
                }
                if let Some((_, statements)) = resolved.range_mut(..=stmt.range.start()).next_back()
                {
                    statements.push((stmt, references));
                }
            },
        );
        ScratchWalk {
            resolved: resolved
                .into_iter()
                .map(|(at, statements)| {
                    let state = resolved_state(
                        statements
                            .iter()
                            .map(|(stmt, references)| (stmt, references.clone())),
                    );
                    (at, state)
                })
                .collect(),
            states: walk
                .checkpoints
                .into_iter()
                .map(|state| (state.at(), state))
                .collect(),
            checked_resolved: BTreeSet::new(),
            checked_body_snapshot: None,
        }
    }
}
