use pgls_workspace::{
    WorkspaceError,
    features::references::{FindReferencesParams, FindReferencesResult},
};
use tower_lsp_server::ls_types::{self, Uri};

use crate::{
    adapters::{get_cursor_position, to_lsp},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};

/// The uses of the name at the position of `params`, `None` if the database can't be reached.
#[tracing::instrument(level = "debug", skip(session, doc), err)]
pub(crate) fn pull_references(
    session: &Session,
    doc: &Document,
    params: ls_types::ReferenceParams,
) -> Result<Option<FindReferencesResult>, LspError> {
    let url = params.text_document_position.text_document.uri;
    let position = params.text_document_position.position;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    match session.workspace.find_references(FindReferencesParams {
        project_key,
        path,
        position: get_cursor_position(session, doc, position)?,
        include_declaration: params.context.include_declaration,
        generation: doc.generation,
    }) {
        Ok(result) => Ok(Some(result)),
        Err(WorkspaceError::DatabaseConnectionError(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The uses of [`pull_references`], placed in the document at `url`.
pub(crate) fn references(
    session: &Session,
    doc: &Document,
    url: Uri,
    result: Option<FindReferencesResult>,
) -> Option<Vec<ls_types::Location>> {
    let encoding = session.position_encoding();
    // A use that can't be placed is left out rather than failing the whole response.
    let locations: Vec<_> = result?
        .into_iter()
        .filter_map(|range| {
            let range = to_lsp::range(&doc.line_index, range, encoding)
                .inspect_err(|error| tracing::warn!("Skipping a reference: {error}"))
                .ok()?;
            Some(ls_types::Location::new(url.clone(), range))
        })
        .collect();
    (!locations.is_empty()).then_some(locations)
}
