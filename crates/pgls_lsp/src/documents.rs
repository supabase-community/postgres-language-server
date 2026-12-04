use std::sync::Arc;

use pgls_line_index::LineIndex;

/// A state of an open [`textDocument`], which a request or a diagnostics run works on. The
/// [`SessionState`] makes one per open and change.
///
/// [`textDocument`]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocumentItem
/// [`SessionState`]: crate::session_state::SessionState
#[derive(Clone, Debug)]
pub(crate) struct Document {
    /// The number of this state among all states of all documents of the session. It tells
    /// whether a result is outdated: unlike the version, it never repeats, also not when the
    /// document is closed and opened again.
    pub(crate) generation: u64,
    /// The client's version of the document. It is only sent back to the client, e.g. with the
    /// diagnostics.
    pub(crate) version: i32,
    pub(crate) line_index: Arc<LineIndex>,
}
