use pgls_line_index::{LineIndex, PositionEncoding};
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

pub(crate) fn formatting(
    session: &Session,
    params: DocumentFormattingParams,
) -> Result<Option<Vec<TextEdit>>, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    let result = session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: None,
        })?;

    result_to_edits(result, session.position_encoding())
}

pub(crate) fn range_formatting(
    session: &Session,
    doc: &Document,
    params: DocumentRangeFormattingParams,
) -> Result<Option<Vec<TextEdit>>, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);
    let range = from_lsp::text_range(&doc.line_index, params.range, session.position_encoding())?;

    let result = session
        .workspace
        .pull_file_formatting(PullFileFormattingParams {
            project_key,
            path,
            range: Some(range),
        })?;

    result_to_edits(result, session.position_encoding())
}

fn result_to_edits(
    result: PullFormattingResult,
    encoding: PositionEncoding,
) -> Result<Option<Vec<TextEdit>>, LspError> {
    if result.original == result.formatted {
        return Ok(None);
    }

    let diff = PglsTextEdit::from_unicode_words(&result.original, &result.formatted);
    let line_index = LineIndex::new(&result.original);
    let edits = to_lsp::text_edits(&diff, &line_index, encoding)?;

    Ok(Some(edits))
}
