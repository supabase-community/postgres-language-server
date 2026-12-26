use crate::{
    adapters::{self, get_cursor_position},
    diagnostics::LspError,
    documents::Document,
    session::Session,
};
use anyhow::Result;
use pgls_workspace::{
    WorkspaceError,
    catalog_wait::{self, BRIEF_WAIT_MAX},
    features::completions::{CompletionsResult, GetCompletionsParams},
};
use tower_lsp_server::ls_types::{
    self, CompletionItem, CompletionItemLabelDetails, InsertTextFormat, TextEdit,
};
use tracing::warn;

/// The completions at the position of `params`, `None` if the database can't be reached. If its
/// catalog takes long to load, they are only those that don't need it.
#[tracing::instrument(level = "debug", skip(session, doc))]
pub(crate) fn pull_completions(
    session: &Session,
    doc: &Document,
    params: ls_types::CompletionParams,
) -> Result<Option<CompletionsResult>, LspError> {
    let url = params.text_document_position.text_document.uri;
    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);

    let position = get_cursor_position(session, doc, params.text_document_position.position)?;

    // Nothing asks the client to request them again, so an answer without the catalog would stay
    // until the next keystroke.
    let completions = catalog_wait::waiting_briefly(
        BRIEF_WAIT_MAX,
        || {
            session.workspace.get_completions(GetCompletionsParams {
                project_key,
                path: path.clone(),
                position,
                generation: doc.generation,
            })
        },
        |result| result.as_ref().is_ok_and(|result| result.provisional),
        || session.load_catalog(&url),
    );
    match completions {
        Ok(result) => Ok(Some(result)),
        Err(WorkspaceError::DatabaseConnectionError(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The items of [`pull_completions`], with their edits placed in the document.
pub(crate) fn get_completions(
    session: &Session,
    doc: &Document,
    result: Option<CompletionsResult>,
) -> ls_types::CompletionResponse {
    let Some(completion_result) = result else {
        // The list is empty only because the DB is unreachable.
        // Mark it incomplete so the client re-requests on the next
        // keystroke and picks up real completions once the connection recovers.
        return ls_types::CompletionResponse::List(ls_types::CompletionList {
            is_incomplete: true,
            items: vec![],
        });
    };
    let encoding = session.position_encoding();
    // The client asks again on the next keystroke rather than filtering these.
    let provisional = completion_result.provisional;

    let items: Vec<CompletionItem> = completion_result
        .into_iter()
        .filter_map(|i| {
            let insert_text_format = if i.completion_text.as_ref().is_some_and(|c| c.is_snippet) {
                InsertTextFormat::SNIPPET
            } else {
                InsertTextFormat::PLAIN_TEXT
            };
            let text_edit = match i.completion_text {
                Some(c) => match adapters::to_lsp::range(&doc.line_index, c.range, encoding) {
                    Ok(range) => Some(ls_types::CompletionTextEdit::Edit(TextEdit {
                        new_text: c.text,
                        range,
                    })),
                    // Without its edit, the client would insert the label at the cursor instead
                    // of replacing the range the item is for.
                    Err(err) => {
                        warn!("Skipping completion item {:?}: {err}", i.label);
                        return None;
                    }
                },
                None => None,
            };
            Some(CompletionItem {
                label: i.label,
                label_details: Some(CompletionItemLabelDetails {
                    description: Some(i.description),
                    detail: i
                        .detail
                        .map(|s| format!(" {s}"))
                        .or(Some(format!(" {}", i.kind))),
                }),
                preselect: Some(i.preselected),
                sort_text: Some(i.sort_text),
                insert_text_format: Some(insert_text_format),
                text_edit,
                kind: Some(to_lsp_types_completion_item_kind(i.kind)),
                ..CompletionItem::default()
            })
        })
        .collect();

    ls_types::CompletionResponse::List(ls_types::CompletionList {
        is_incomplete: provisional || items.len() == pgls_completions::LIMIT,
        items,
    })
}

fn to_lsp_types_completion_item_kind(
    pg_comp_kind: pgls_completions::CompletionItemKind,
) -> ls_types::CompletionItemKind {
    match pg_comp_kind {
        pgls_completions::CompletionItemKind::Function => ls_types::CompletionItemKind::FUNCTION,
        pgls_completions::CompletionItemKind::Table => ls_types::CompletionItemKind::CLASS,
        pgls_completions::CompletionItemKind::Column => ls_types::CompletionItemKind::FIELD,
        pgls_completions::CompletionItemKind::Parameter => ls_types::CompletionItemKind::VARIABLE,
        pgls_completions::CompletionItemKind::Variable => ls_types::CompletionItemKind::VARIABLE,
        pgls_completions::CompletionItemKind::Schema => ls_types::CompletionItemKind::CLASS,
        pgls_completions::CompletionItemKind::Policy => ls_types::CompletionItemKind::CONSTANT,
        pgls_completions::CompletionItemKind::Role => ls_types::CompletionItemKind::CONSTANT,
        pgls_completions::CompletionItemKind::Keyword => ls_types::CompletionItemKind::KEYWORD,
        pgls_completions::CompletionItemKind::Type => ls_types::CompletionItemKind::STRUCT,
    }
}
