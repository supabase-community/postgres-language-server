use std::sync::atomic::{AtomicU64, Ordering};

use pgls_line_index::LineIndex;

/// Represents an open [`textDocument`]. The session keeps each state of the document in its own
/// `Arc`, see [`Session::is_current_document`].
///
/// [`textDocument`]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocumentItem
/// [`Session::is_current_document`]: crate::session::Session::is_current_document
pub(crate) struct Document {
    /// The client's version of the document. It is only sent back to the client, e.g. with the
    /// diagnostics: it can repeat when the document is closed and opened again, so it doesn't
    /// tell whether a result is outdated.
    pub(crate) version: i32,
    pub(crate) line_index: LineIndex,
    /// The newest diagnostics run that published diagnostics of this state of the document, see
    /// [`Document::publishes_run`].
    published_run: AtomicU64,
}

impl Document {
    pub(crate) fn new(version: i32, text: &str) -> Self {
        Self {
            version,
            line_index: LineIndex::new(text),
            published_run: AtomicU64::new(0),
        }
    }

    /// Whether the diagnostics run `run` is newer than every run that published diagnostics of
    /// this state of the document, and records it as the newest if it is. The session numbers its
    /// runs as they start, and a run that starts later sees settings at least as new, so a run
    /// that finishes after a newer one, e.g. one that started before the linter was disabled,
    /// mustn't replace its diagnostics. The version doesn't tell them apart.
    pub(crate) fn publishes_run(&self, run: u64) -> bool {
        self.published_run.fetch_max(run, Ordering::Relaxed) < run
    }
}
