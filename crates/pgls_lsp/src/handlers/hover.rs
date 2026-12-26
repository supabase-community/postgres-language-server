use pgls_workspace::{
    WorkspaceError,
    catalog_wait::{self, BRIEF_WAIT_MAX},
    features::on_hover::OnHoverParams,
};
use tower_lsp_server::ls_types::{self, MarkedString, MarkupContent};

use crate::{
    adapters::get_cursor_position, diagnostics::LspError, documents::Document, session::Session,
};

/// Below a hover whose schema is from before a change, while the new one loads.
const OUTDATED_NOTE: &str = "_The schema changed and is loading again. This may be out of date._";

#[tracing::instrument(level = "debug", skip(session, doc))]
pub(crate) fn on_hover(
    session: &Session,
    doc: &Document,
    params: ls_types::HoverParams,
) -> Result<Option<ls_types::HoverContents>, LspError> {
    let url = params.text_document_position_params.text_document.uri;
    let position = params.text_document_position_params.position;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    let position = get_cursor_position(session, doc, position)?;
    // The client asks once and shows what it gets.
    let hovered = catalog_wait::waiting_briefly(
        BRIEF_WAIT_MAX,
        || {
            session.workspace.on_hover(OnHoverParams {
                project_key,
                path: path.clone(),
                position,
                generation: doc.generation,
            })
        },
        |result| match result {
            Ok(result) => result.provisional,
            Err(WorkspaceError::DatabaseConnectionError(error)) => error.is_loading(),
            Err(_) => false,
        },
        || session.load_catalog(&url),
    );
    match hovered {
        Ok(result) => {
            tracing::trace!("Found hover items: {:#?}", result);

            let provisional = result.provisional;
            let mut hover_items: Vec<MarkedString> = result
                .into_iter()
                .map(MarkedString::from_markdown)
                .collect();

            if provisional && !hover_items.is_empty() {
                hover_items.push(MarkedString::from_markdown(OUTDATED_NOTE.to_string()));
            }
            if hover_items.is_empty() {
                Ok(None)
            } else {
                Ok(Some(ls_types::HoverContents::Array(hover_items)))
            }
        }

        Err(e) => match e {
            // Hover loads the schema of the database, which fails either because the database
            // can't be reached or because one of its queries fails, e.g. for a missing permission.
            WorkspaceError::DatabaseConnectionError(error) => {
                let value = if error.is_loading() {
                    error.message().to_string()
                } else if error.is_connection_failure() {
                    format!("Cannot connect to the database: {}", error.message())
                } else {
                    format!("Cannot load the database schema: {}", error.message())
                };
                Ok(Some(ls_types::HoverContents::Markup(MarkupContent {
                    kind: ls_types::MarkupKind::PlainText,
                    value,
                })))
            }
            // `run_document_request` logs it.
            _ => Err(e.into()),
        },
    }
}
