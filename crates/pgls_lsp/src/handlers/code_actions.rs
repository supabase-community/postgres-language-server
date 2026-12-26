use std::collections::HashMap;

use crate::{
    adapters::{get_cursor_position, to_lsp},
    documents::Document,
    session::{Session, SessionHandle},
    session_state::Event,
};
use anyhow::{Result, anyhow};
use pgls_analyse::Applicability;
use pgls_line_index::{LineIndex, PositionEncoding, changed_range};
use tower_lsp_server::jsonrpc;
use tower_lsp_server::ls_types::{
    self, CodeAction, CodeActionDisabled, CodeActionOrCommand, Command, ExecuteCommandParams,
    MessageType, WorkspaceEdit,
};

use pgls_workspace::catalog_wait::{self, BRIEF_WAIT_MAX};
use pgls_workspace::features::code_actions::{
    CodeActionKind, CodeActionsParams, CodeActionsResult, CommandActionCategory,
    ExecuteStatementParams, FixFileMode, FixFileParams, SUPPRESSION_ACTION_CATEGORY,
};
use pgls_workspace::workspace::{GetFileContentParams, InvalidateSnapshotParams, SnapshotScope};
use std::sync::Arc;

/// What [`get_actions`] reads from the workspace for a request.
pub(crate) struct PulledActions {
    params: ls_types::CodeActionParams,
    /// The text of the document and the text with all safe fixes applied, if the fix-all action
    /// was requested and a fix applies.
    fixed: Option<(String, String)>,
    /// The actions at the cursor, `None` if only the fix-all action was requested.
    actions: Option<CodeActionsResult>,
}

/// The kinds of actions that a request asks for, `None` for all.
fn requested_kinds(params: &ls_types::CodeActionParams) -> Option<&[ls_types::CodeActionKind]> {
    params
        .context
        .only
        .as_deref()
        .filter(|kinds| !kinds.is_empty())
}

#[tracing::instrument(level = "debug", skip(session, doc))]
pub(crate) fn pull_actions(
    session: &Session,
    doc: &Document,
    params: ls_types::CodeActionParams,
) -> Result<PulledActions> {
    let path = session.file_path(&params.text_document.uri)?;
    let project_key = session.project_key(&path);

    // On save, editors only ask for the fix-all action, which doesn't need the other actions.
    let requested = requested_kinds(&params);
    let fixed = requested
        .is_some_and(|kinds| kinds.iter().any(|kind| covers(kind, FIX_ALL_KIND)))
        .then(|| fixed_file(session, doc, path.clone()))
        .transpose()?
        .flatten();
    let actions =
        if requested.is_some_and(|kinds| kinds.iter().all(|kind| covers(kind, FIX_ALL_KIND))) {
            None
        } else {
            let cursor_position = get_cursor_position(session, doc, params.range.start)?;
            // Nothing asks the client to request them again once the catalog is there.
            let pulled = catalog_wait::waiting_briefly(
                BRIEF_WAIT_MAX,
                || {
                    session.workspace.pull_code_actions(CodeActionsParams {
                        project_key,
                        path: path.clone(),
                        cursor_position,
                        only: vec![],
                        skip: vec![],
                        generation: doc.generation,
                    })
                },
                |result| result.as_ref().is_ok_and(|pulled| pulled.provisional),
                || session.load_catalog(&params.text_document.uri),
            );
            Some(pulled?)
        };
    Ok(PulledActions {
        params,
        fixed,
        actions,
    })
}

/// The actions of [`pull_actions`], with their edits placed in the document.
pub(crate) fn get_actions(
    session: &Session,
    doc: &Document,
    pulled: PulledActions,
) -> Result<ls_types::CodeActionResponse> {
    let PulledActions {
        params,
        fixed,
        actions,
    } = pulled;
    let url = &params.text_document.uri;
    let requested = requested_kinds(&params);
    let fix_all = fixed
        .map(|(content, fixed)| fix_all_action(session, doc, url, &content, &fixed))
        .transpose()?
        .flatten();
    let Some(workspace_actions) = actions else {
        return Ok(fix_all
            .into_iter()
            .map(CodeActionOrCommand::CodeAction)
            .collect());
    };

    let actions: Vec<CodeAction> = workspace_actions
        .actions
        .into_iter()
        .filter_map(|action| match action.kind {
            CodeActionKind::Command(command) => {
                let command_id: String = command_id(&command.category);
                let title = action.title;

                match command.category {
                    CommandActionCategory::ExecuteStatement(stmt_id) => Some(CodeAction {
                        title: title.clone(),
                        kind: Some(ls_types::CodeActionKind::EMPTY),
                        command: Some({
                            Command {
                                title: title.clone(),
                                command: command_id,
                                arguments: Some(vec![
                                    serde_json::to_value(&stmt_id).ok()?,
                                    serde_json::to_value(url).ok()?,
                                ]),
                            }
                        }),
                        disabled: action
                            .disabled_reason
                            .map(|reason| CodeActionDisabled { reason }),
                        ..Default::default()
                    }),
                    CommandActionCategory::InvalidateSnapshot => Some(CodeAction {
                        title: title.clone(),
                        kind: Some(ls_types::CodeActionKind::EMPTY),
                        command: Some({
                            Command {
                                title: title.clone(),
                                command: command_id,
                                arguments: None,
                            }
                        }),
                        disabled: action
                            .disabled_reason
                            .map(|reason| CodeActionDisabled { reason }),
                        ..Default::default()
                    }),
                }
            }

            CodeActionKind::Edit(edit) => {
                let line_index = &doc.line_index;
                let edits = edit
                    .edits
                    .iter()
                    .map(|text_edit| {
                        Some(ls_types::TextEdit {
                            range: to_lsp::range(
                                line_index,
                                text_edit.range,
                                session.position_encoding(),
                            )
                            .ok()?,
                            new_text: text_edit.new_text.clone(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                let diagnostics: Vec<_> = params
                    .context
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| {
                        edit.rule.as_ref().is_some_and(|rule| {
                            diagnostic.code == Some(ls_types::NumberOrString::String(rule.clone()))
                        })
                    })
                    .cloned()
                    .collect();
                let is_fix =
                    edit.rule.is_some() && !edit.category.matches(SUPPRESSION_ACTION_CATEGORY);

                Some(CodeAction {
                    title: action.title,
                    kind: Some(ls_types::CodeActionKind::from(
                        edit.category.to_str().into_owned(),
                    )),
                    diagnostics: (!diagnostics.is_empty()).then_some(diagnostics),
                    edit: Some(workspace_edit(session, doc, url, edits)),
                    is_preferred: (is_fix && edit.applicability == Applicability::Always)
                        .then_some(true),
                    disabled: action
                        .disabled_reason
                        .map(|reason| CodeActionDisabled { reason }),
                    ..Default::default()
                })
            }

            CodeActionKind::EditAndCommand(..) => None,
        })
        .collect();

    // Editors ask for some kinds only, e.g. the quick fixes for a diagnostic.
    Ok(actions
        .into_iter()
        .chain(fix_all)
        .filter(|action| is_requested(action.kind.as_ref(), requested))
        .map(CodeActionOrCommand::CodeAction)
        .collect())
}

/// Whether an action of `kind` is of one of the kinds in the request's `context.only`, see
/// [`covers`]. The empty kind requests every action.
fn is_requested(
    kind: Option<&ls_types::CodeActionKind>,
    requested: Option<&[ls_types::CodeActionKind]>,
) -> bool {
    let Some(requested) = requested else {
        return true;
    };
    let kind = kind.map_or("", |kind| kind.as_str());
    requested
        .iter()
        .any(|requested| requested.as_str().is_empty() || covers(requested, kind))
}

/// The kind of the action that applies all safe fixes, e.g. on save with
/// `"editor.codeActionsOnSave": { "source.fixAll.pgls": "explicit" }`.
const FIX_ALL_KIND: &str = "source.fixAll.pgls";

/// Whether the requested code action kind `requested` includes `kind`, e.g. `source` includes
/// `source.fixAll.pgls`.
fn covers(requested: &ls_types::CodeActionKind, kind: &str) -> bool {
    let requested = requested.as_str();
    kind == requested
        || kind
            .strip_prefix(requested)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// The text of the document and the text with all safe fixes applied, if a fix applies.
fn fixed_file(
    session: &Session,
    doc: &Document,
    path: pgls_fs::PgLSPath,
) -> Result<Option<(String, String)>> {
    let project_key = session.project_key(&path);
    let content = session.workspace.get_file_content(GetFileContentParams {
        project_key,
        path: path.clone(),
        generation: doc.generation,
    })?;
    let fixed = session.workspace.fix_file(FixFileParams {
        project_key,
        path,
        fix_file_mode: FixFileMode::SafeFixes,
        only: vec![],
        skip: vec![],
        generation: doc.generation,
    })?;
    if fixed.fixes_applied == 0 || fixed.code == content {
        return Ok(None);
    }
    Ok(Some((content, fixed.code)))
}

/// The action that turns `content`, the text of the document, into `fixed`.
fn fix_all_action(
    session: &Session,
    doc: &Document,
    url: &ls_types::Uri,
    content: &str,
    fixed: &str,
) -> Result<Option<CodeAction>> {
    let Some(edit) = fix_all_edit(content, &doc.line_index, fixed, session.position_encoding())?
    else {
        return Ok(None);
    };
    Ok(Some(CodeAction {
        title: "Apply all safe fixes".into(),
        kind: Some(ls_types::CodeActionKind::from(FIX_ALL_KIND)),
        edit: Some(workspace_edit(session, doc, url, vec![edit])),
        ..Default::default()
    }))
}

/// The edit that turns `old` into `new`, replacing only what changed, so that the editor keeps
/// the cursor and the folds. `None` if `old` is too large for a `TextSize`.
fn fix_all_edit(
    old: &str,
    old_index: &LineIndex,
    new: &str,
    encoding: PositionEncoding,
) -> Result<Option<ls_types::TextEdit>> {
    let Some((range, new_text)) = changed_range(old, new) else {
        return Ok(None);
    };
    Ok(Some(ls_types::TextEdit {
        range: to_lsp::range(old_index, range, encoding)?,
        new_text: new_text.to_string(),
    }))
}

/// An edit of the document at `url`. If the client supports it, the edit names the version of
/// the document it applies to, so that the client rejects it if the document changed since.
fn workspace_edit(
    session: &Session,
    doc: &Document,
    url: &ls_types::Uri,
    edits: Vec<ls_types::TextEdit>,
) -> WorkspaceEdit {
    let versioned = session
        .client_capabilities()
        .and_then(|capabilities| capabilities.workspace.as_ref())
        .and_then(|workspace| workspace.workspace_edit.as_ref())
        .and_then(|workspace_edit| workspace_edit.document_changes)
        == Some(true);
    if versioned {
        WorkspaceEdit {
            document_changes: Some(ls_types::DocumentChanges::Edits(vec![
                ls_types::TextDocumentEdit {
                    text_document: ls_types::OptionalVersionedTextDocumentIdentifier {
                        uri: url.clone(),
                        version: Some(doc.version),
                    },
                    edits: edits.into_iter().map(ls_types::OneOf::Left).collect(),
                },
            ])),
            ..Default::default()
        }
    } else {
        WorkspaceEdit {
            changes: Some(HashMap::from([(url.clone(), edits)])),
            ..Default::default()
        }
    }
}

pub(crate) fn command_id(command: &CommandActionCategory) -> String {
    match command {
        CommandActionCategory::ExecuteStatement(_) => "pgls.executeStatement".into(),
        CommandActionCategory::InvalidateSnapshot => "pgls.invalidateSnapshot".into(),
    }
}

/// The statement and the document that `pgls.executeStatement` gets from [`get_actions`].
fn execute_statement_arguments(
    arguments: &[serde_json::Value],
) -> Result<(pgls_workspace::workspace::StatementId, ls_types::Uri), jsonrpc::Error> {
    let invalid = |message: String| {
        jsonrpc::Error::invalid_params(format!(
            "Invalid arguments for pgls.executeStatement: {message}"
        ))
    };
    let [statement_id, uri] = arguments else {
        return Err(invalid(format!(
            "expected a statement and a document URI, got {} arguments",
            arguments.len()
        )));
    };
    let statement_id = serde_json::from_value(statement_id.clone())
        .map_err(|error| invalid(format!("the statement: {error}")))?;
    let uri = serde_json::from_value(uri.clone())
        .map_err(|error| invalid(format!("the document URI: {error}")))?;
    Ok((statement_id, uri))
}

#[tracing::instrument(level = "debug", skip(session), err)]
pub(crate) async fn execute_command(
    session: &SessionHandle,
    params: ExecuteCommandParams,
) -> anyhow::Result<Option<serde_json::Value>> {
    let command = params.command;

    match command.as_str() {
        "pgls.executeStatement" => {
            let (statement_id, doc_url) = execute_statement_arguments(&params.arguments)?;

            let path = session.file_path(&doc_url)?;
            let project_key = session.project_key(&path);

            let params = ExecuteStatementParams {
                project_key,
                statement_id,
                path,
            };
            // The statement runs on a blocking thread, so that the server keeps handling requests,
            // `$/cancelRequest` included. That drops this future, and the guard then cancels the
            // statement in the database.
            let guard = CancelStatementOnDrop(Some((Arc::clone(session), params.clone())));
            let workspace = session.workspace.clone();
            let result = session
                .spawn_blocking(move || workspace.execute_statement(params))
                .await??;
            guard.disarm();

            /*
             * Updating all diagnostics: the changes caused by the statement execution
             * might affect many files.
             */
            session.send(Event::Refresh.into()).await;

            let message_type = if result.error.is_some() {
                MessageType::ERROR
            } else {
                MessageType::INFO
            };
            session
                .client
                .show_message(message_type, &result.message)
                .await;

            // The rows go back to the client, so editor extensions can render them as a table.
            let mut value = serde_json::to_value(&result)?;
            // The workspace locates an error by its offset, the client by its line and character.
            if let Some(offset) = result.error.and_then(|error| error.position) {
                let position = session.snapshot(&doc_url).await.and_then(|doc| {
                    to_lsp::position(&doc.line_index, offset, session.position_encoding()).ok()
                });
                if let Some(error) = value
                    .get_mut("error")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    error.insert("position".into(), serde_json::to_value(position)?);
                }
            }
            Ok(Some(value))
        }
        "pgls.invalidateSnapshot" => {
            session
                .workspace
                .invalidate_snapshot(InvalidateSnapshotParams {
                    scope: SnapshotScope::All,
                })?;
            // Everything that depends on the schema is out of date.
            session.send(Event::Refresh.into()).await;

            session
                .client
                .show_message(MessageType::INFO, "Snapshot invalidated")
                .await;

            Ok(None)
        }
        // An editor extension from before 1.0 would otherwise get "Unknown command".
        "pgls.invalidateSchemaCache" => Err(anyhow!(
            "`pgls.invalidateSchemaCache` was renamed to `pgls.invalidateSnapshot` in 1.0. \
             Update the editor extension."
        )),
        any => Err(anyhow!(format!("Unknown command: {any}"))),
    }
}

/// Cancels the execution of a statement when dropped, unless disarmed.
struct CancelStatementOnDrop(Option<(SessionHandle, ExecuteStatementParams)>);

impl CancelStatementOnDrop {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelStatementOnDrop {
    fn drop(&mut self) {
        if let Some((session, params)) = self.0.take() {
            let workspace = session.workspace.clone();
            session.spawn_blocking(move || {
                if let Err(err) = workspace.cancel_statement_execution(params) {
                    tracing::warn!("Could not cancel the statement execution: {err}");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FIX_ALL_KIND, covers, fix_all_edit, is_requested};
    use crate::adapters::from_lsp;
    use pgls_line_index::{LineIndex, PositionEncoding, WideEncoding};
    use pgls_text_edit::RangeEdit;
    use tower_lsp_server::ls_types::CodeActionKind;

    #[test]
    fn requested_kinds_cover_their_children() {
        for kind in ["source", "source.fixAll", "source.fixAll.pgls"] {
            assert!(covers(&CodeActionKind::from(kind), FIX_ALL_KIND), "{kind}");
        }
        for kind in ["quickfix", "source.fix", "source.fixAll.other"] {
            assert!(!covers(&CodeActionKind::from(kind), FIX_ALL_KIND), "{kind}");
        }
    }

    #[test]
    fn requested_kinds_are_hierarchical() {
        let fix = CodeActionKind::from("quickfix.pgls.banDropTable".to_string());
        let requested = |only: &[&str]| {
            let only: Vec<_> = only
                .iter()
                .map(|kind| CodeActionKind::from(kind.to_string()))
                .collect();
            is_requested(Some(&fix), Some(&only))
        };
        assert!(is_requested(Some(&fix), None));
        assert!(requested(&["quickfix"]));
        assert!(requested(&["quickfix.pgls"]));
        assert!(requested(&["source", "quickfix.pgls.banDropTable"]));
        assert!(requested(&[""]));
        assert!(!requested(&["quick"]));
        assert!(!requested(&["source.fixAll"]));
        assert!(!is_requested(
            Some(&CodeActionKind::EMPTY),
            Some(&[CodeActionKind::QUICKFIX])
        ));
    }

    #[test]
    fn fix_all_edits_keep_crlf_whole() {
        let encoding = PositionEncoding::Wide(WideEncoding::Utf16);
        for (old, new) in [
            ("select 1;\r\nselect 2;", "select 1;\nselect 2;"),
            ("select 1;\nselect 2;", "select 1;\r\nselect 2;"),
            ("select 1;\r\n", "select 1;\r\r\n"),
            ("select 1;\r\nselect 2;", "select 1;\r\n\r\nselect 2;"),
            (
                "drop index ä_idx;\r\n",
                "drop index concurrently ä_idx;\r\n",
            ),
        ] {
            let index = LineIndex::new(old);
            let edit = fix_all_edit(old, &index, new, encoding).unwrap().unwrap();
            let range = from_lsp::text_range(&index, edit.range, encoding).unwrap();
            let mut applied = old.to_string();
            assert!(RangeEdit::new(range, edit.new_text.clone()).apply(&mut applied));
            assert_eq!(applied, new, "{edit:?}");
        }
    }
}
