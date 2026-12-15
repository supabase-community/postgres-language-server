use pgls_text_edit::TextEdit as PglsTextEdit;
use pgls_workspace::features::format::{PullFileFormattingParams, PullFormattingResult};
use tower_lsp_server::ls_types::{
    DocumentFormattingParams, DocumentRangeFormattingParams, TextEdit,
};

use crate::{
    adapters::{from_lsp, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The formatted document.
pub(crate) fn pull_formatting(
    session: &Session,
    doc: &Document,
    params: DocumentFormattingParams,
) -> Result<PullFormattingResult, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    Ok(session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: None,
            generation: doc.generation,
        })?)
}

/// The document with the statements in the range of `params` formatted.
pub(crate) fn pull_range_formatting(
    session: &Session,
    doc: &Document,
    params: DocumentRangeFormattingParams,
) -> Result<PullFormattingResult, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);
    let range = from_lsp::text_range(&doc.line_index, params.range, session.position_encoding())?;

    Ok(session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: Some(range),
            generation: doc.generation,
        })?)
}

/// The edits that turn the document into the formatted text of `result`, whose original text is
/// the document's.
pub(crate) fn formatting(
    session: &Session,
    doc: &Document,
    result: PullFormattingResult,
) -> Result<Option<Vec<TextEdit>>, LspError> {
    if result.original == result.formatted {
        return Ok(None);
    }

    let diff = PglsTextEdit::from_unicode_words(&result.original, &result.formatted);
    let edits = to_lsp::text_edits(
        &diff,
        &result.original,
        &doc.line_index,
        session.position_encoding(),
    )?;

    Ok(Some(edits))
}
