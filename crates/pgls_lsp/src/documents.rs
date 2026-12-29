use std::sync::Arc;

use pgls_line_index::LineIndex;

/// A state of an open [`textDocument`], which a request or a diagnostics run works on. The
/// [`SessionState`] makes one per open and change.
///
/// [`textDocument`]: https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocumentItem
/// [`SessionState`]: crate::session_state::SessionState
#[derive(Clone, Debug)]
pub(crate) struct Document {
    /// The workspace's generation of the text, which its `open_file` or `change_file` returned,
    /// `None` if the workspace doesn't have the text. It tells whether a result is outdated:
    /// unlike the version, it never repeats, also not when the document is closed and opened
    /// again. A request passes it to the workspace, which then reads exactly this text.
    pub(crate) generation: Option<u64>,
    /// The client's version of the document. It is only sent back to the client, e.g. with the
    /// diagnostics.
    pub(crate) version: i32,
    /// The line index of the text, which the workspace's offsets of a read of `generation` are
    /// in.
    pub(crate) line_index: Arc<LineIndex>,
    /// How many diagnostics the client was last sent for the document, or gets next, also for an
    /// earlier text: what it shows. Only the edits of a formatting depend on it, no step does.
    pub(crate) diagnostics_shown: usize,
    /// Whether the client got complete diagnostics since the document was opened. Until then, hints
    /// and tokens don't wait for a schema that isn't loaded either, see
    /// [`Session::answers_later`](crate::session::Session::answers_later).
    pub(crate) is_complete: bool,
}
