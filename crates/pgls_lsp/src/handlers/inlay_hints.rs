use pgls_workspace::{
    WorkspaceError, catalog_wait,
    features::inlay_hints::{InlayHintKind, PullInlayHintsParams, PullInlayHintsResult},
};
use tower_lsp_server::ls_types;

use crate::{
    adapters::{from_lsp, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The hints of the range of `params`, `None` if the database can't be reached
/// or its catalog is still loading.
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

    let params = PullInlayHintsParams {
        project_key,
        path,
        range,
        generation: doc.generation,
    };
    let pull = || session.workspace.pull_inlay_hints(params);
    let pulled = if session.refreshes_inlay_hints() {
        catalog_wait::without_waiting(pull)
    } else {
        pull()
    };
    match pulled {
        Ok(result) => {
            if result.provisional {
                session.answered_while_loading(&url);
            }
            Ok(Some(result))
        }
        Err(WorkspaceError::DatabaseConnectionError(error)) => {
            session.answered_without_database(&url, &error);
            Ok(None)
        }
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
