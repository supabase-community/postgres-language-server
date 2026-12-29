use pgls_workspace::{
    WorkspaceError,
    features::goto_definition::{GoToDefinitionParams, GoToDefinitionResult},
};
use tower_lsp_server::ls_types::{self, Uri};

use crate::{
    adapters::{get_cursor_position, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// Where the name at the position of `params` is declared, `None` if the database can't be
/// reached.
#[tracing::instrument(level = "debug", skip(session, doc), err)]
pub(crate) fn pull_definition(
    session: &Session,
    doc: &Document,
    params: ls_types::GotoDefinitionParams,
) -> Result<Option<GoToDefinitionResult>, LspError> {
    let url = params.text_document_position_params.text_document.uri;
    let position = params.text_document_position_params.position;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    match session.workspace.go_to_definition(GoToDefinitionParams {
        project_key,
        path,
        position: get_cursor_position(session, doc, position)?,
        generation: doc.generation,
    }) {
        Ok(result) => Ok(Some(result)),
        Err(WorkspaceError::DatabaseConnectionError(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The declarations of [`pull_definition`], placed in the document at `url`.
pub(crate) fn definition(
    session: &Session,
    doc: &Document,
    url: Uri,
    result: Option<GoToDefinitionResult>,
) -> Option<ls_types::GotoDefinitionResponse> {
    let encoding = session.position_encoding();
    // A declaration that can't be placed is left out rather than failing the whole response.
    let locations: Vec<_> = result?
        .into_iter()
        .filter_map(|range| {
            let range = to_lsp::range(&doc.line_index, range, encoding)
                .inspect_err(|error| tracing::warn!("Skipping a definition: {error}"))
                .ok()?;
            Some(ls_types::Location::new(url.clone(), range))
        })
        .collect();
    (!locations.is_empty()).then_some(ls_types::GotoDefinitionResponse::Array(locations))
}
