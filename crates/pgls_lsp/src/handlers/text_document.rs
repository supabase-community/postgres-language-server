use crate::{documents::Document, session::SessionHandle, utils::apply_document_changes};
use anyhow::Result;
use pgls_workspace::{
    features::diagnostics::DatabaseChecks,
    workspace::{ChangeFileParams, CloseFileParams, GetFileContentParams, OpenFileParams},
};
use tower_lsp_server::ls_types;
use tracing::{error, field};

/// Handler for `textDocument/didOpen` LSP notification
#[tracing::instrument(level = "debug", skip(session), err)]
pub(crate) async fn did_open(
    session: &SessionHandle,
    params: ls_types::DidOpenTextDocumentParams,
) -> Result<()> {
    let url = params.text_document.uri;
    let version = params.text_document.version;
    let content = params.text_document.text;

    let path = session.file_path(&url)?;
    let project_key = session.project_key(&path);
    let doc = Document::new(version, &content);

    {
        let _write = session.write_document().await;
        session.workspace.open_file(OpenFileParams {
            project_key,
            path,
            version,
            content,
        })?;
        session.insert_document(url.clone(), doc);
    }

    if let Err(err) = session.update_diagnostics(url, DatabaseChecks::Run).await {
        error!("Failed to update diagnostics: {}", err);
    }

    Ok(())
}

/// Handler for `textDocument/didChange` LSP notification
///
/// Document content is updated synchronously so other LSP features (hover,
/// completion) see the latest text immediately. The expensive diagnostic
/// analysis is scheduled via [`SessionHandle::schedule_diagnostics`], which
/// debounces rapid-fire changes so that only one analysis run fires at the
/// end of a burst rather than one per keystroke.
#[tracing::instrument(level = "debug", skip_all, fields(url = field::display(params.text_document.uri.as_str()), version = params.text_document.version), err)]
pub(crate) async fn did_change(
    session: &SessionHandle,
    params: ls_types::DidChangeTextDocumentParams,
) -> Result<()> {
    let url = params.text_document.uri;
    let version = params.text_document.version;

    let pgls_path = session.file_path(&url)?;
    let project_key = session.project_key(&pgls_path);

    let write = session.write_document().await;
    let old_text = session.workspace.get_file_content(GetFileContentParams {
        project_key,
        path: pgls_path.clone(),
    })?;
    tracing::trace!("old document: {:?}", old_text);
    tracing::trace!("content changes: {:?}", params.content_changes);

    let text = apply_document_changes(
        session.position_encoding(),
        old_text,
        params.content_changes,
    );

    tracing::trace!("new document: {:?}", text);

    session.insert_document(url.clone(), Document::new(version, &text));

    session.workspace.change_file(ChangeFileParams {
        project_key,
        path: pgls_path,
        version,
        content: text,
    })?;
    drop(write);

    // Schedule debounced diagnostics instead of running immediately.
    // This prevents a keystroke burst from queuing one analysis per change.
    // The checks against the database wait for the next save.
    session.schedule_diagnostics(url, DatabaseChecks::Reuse);

    Ok(())
}

/// Handler for `textDocument/didSave` LSP notification
///
/// Checks the document against the database, which a change doesn't, see
/// [`SessionHandle::schedule_diagnostics`].
#[tracing::instrument(level = "debug", skip_all, fields(url = field::display(params.text_document.uri.as_str())))]
pub(crate) fn did_save(session: &SessionHandle, params: ls_types::DidSaveTextDocumentParams) {
    session.schedule_diagnostics(params.text_document.uri, DatabaseChecks::Run);
}

/// Handler for `textDocument/didClose` LSP notification
#[tracing::instrument(level = "debug", skip(session), err)]
pub(crate) async fn did_close(
    session: &SessionHandle,
    params: ls_types::DidCloseTextDocumentParams,
) -> Result<()> {
    let url = params.text_document.uri;
    let pgls_path = session.file_path(&url)?;

    // Cancel any pending debounced diagnostic task before removing the document
    // so that no stale diagnostics are published after the file is closed.
    session.cancel_pending_diagnostics(&url);

    let closed = {
        let _write = session.write_document().await;
        session.workspace.close_file(CloseFileParams {
            project_key: session.project_key(&pgls_path),
            path: pgls_path,
        })?;
        session.forget_document(&url)
    };

    if let Some(closed) = closed {
        session.clear_closed_document(url, closed).await;
    }

    Ok(())
}
