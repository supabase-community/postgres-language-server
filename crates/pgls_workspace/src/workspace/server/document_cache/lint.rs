//! What the analysis of a document leaves for the analysis after an edit: the last analysis,
//! and states of the analysis to resume it from, see [`AnalysisCheckpoint`].
//!
//! An edit keeps the diagnostics of the statements before it, unless their rules looked at the
//! statements after them, see [`AnalysisResult::lookahead`], and the analysis resumes at the
//! last checkpoint before the first statement that changed. The statements after it are
//! analysed again, since the catalog and the session before them may have changed.
//!
//! [`AnalysisResult::lookahead`]: pgls_analyser::AnalysisResult::lookahead

use std::sync::Arc;

use pgls_analyser::AnalysisCheckpoint;
use pgls_text_size::TextSize;
use pgls_walk::Unit;

use super::{ContentChange, MigrationContext};
use crate::workspace::server::analysis::DocumentAnalysis;

/// The states a document keeps to resume its analysis from. Each holds a copy of the catalog's
/// maps of the objects that the file changed before it, like a walk checkpoint. An analysis
/// records one at the statement of the last edit, where the next keystroke most likely is, and
/// one at the first statement whose rules look at the statements after it, before which the
/// analysis resumes when the edit is after it. The third keeps the statement of the edit before,
/// for edits that alternate between two places.
const LINT_CHECKPOINTS_MAX: usize = 3;

/// What an analysis resumes from: the last analysis, whose diagnostics before the checkpoint
/// are kept, and the checkpoint.
pub(crate) struct LintResumption {
    pub(crate) previous: Arc<DocumentAnalysis>,
    pub(crate) from: AnalysisCheckpoint,
}

/// What the document looks like where it matters to the statements before an edit, besides
/// their text, see [`LintCache::resumption`].
pub(crate) struct LintContext<'a> {
    pub(crate) sections: &'a [Unit],
    /// The number of top-level statements that the analysis walks.
    pub(crate) statement_count: usize,
}

#[derive(Default)]
pub(crate) struct LintCache {
    /// The last analysis, of the content or of one before it.
    previous: Option<Arc<DocumentAnalysis>>,
    /// The text before it, and the top-level statements that start before it, are the same as
    /// in the content that [`Self::previous`] analysed.
    unchanged_before: TextSize,
    /// Least recently recorded first. They start at or before [`Self::unchanged_before`].
    checkpoints: Vec<AnalysisCheckpoint>,
    /// The context of the document that the entries were computed in.
    context: MigrationContext,
}

impl LintCache {
    /// Keeps `analysis`, of the current content, for the analysis after the next edit, with the
    /// checkpoints that it recorded.
    pub(crate) fn record(
        &mut self,
        analysis: Arc<DocumentAnalysis>,
        checkpoints: Vec<AnalysisCheckpoint>,
    ) {
        self.previous = Some(analysis);
        self.unchanged_before = TextSize::from(u32::MAX);
        for checkpoint in checkpoints {
            self.checkpoints
                .retain(|recorded| recorded.at() != checkpoint.at());
            if self.checkpoints.len() == LINT_CHECKPOINTS_MAX {
                self.checkpoints.remove(0);
            }
            self.checkpoints.push(checkpoint);
        }
    }

    /// Where an analysis of the current content in `context` resumes: the last checkpoint before
    /// the first statement that changed since the last analysis, and before the first one whose
    /// diagnostics may have changed with the text after it, see
    /// [`pgls_analyser::AnalysisResult::lookahead`]. `None` if the analysis starts at the
    /// beginning of the file.
    ///
    /// Cost: O(statements that look ahead) and a copy of the catalog's maps of the checkpoint.
    pub(crate) fn resumption(&self, context: &LintContext) -> Option<LintResumption> {
        let previous = self.previous.as_ref()?;
        let mut limit = self.unchanged_before;
        // Whether the file has more than one statement is the same, which is all the statements
        // that only read the number of statements look at.
        let same_count = !previous.has_sections()
            && context.sections.is_empty()
            && (previous.statement_count() > 1) == (context.statement_count > 1);
        if let Some((start, _)) = previous
            .lookahead()
            .iter()
            .find(|(_, lookahead)| lookahead.later_statements || !same_count)
        {
            limit = limit.min(*start);
        }
        let from = self
            .checkpoints
            .iter()
            .filter(|checkpoint| checkpoint.at() <= limit && checkpoint.fits(context.sections))
            .max_by_key(|checkpoint| checkpoint.at())?;
        Some(LintResumption {
            previous: Arc::clone(previous),
            from: from.clone(),
        })
    }

    /// Where the next analysis records checkpoints, after one that resumes at `from`, see
    /// [`LINT_CHECKPOINTS_MAX`]: at `edited`, the start of the statement of the last edit, and
    /// at the first statement that looks at the statements after it in the last analysis,
    /// unless a checkpoint there is kept. In file order.
    pub(crate) fn checkpoints_to_record(
        &self,
        edited: Option<TextSize>,
        from: TextSize,
    ) -> Vec<TextSize> {
        let lookahead = self
            .previous
            .as_ref()
            .and_then(|previous| previous.lookahead().first())
            .map(|(start, _)| *start)
            .filter(|start| *start <= self.unchanged_before);
        let mut at: Vec<TextSize> = edited
            .into_iter()
            .chain(lookahead)
            .filter(|at| {
                *at >= from
                    && !self
                        .checkpoints
                        .iter()
                        .any(|checkpoint| checkpoint.at() == *at)
            })
            .collect();
        at.sort_unstable();
        at.dedup();
        at
    }

    /// Takes out the entries that `context` invalidates, and returns them: those of the
    /// statements from the first boundary where it differs from the context of the entries.
    /// Unlike an edit, a boundary at the start of a statement changes the state before it: a
    /// section marker there puts the statement in another section, like
    /// [`super::WalkCache::set_context`].
    pub(crate) fn set_context(&mut self, context: &MigrationContext) -> LintCache {
        let Some(changed) = self.context.first_difference(context) else {
            return LintCache::default();
        };
        self.context = context.clone();
        self.invalidate_from(changed, |at| at < changed)
    }

    /// Takes out what `change` invalidates, and returns it: the checkpoints after the first
    /// statement that changed, and the last analysis if nothing of it is kept. A checkpoint stays
    /// valid while the text before its statement and the statements before it are the same.
    pub(crate) fn content_changed(&mut self, change: ContentChange) -> LintCache {
        let changed = change.unchanged.min(change.first_changed_statement);
        self.invalidate_from(changed, |at| at <= changed)
    }

    /// The content changed at `changed`: only what is before it is still valid, and the
    /// checkpoints at the offsets that `valid` accepts.
    fn invalidate_from(
        &mut self,
        changed: TextSize,
        valid: impl Fn(TextSize) -> bool,
    ) -> LintCache {
        self.unchanged_before = self.unchanged_before.min(changed);
        let (checkpoints, invalid) =
            std::mem::take(&mut self.checkpoints)
                .into_iter()
                .partition(|checkpoint| {
                    checkpoint.at() <= self.unchanged_before && valid(checkpoint.at())
                });
        self.checkpoints = checkpoints;
        // An edit at the start keeps nothing of the last analysis. Otherwise it is kept even
        // without checkpoints: the next analysis records them where it says, see
        // [`Self::checkpoints_to_record`].
        let previous = if self.unchanged_before == TextSize::from(0) {
            self.previous.take()
        } else {
            None
        };
        LintCache {
            previous,
            unchanged_before: TextSize::from(0),
            checkpoints: invalid,
            context: MigrationContext::default(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.previous.is_none() && self.checkpoints.is_empty()
    }

    /// The number of checkpoints.
    pub(crate) fn checkpoints(&self) -> usize {
        self.checkpoints.len()
    }
}
