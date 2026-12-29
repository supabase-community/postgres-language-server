use pgls_workspace::{
    WorkspaceError,
    features::inlay_hints::{InlayHintKind, PullInlayHintsParams, PullInlayHintsResult},
};
use tower_lsp_server::ls_types;

use crate::{
    adapters::{from_lsp, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The hints of the range of `params`, `None` if the database can't be reached, or its schema
/// is still loading and the client is asked again.
#[tracing::instrument(level = "debug", skip(session, doc))]
pub(crate) fn pull_inlay_hints(
    session: &Session,
    doc: &Document,
    params: ls_types::InlayHintParams,
) -> Result<Option<PullInlayHintsResult>, LspError> {
    let url = params.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);
    let range = from_lsp::text_range(&doc.line_index, params.range, session.position_encoding())?;

    let can_refresh = session.refresh_support().inlay_hints;
    if session.answers_later(doc, project_key, &path, can_refresh) {
        return Ok(None);
    }
    match session.workspace.pull_inlay_hints(PullInlayHintsParams {
        project_key,
        path,
        range,
        generation: doc.generation,
    }) {
        Ok(result) => Ok(Some(result)),
        // The client is asked to request them again once the database is back.
        Err(WorkspaceError::DatabaseConnectionError(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The hints of [`pull_inlay_hints`], placed in the document.
pub(crate) fn inlay_hints(
    session: &Session,
    doc: &Document,
    result: Option<PullInlayHintsResult>,
) -> Option<Vec<ls_types::InlayHint>> {
    let result = result?;
    let encoding = session.position_encoding();
    // A hint that can't be placed is left out rather than failing the whole response.
    let hints = result
        .hints
        .into_iter()
        .filter_map(|hint| {
            let position = to_lsp::position(&doc.line_index, hint.offset, encoding)
                .inspect_err(|error| tracing::warn!("Skipping an inlay hint: {error}"))
                .ok()?;
            Some(ls_types::InlayHint {
                position,
                label: ls_types::InlayHintLabel::String(hint.label),
                kind: Some(match hint.kind {
                    InlayHintKind::Parameter => ls_types::InlayHintKind::PARAMETER,
                }),
                text_edits: None,
                tooltip: None,
                padding_left: None,
                padding_right: Some(true),
                data: None,
            })
        })
        .collect();

    Some(hints)
}
