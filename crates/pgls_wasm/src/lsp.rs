//! LSP JSON-RPC message handler for WASM.
//!
//! This module provides a synchronous LSP message handler that can process
//! JSON-RPC messages and return responses. It's designed to work with
//! `monaco-languageclient` via web workers.
//!
//! # Architecture
//!
//! ```text
//! Monaco Editor ←→ LanguageClient ←→ BrowserMessageReader/Writer ←→ Web Worker ←→ WASM
//! ```
//!
//! The `handle_message` function returns an array of JSON-RPC messages (response + notifications).
//! The web worker JavaScript iterates over this array and sends each message separately
//! via `postMessage`, which is what `BrowserMessageReader` expects.

use std::collections::HashMap;
use std::str::FromStr;

use lsp_types::*;
use pgls_configuration::PartialConfiguration;
use pgls_configuration::removed::RemovedSetting;
use pgls_line_index::{LineIndex, PositionEncoding, WideEncoding, WideLineCol, changed_range};
use pgls_text_size::TextSize;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{WasmError, Workspace};

/// JSON-RPC request/notification structure
#[derive(Debug, Deserialize)]
struct JsonRpcMessage {
    #[allow(dead_code, reason = "required by JSON-RPC; its value isn't checked")]
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    params: Option<Value>,
}

/// JSON-RPC response structure
#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    /// A successful response with `result`, or an internal error if `result` doesn't serialize.
    fn success(id: Value, result: impl Serialize) -> Self {
        match serde_json::to_value(result) {
            Ok(result) => Self {
                jsonrpc: "2.0".into(),
                id,
                result: Some(result),
                error: None,
            },
            Err(e) => Self::error(id, -32603, &format!("Internal error: {e}")),
        }
    }

    fn error(id: Value, code: i32, message: &str) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// JSON-RPC error structure
#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

/// JSON-RPC notification structure (server → client)
#[derive(Debug, Serialize)]
struct JsonRpcNotification {
    jsonrpc: String,
    method: String,
    params: Value,
}

impl JsonRpcNotification {
    /// A notification with `params`, or `None` if `params` doesn't serialize.
    fn new(method: &str, params: impl Serialize) -> Option<Self> {
        Some(Self {
            jsonrpc: "2.0".into(),
            method: method.into(),
            params: serde_json::to_value(params).ok()?,
        })
    }
}

/// Document state stored in the handler
struct DocumentState {
    content: String,
    line_index: LineIndex,
    version: i32,
}

impl DocumentState {
    fn new(content: String, version: i32) -> Self {
        Self {
            line_index: LineIndex::new(&content),
            content,
            version,
        }
    }
}

/// LSP handler for WASM.
///
/// This handler processes LSP JSON-RPC messages synchronously and returns
/// an array of response/notification messages. It manages its own workspace
/// internally.
///
/// Use the `pgls/setSchema` notification to set the database schema:
/// ```json
/// {"jsonrpc":"2.0","method":"pgls/setSchema","params":{"schema":"..."}}
/// ```
///
/// The configuration, in the shape of `postgres-language-server.jsonc`, comes as the
/// `initializationOptions` of `initialize`, or as the `settings` of
/// `workspace/didChangeConfiguration`, which replaces it:
/// ```json
/// {"jsonrpc":"2.0","method":"workspace/didChangeConfiguration","params":{"settings":{"migrations":{"tool":"dbmate"}}}}
/// ```
pub struct LspHandler {
    workspace: Workspace,
    documents: HashMap<String, DocumentState>,
    initialized: bool,
    /// Whether the client accepts edits that name the document version.
    versioned_edits: bool,
}

impl Default for LspHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl LspHandler {
    /// Create a new LSP handler with its own workspace.
    pub fn new() -> Self {
        Self {
            workspace: Workspace::new(),
            documents: HashMap::new(),
            initialized: false,
            versioned_edits: false,
        }
    }

    /// Handle an incoming LSP JSON-RPC message.
    ///
    /// Returns a JSON array of outgoing messages (response + notifications).
    /// For requests (with id), the array contains the response.
    /// For notifications (without id), the array may contain triggered notifications
    /// like `textDocument/publishDiagnostics`.
    pub fn handle_message(&mut self, message: &str) -> String {
        let mut outgoing: Vec<Value> = vec![];

        let req: JsonRpcMessage = match serde_json::from_str(message) {
            Ok(r) => r,
            Err(e) => {
                let error_response =
                    JsonRpcResponse::error(Value::Null, -32700, &format!("Parse error: {e}"));
                outgoing.extend(serde_json::to_value(error_response).ok());
                return Self::to_json(&outgoing);
            }
        };

        if let Some(id) = req.id {
            // Request → Response
            let response = self.handle_request(&req.method, req.params, id);
            outgoing.extend(serde_json::to_value(response).ok());
        } else {
            // Notification → may trigger notifications back
            let notifications = self.handle_notification(&req.method, req.params);
            for n in notifications {
                outgoing.extend(serde_json::to_value(n).ok());
            }
        }

        Self::to_json(&outgoing)
    }

    /// The JSON array of the outgoing messages. A `Value` always serializes, but if it didn't,
    /// the client gets no messages rather than a string that isn't JSON.
    fn to_json(outgoing: &[Value]) -> String {
        serde_json::to_string(outgoing).unwrap_or_else(|_| "[]".into())
    }

    fn handle_request(
        &mut self,
        method: &str,
        params: Option<Value>,
        id: Value,
    ) -> JsonRpcResponse {
        match method {
            "initialize" => self.initialize(params, id),
            "shutdown" => self.shutdown(id),
            "textDocument/completion" => self.completion(params, id),
            "textDocument/hover" => self.hover(params, id),
            "textDocument/definition" => self.definition(params, id),
            "textDocument/references" => self.references(params, id),
            "textDocument/codeAction" => self.code_action(params, id),
            _ => JsonRpcResponse::error(id, -32601, &format!("Method not found: {method}")),
        }
    }

    fn handle_notification(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Vec<JsonRpcNotification> {
        match method {
            "initialized" => {
                self.initialized = true;
                vec![]
            }
            "textDocument/didOpen" => self.did_open(params),
            "textDocument/didChange" => self.did_change(params),
            "textDocument/didClose" => self.did_close(params),
            "workspace/didChangeConfiguration" => self.did_change_configuration(params),
            "pgls/setSchema" => self.set_schema_notification(params),
            "pgls/clearSchema" => self.clear_schema_notification(),
            _ => vec![],
        }
    }

    // -------------------------------------------------------------------------
    // Request handlers
    // -------------------------------------------------------------------------

    fn initialize(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params =
            params.and_then(|params| serde_json::from_value::<InitializeParams>(params).ok());
        if let Some(options) = params
            .as_ref()
            .and_then(|params| params.initialization_options.clone())
            .filter(|options| !options.is_null())
            && let Err(e) = self.configure(options)
        {
            return JsonRpcResponse::error(id, -32602, &e.to_string());
        }
        self.versioned_edits = params
            .and_then(|params| params.capabilities.workspace)
            .and_then(|workspace| workspace.workspace_edit)
            .and_then(|workspace_edit| workspace_edit.document_changes)
            == Some(true);
        let capabilities = InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![".".to_string(), " ".to_string()]),
                    ..Default::default()
                }),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "pgls-wasm".into(),
                version: Some(pgls_env::VERSION.into()),
            }),
        };

        JsonRpcResponse::success(id, capabilities)
    }

    fn shutdown(&self, id: Value) -> JsonRpcResponse {
        JsonRpcResponse::success(id, Value::Null)
    }

    fn completion(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params: CompletionParams = match params.and_then(|p| serde_json::from_value(p).ok()) {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(id, -32602, "Invalid params for completion");
            }
        };

        let uri = params.text_document_position.text_document.uri.to_string();
        let position = params.text_document_position.position;

        let line_index = match self.documents.get(&uri) {
            Some(doc) => &doc.line_index,
            None => {
                return JsonRpcResponse::error(id, -32002, &format!("Document not found: {uri}"));
            }
        };

        let offset = position_to_offset(line_index, position);
        let completions = self
            .workspace
            .completions(&uri, offset as u32)
            .map(|completions| completions.into_iter().collect::<Vec<_>>())
            .unwrap_or_default();

        let items: Vec<CompletionItem> = completions
            .into_iter()
            .filter_map(|item| Self::completion_item(line_index, item))
            .collect();

        JsonRpcResponse::success(
            id,
            CompletionList {
                is_incomplete: items.len() == pgls_completions::LIMIT,
                items,
            },
        )
    }

    /// The item as the native language server sends it, or `None` if its edit can't be placed:
    /// without the edit, the client would insert the label at the cursor.
    fn completion_item(
        line_index: &LineIndex,
        item: pgls_completions::CompletionItem,
    ) -> Option<CompletionItem> {
        use pgls_completions::CompletionItemKind as Kind;
        let insert_text_format = if item.completion_text.as_ref().is_some_and(|c| c.is_snippet) {
            InsertTextFormat::SNIPPET
        } else {
            InsertTextFormat::PLAIN_TEXT
        };
        let text_edit = match item.completion_text {
            Some(text) => Some(CompletionTextEdit::Edit(TextEdit {
                range: Range {
                    start: offset_to_position(line_index, text.range.start().into())?,
                    end: offset_to_position(line_index, text.range.end().into())?,
                },
                new_text: text.text,
            })),
            None => None,
        };
        let detail = item.detail.unwrap_or_else(|| item.kind.to_string());
        Some(CompletionItem {
            label: item.label,
            label_details: Some(CompletionItemLabelDetails {
                description: Some(item.description),
                detail: Some(format!(" {detail}")),
            }),
            kind: Some(match item.kind {
                Kind::Function => CompletionItemKind::FUNCTION,
                Kind::Table | Kind::Schema => CompletionItemKind::CLASS,
                Kind::Column => CompletionItemKind::FIELD,
                Kind::Parameter | Kind::Variable => CompletionItemKind::VARIABLE,
                Kind::Policy | Kind::Role => CompletionItemKind::CONSTANT,
                Kind::Keyword => CompletionItemKind::KEYWORD,
                Kind::Type => CompletionItemKind::STRUCT,
            }),
            preselect: Some(item.preselected),
            sort_text: Some(item.sort_text),
            insert_text_format: Some(insert_text_format),
            text_edit,
            ..Default::default()
        })
    }

    fn hover(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params: HoverParams = match params.and_then(|p| serde_json::from_value(p).ok()) {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(id, -32602, "Invalid params for hover");
            }
        };

        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .to_string();
        let position = params.text_document_position_params.position;

        let line_index = match self.documents.get(&uri) {
            Some(doc) => &doc.line_index,
            None => {
                return JsonRpcResponse::error(id, -32002, &format!("Document not found: {uri}"));
            }
        };

        let offset = position_to_offset(line_index, position);
        let hover_text = self.workspace.hover(&uri, offset as u32).ok().flatten();

        let hover = hover_text.map(|text| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: text,
            }),
            range: None,
        });

        JsonRpcResponse::success(id, hover)
    }

    fn definition(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params: GotoDefinitionParams = match params.and_then(|p| serde_json::from_value(p).ok())
        {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(id, -32602, "Invalid params for definition");
            }
        };

        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some(doc) = self.documents.get(uri.as_str()) else {
            return JsonRpcResponse::error(
                id,
                -32002,
                &format!("Document not found: {}", uri.as_str()),
            );
        };

        let offset = position_to_offset(&doc.line_index, position);
        let ranges = self
            .workspace
            .definition(uri.as_str(), offset as u32)
            .unwrap_or_default();
        let locations = Self::locations(&doc.line_index, &uri, ranges);

        JsonRpcResponse::success(
            id,
            (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations)),
        )
    }

    fn references(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params: ReferenceParams = match params.and_then(|p| serde_json::from_value(p).ok()) {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(id, -32602, "Invalid params for references");
            }
        };

        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        let Some(doc) = self.documents.get(uri.as_str()) else {
            return JsonRpcResponse::error(
                id,
                -32002,
                &format!("Document not found: {}", uri.as_str()),
            );
        };

        let offset = position_to_offset(&doc.line_index, position);
        let ranges = self
            .workspace
            .references(
                uri.as_str(),
                offset as u32,
                params.context.include_declaration,
            )
            .unwrap_or_default();
        let locations = Self::locations(&doc.line_index, &uri, ranges);

        JsonRpcResponse::success(id, (!locations.is_empty()).then_some(locations))
    }

    /// The locations of `ranges` in the document at `uri`, leaving out a range that can't be
    /// placed.
    fn locations(
        line_index: &LineIndex,
        uri: &Uri,
        ranges: Vec<pgls_text_size::TextRange>,
    ) -> Vec<Location> {
        ranges
            .into_iter()
            .filter_map(|range| {
                Some(Location::new(
                    uri.clone(),
                    Range {
                        start: offset_to_position(line_index, range.start().into())?,
                        end: offset_to_position(line_index, range.end().into())?,
                    },
                ))
            })
            .collect()
    }

    /// The fixes and suppressions of the lint diagnostics at the start of the range, like the
    /// native language server, and the action that applies all safe fixes when `context.only`
    /// asks for `source.fixAll.pgls`. There are no commands, since there is no database.
    fn code_action(&mut self, params: Option<Value>, id: Value) -> JsonRpcResponse {
        let params: CodeActionParams = match params.and_then(|p| serde_json::from_value(p).ok()) {
            Some(p) => p,
            None => {
                return JsonRpcResponse::error(id, -32602, "Invalid params for codeAction");
            }
        };

        let uri = params.text_document.uri.to_string();
        let Some(doc) = self.documents.get(&uri) else {
            return JsonRpcResponse::error(id, -32002, &format!("Document not found: {uri}"));
        };

        let requested = params
            .context
            .only
            .as_deref()
            .filter(|kinds| !kinds.is_empty());
        let mut actions = Vec::new();
        let only_fix_all =
            requested.is_some_and(|kinds| kinds.iter().all(|kind| covers(kind, FIX_ALL_KIND)));
        if !only_fix_all {
            let offset = position_to_offset(&doc.line_index, params.range.start);
            let workspace_actions = self
                .workspace
                .code_actions(&uri, offset as u32)
                .unwrap_or_default();
            for action in workspace_actions {
                let pgls_workspace::features::code_actions::CodeActionKind::Edit(edit) =
                    action.kind
                else {
                    continue;
                };
                // An edit with a position outside the document drops the whole action:
                // applying only some of its edits would leave the SQL half changed.
                let Some(edits) = edit
                    .edits
                    .iter()
                    .map(|text_edit| {
                        Some(TextEdit {
                            range: Range {
                                start: offset_to_position(
                                    &doc.line_index,
                                    usize::from(text_edit.range.start()),
                                )?,
                                end: offset_to_position(
                                    &doc.line_index,
                                    usize::from(text_edit.range.end()),
                                )?,
                            },
                            new_text: text_edit.new_text.clone(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let diagnostics: Vec<Diagnostic> = params
                    .context
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| {
                        edit.rule.as_ref().is_some_and(|rule| {
                            diagnostic.code == Some(NumberOrString::String(rule.clone()))
                        })
                    })
                    .cloned()
                    .collect();
                let is_fix = edit.rule.is_some()
                    && !edit.category.matches(
                        pgls_workspace::features::code_actions::SUPPRESSION_ACTION_CATEGORY,
                    );
                actions.push(CodeAction {
                    title: action.title,
                    kind: Some(CodeActionKind::from(edit.category.to_str().into_owned())),
                    diagnostics: (!diagnostics.is_empty()).then_some(diagnostics),
                    edit: Some(self.workspace_edit(&params.text_document.uri, doc.version, edits)),
                    is_preferred: (is_fix
                        && edit.applicability == pgls_analyse::Applicability::Always)
                        .then_some(true),
                    ..Default::default()
                });
            }
        }

        let wants_fix_all =
            requested.is_some_and(|kinds| kinds.iter().any(|kind| covers(kind, FIX_ALL_KIND)));
        if wants_fix_all
            && let Ok(fixed) = self.workspace.fix_file(&uri, false)
            && fixed.code != doc.content
            && let Some(edit) = fix_all_edit(&doc.content, &doc.line_index, &fixed.code)
        {
            actions.push(CodeAction {
                title: "Apply all safe fixes".into(),
                kind: Some(CodeActionKind::from(FIX_ALL_KIND)),
                edit: Some(self.workspace_edit(&params.text_document.uri, doc.version, vec![edit])),
                ..Default::default()
            });
        }

        JsonRpcResponse::success(id, actions)
    }

    /// An edit of the document, with its version if the client accepts versioned edits.
    fn workspace_edit(&self, uri: &Uri, version: i32, edits: Vec<TextEdit>) -> WorkspaceEdit {
        if self.versioned_edits {
            WorkspaceEdit {
                document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: uri.clone(),
                        version: Some(version),
                    },
                    edits: edits.into_iter().map(OneOf::Left).collect(),
                }])),
                ..Default::default()
            }
        } else {
            WorkspaceEdit {
                changes: Some(HashMap::from([(uri.clone(), edits)])),
                ..Default::default()
            }
        }
    }

    // -------------------------------------------------------------------------
    // Notification handlers
    // -------------------------------------------------------------------------

    fn did_open(&mut self, params: Option<Value>) -> Vec<JsonRpcNotification> {
        let params: DidOpenTextDocumentParams =
            match params.and_then(|p| serde_json::from_value(p).ok()) {
                Some(p) => p,
                None => return vec![],
            };

        let uri = params.text_document.uri.to_string();
        let content = params.text_document.text;
        let version = params.text_document.version;

        self.documents
            .insert(uri.clone(), DocumentState::new(content.clone(), version));
        self.workspace.insert_file(&uri, &content);

        self.publish_diagnostics(&uri)
    }

    fn did_change(&mut self, params: Option<Value>) -> Vec<JsonRpcNotification> {
        let params: DidChangeTextDocumentParams =
            match params.and_then(|p| serde_json::from_value(p).ok()) {
                Some(p) => p,
                None => return vec![],
            };

        let uri = params.text_document.uri.to_string();
        let version = params.text_document.version;

        // We only support full sync, so take the last change
        let content = match params.content_changes.into_iter().last() {
            Some(change) => change.text,
            None => return vec![],
        };

        self.documents
            .insert(uri.clone(), DocumentState::new(content.clone(), version));
        self.workspace.insert_file(&uri, &content);

        self.publish_diagnostics(&uri)
    }

    fn did_close(&mut self, params: Option<Value>) -> Vec<JsonRpcNotification> {
        let params: DidCloseTextDocumentParams =
            match params.and_then(|p| serde_json::from_value(p).ok()) {
                Some(p) => p,
                None => return vec![],
            };

        let uri = params.text_document.uri.to_string();
        self.documents.remove(&uri);
        self.workspace.remove_file(&uri);

        // Send empty diagnostics to clear them
        JsonRpcNotification::new(
            "textDocument/publishDiagnostics",
            PublishDiagnosticsParams {
                uri: params.text_document.uri,
                diagnostics: vec![],
                version: None,
            },
        )
        .into_iter()
        .collect()
    }

    fn set_schema_notification(&mut self, params: Option<Value>) -> Vec<JsonRpcNotification> {
        #[derive(Deserialize)]
        struct SetSchemaParams {
            schema: String,
        }

        let params: SetSchemaParams = match params.and_then(|p| serde_json::from_value(p).ok()) {
            Some(p) => p,
            None => return vec![],
        };

        if let Err(e) = self.workspace.set_schema(&params.schema) {
            // Log error but don't fail
            eprintln!("Failed to set schema: {e}");
        }

        self.publish_all_diagnostics()
    }

    /// Replaces the configuration with `settings`, like the native language server, and
    /// re-publishes the diagnostics. An invalid configuration is reported and ignored.
    fn did_change_configuration(&mut self, params: Option<Value>) -> Vec<JsonRpcNotification> {
        let Some(settings) = params
            .and_then(|params| serde_json::from_value::<DidChangeConfigurationParams>(params).ok())
            .map(|params| params.settings)
            .filter(|settings| !settings.is_null())
        else {
            return vec![];
        };

        if let Err(e) = self.configure(settings) {
            return JsonRpcNotification::new(
                "window/showMessage",
                ShowMessageParams {
                    typ: MessageType::WARNING,
                    message: e.to_string(),
                },
            )
            .into_iter()
            .collect();
        }

        self.publish_all_diagnostics()
    }

    fn clear_schema_notification(&mut self) -> Vec<JsonRpcNotification> {
        self.workspace.clear_schema();
        self.publish_all_diagnostics()
    }

    // -------------------------------------------------------------------------
    // Helper methods
    // -------------------------------------------------------------------------

    /// Replaces the configuration with `configuration`, in the shape of
    /// `postgres-language-server.jsonc`.
    fn configure(&mut self, configuration: Value) -> Result<(), WasmError> {
        let configuration = PartialConfiguration::deserialize(&configuration).map_err(|e| {
            WasmError::InvalidConfiguration(RemovedSetting::error_message(&configuration, &e))
        })?;
        self.workspace.set_configuration(configuration)
    }

    /// The diagnostics of all open documents.
    fn publish_all_diagnostics(&self) -> Vec<JsonRpcNotification> {
        self.documents
            .keys()
            .flat_map(|uri| self.publish_diagnostics(uri))
            .collect()
    }

    fn publish_diagnostics(&self, uri: &str) -> Vec<JsonRpcNotification> {
        let line_index = match self.documents.get(uri) {
            Some(doc) => &doc.line_index,
            None => return vec![],
        };

        let diagnostics = self.workspace.lint(uri).unwrap_or_default();
        // A diagnostic with a position outside the document is skipped, not moved to the start.
        let lsp_diagnostics: Vec<Diagnostic> = diagnostics
            .into_iter()
            .filter_map(|d| {
                Some(Diagnostic {
                    range: Range {
                        start: offset_to_position(line_index, d.start as usize)?,
                        end: offset_to_position(line_index, d.end as usize)?,
                    },
                    severity: Some(match d.severity.as_str() {
                        "error" => DiagnosticSeverity::ERROR,
                        "warning" => DiagnosticSeverity::WARNING,
                        "hint" => DiagnosticSeverity::HINT,
                        _ => DiagnosticSeverity::INFORMATION,
                    }),
                    message: d.message,
                    code: (!d.category.is_empty()).then_some(NumberOrString::String(d.category)),
                    source: Some("pgls".into()),
                    ..Default::default()
                })
            })
            .collect();

        // The document was stored under the string of a parsed `Uri`, so it parses again.
        let Ok(uri) = Uri::from_str(uri) else {
            return vec![];
        };
        JsonRpcNotification::new(
            "textDocument/publishDiagnostics",
            PublishDiagnosticsParams {
                uri,
                diagnostics: lsp_diagnostics,
                version: None,
            },
        )
        .into_iter()
        .collect()
    }
}

/// The kind of the action that applies all safe fixes, like in the native language server.
const FIX_ALL_KIND: &str = "source.fixAll.pgls";

/// Whether the requested code action kind includes `kind`, e.g. `source` includes
/// `source.fixAll.pgls`.
fn covers(requested: &CodeActionKind, kind: &str) -> bool {
    let requested = requested.as_str();
    kind == requested
        || kind
            .strip_prefix(requested)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// The edit that turns `old` into `new`, replacing only what changed, so that the editor keeps
/// the cursor and the folds. `None` if `old` is too large for a `TextSize`, or if the changed
/// range has no position in `old_index`.
fn fix_all_edit(old: &str, old_index: &LineIndex, new: &str) -> Option<TextEdit> {
    let (range, new_text) = changed_range(old, new)?;
    Some(TextEdit {
        range: Range {
            start: offset_to_position(old_index, range.start().into())?,
            end: offset_to_position(old_index, range.end().into())?,
        },
        new_text: new_text.to_string(),
    })
}

// =============================================================================
// Position conversion utilities
// =============================================================================

/// Convert LSP Position (line:character in UTF-16) to byte offset.
fn position_to_offset(line_index: &LineIndex, pos: Position) -> usize {
    let position = WideLineCol {
        line: pos.line,
        col: pos.character,
    };
    line_index
        .offset_at(position, PositionEncoding::Wide(WideEncoding::Utf16))
        .into()
}

/// Convert byte offset to LSP Position (line:character in UTF-16). An offset past the end of the
/// text is the end. `None` if the offset or the column doesn't fit in a `u32`, instead of a
/// position at the start of the document.
fn offset_to_position(line_index: &LineIndex, offset: usize) -> Option<Position> {
    let offset = TextSize::try_from(offset).ok()?;
    let position = line_index.position(offset, PositionEncoding::Wide(WideEncoding::Utf16))?;
    Some(Position::new(position.line, position.col))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn test_handler() -> LspHandler {
        LspHandler::new()
    }

    #[test]
    fn test_initialize() {
        let mut handler = test_handler();
        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        );
        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["result"]["capabilities"].is_object());
        assert!(
            msgs[0]["result"]["serverInfo"]["name"]
                .as_str()
                .unwrap()
                .contains("pgls")
        );
    }

    #[test]
    fn test_did_open_returns_diagnostics() {
        let mut handler = test_handler();

        // Initialize first
        handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        );
        handler.handle_message(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);

        // Open a document with valid SQL
        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{
                    "uri":"file:///test.sql",
                    "languageId":"sql",
                    "version":1,
                    "text":"SELECT 1;"
                }
            }}"#,
        );

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0]["method"].as_str().unwrap(),
            "textDocument/publishDiagnostics"
        );
        // Valid SQL should have no diagnostics
        assert!(
            msgs[0]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_did_open_with_invalid_sql() {
        let mut handler = test_handler();

        handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        );
        handler.handle_message(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);

        // Open a document with invalid SQL
        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{
                    "uri":"file:///test.sql",
                    "languageId":"sql",
                    "version":1,
                    "text":"SELEC 1;"
                }
            }}"#,
        );

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0]["method"].as_str().unwrap(),
            "textDocument/publishDiagnostics"
        );
        // Invalid SQL should have diagnostics
        assert!(
            !msgs[0]["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    /// Findings that need the schema would otherwise stay on screen.
    #[test]
    fn clearing_the_schema_publishes_the_diagnostics_again() {
        let mut handler = test_handler();
        handler.handle_message(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{
                "uri":"file:///test.sql","languageId":"sql","version":1,"text":"select 1;"}}}"#,
        );
        let response =
            handler.handle_message(r#"{"jsonrpc":"2.0","method":"pgls/clearSchema","params":{}}"#);
        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["method"], "textDocument/publishDiagnostics");
        assert_eq!(msgs[0]["params"]["uri"], "file:///test.sql");
    }

    #[test]
    fn requests_for_unknown_documents_name_them() {
        let mut handler = test_handler();
        for (method, context) in [
            ("completion", r#"{"triggerKind":1}"#),
            ("hover", "null"),
            ("definition", "null"),
            ("references", r#"{"includeDeclaration":true}"#),
        ] {
            let response = handler.handle_message(&format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"textDocument/{method}","params":{{
                    "textDocument":{{"uri":"file:///missing.sql"}},
                    "position":{{"line":0,"character":0}},
                    "context":{context}
                }}}}"#
            ));
            let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
            assert_eq!(
                msgs[0]["error"]["message"], "Document not found: file:///missing.sql",
                "{method}"
            );
        }
    }

    #[test]
    fn test_completion() {
        let mut handler = test_handler();

        handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        );
        handler.handle_message(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);
        handler.handle_message(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{
                    "uri":"file:///test.sql",
                    "languageId":"sql",
                    "version":1,
                    "text":"SELECT "
                }
            }}"#,
        );

        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/completion","params":{
                "textDocument":{"uri":"file:///test.sql"},
                "position":{"line":0,"character":7}
            }}"#,
        );

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["result"]["items"].is_array());
    }

    /// The label of a table that needs quotes or its schema isn't the text to insert.
    #[test]
    fn completion_items_carry_the_text_to_insert() {
        use pgls_text_size::TextRange;

        let line_index = LineIndex::new("select *\nfrom my");
        let item = |range| pgls_completions::CompletionItem {
            label: "MyTable".into(),
            description: "auth".into(),
            preselected: true,
            kind: pgls_completions::CompletionItemKind::Table,
            sort_text: "02".into(),
            detail: None,
            completion_text: Some(pgls_completions::CompletionText {
                text: "auth.\"MyTable\"".into(),
                range,
                is_snippet: false,
            }),
        };

        let range = TextRange::new(14.into(), 16.into());
        let sent = LspHandler::completion_item(&line_index, item(range)).unwrap();
        assert_eq!(
            serde_json::to_value(sent).unwrap(),
            serde_json::json!({
                "label": "MyTable",
                "labelDetails": {"description": "auth", "detail": " Table"},
                "kind": 7,
                "preselect": true,
                "sortText": "02",
                "insertTextFormat": 1,
                "textEdit": {
                    "range": {
                        "start": {"line": 1, "character": 5},
                        "end": {"line": 1, "character": 7},
                    },
                    "newText": "auth.\"MyTable\"",
                },
            })
        );
    }

    #[test]
    fn test_hover() {
        let mut handler = test_handler();

        handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        );
        handler.handle_message(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);
        handler.handle_message(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{
                    "uri":"file:///test.sql",
                    "languageId":"sql",
                    "version":1,
                    "text":"SELECT * FROM users;"
                }
            }}"#,
        );

        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","id":2,"method":"textDocument/hover","params":{
                "textDocument":{"uri":"file:///test.sql"},
                "position":{"line":0,"character":14}
            }}"#,
        );

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        // Without schema, hover returns null
        assert!(msgs[0]["result"].is_null());
    }

    fn open(handler: &mut LspHandler, capabilities: &str, text: &str) {
        handler.handle_message(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"capabilities":{capabilities}}}}}"#
        ));
        handler.handle_message(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#);
        handler.handle_message(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": "file:///test.sql",
                        "languageId": "sql",
                        "version": 3,
                        "text": text,
                    }
                }
            })
            .to_string(),
        );
    }

    fn code_actions(handler: &mut LspHandler, only: Option<&[&str]>) -> Vec<CodeAction> {
        code_actions_at(handler, Position::new(0, 2), only)
    }

    fn code_actions_at(
        handler: &mut LspHandler,
        position: Position,
        only: Option<&[&str]>,
    ) -> Vec<CodeAction> {
        let response = handler.handle_message(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "textDocument/codeAction",
                "params": {
                    "textDocument": { "uri": "file:///test.sql" },
                    "range": { "start": position, "end": position },
                    "context": { "diagnostics": [], "only": only }
                }
            })
            .to_string(),
        );
        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        serde_json::from_value(msgs[0]["result"].clone()).unwrap()
    }

    #[test]
    fn test_code_actions_fix_and_suppress() {
        let mut handler = test_handler();
        open(&mut handler, "{}", "refresh materialized view user_stats;");

        let actions = code_actions(&mut handler, None);
        let titles: Vec<_> = actions.iter().map(|action| action.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Add CONCURRENTLY",
                "Suppress rule requireConcurrentRefreshMatview for this statement"
            ]
        );
        // The fix is unsafe, since it needs a unique index on the view.
        assert_eq!(actions[0].is_preferred, None);
        let edits = &actions[0].edit.as_ref().unwrap().changes.as_ref().unwrap()
            [&Uri::from_str("file:///test.sql").unwrap()];
        assert_eq!(edits[0].new_text.to_lowercase(), " concurrently");
        assert_eq!(edits[0].range.start, Position::new(0, 25));
    }

    #[test]
    fn test_code_actions_in_crlf_file() {
        let mut handler = test_handler();
        open(
            &mut handler,
            "{}",
            "select 1;\r\nselect 2;\r\nrefresh materialized view user_stats;\r\n",
        );

        let actions = code_actions_at(&mut handler, Position::new(2, 0), None);
        assert_eq!(actions[0].title, "Add CONCURRENTLY", "{actions:#?}");
        let edits = &actions[0].edit.as_ref().unwrap().changes.as_ref().unwrap()
            [&Uri::from_str("file:///test.sql").unwrap()];
        assert_eq!(edits[0].range.start, Position::new(2, 25));
    }

    #[test]
    fn test_code_actions_use_versioned_edits() {
        let mut handler = test_handler();
        open(
            &mut handler,
            r#"{"workspace":{"workspaceEdit":{"documentChanges":true}}}"#,
            "refresh materialized view user_stats;",
        );

        let actions = code_actions(&mut handler, None);
        let Some(DocumentChanges::Edits(changes)) = actions[0]
            .edit
            .as_ref()
            .and_then(|edit| edit.document_changes.as_ref())
        else {
            panic!("expected versioned edits: {actions:#?}");
        };
        assert_eq!(changes[0].text_document.version, Some(3));
    }

    #[test]
    fn test_fix_all_leaves_an_ignored_document_alone() {
        let mut handler = test_handler();
        handler
            .workspace
            .configure(r#"{"files":{"include":["other.sql"]}}"#)
            .unwrap();
        open(&mut handler, "{}", "reindex index my_index;");

        let actions = code_actions(&mut handler, Some(&["source.fixAll.pgls"]));
        assert!(actions.is_empty(), "{actions:#?}");
    }

    #[test]
    fn test_fix_all_code_action() {
        let mut handler = test_handler();
        let text = "reindex index my_index;";
        open(&mut handler, "{}", text);

        // Only the fix-all action is computed for `source.fixAll.pgls`. It applies what `fix_file`
        // applies with the safe fixes, and is left out if that changes nothing.
        let actions = code_actions(&mut handler, Some(&["source.fixAll.pgls"]));
        let fixed = handler
            .workspace
            .fix_file("file:///test.sql", false)
            .unwrap()
            .code;
        if fixed == text {
            assert!(actions.is_empty(), "{actions:#?}");
        } else {
            assert_eq!(actions.len(), 1, "{actions:#?}");
            assert_eq!(
                actions[0].kind,
                Some(CodeActionKind::from("source.fixAll.pgls"))
            );
            let edit = &actions[0].edit.as_ref().unwrap().changes.as_ref().unwrap()
                [&Uri::from_str("file:///test.sql").unwrap()][0];
            let index = LineIndex::new(text);
            let mut applied = text.to_string();
            applied.replace_range(
                position_to_offset(&index, edit.range.start)
                    ..position_to_offset(&index, edit.range.end),
                &edit.new_text,
            );
            assert_eq!(applied, fixed);
        }

        // The quick fixes come without the fix-all action.
        let actions = code_actions(&mut handler, Some(&["quickfix"]));
        assert!(
            actions
                .iter()
                .all(|action| action.title != "Apply all safe fixes"),
            "{actions:#?}"
        );
    }

    const DBMATE_MIGRATION: &str = "-- migrate:up transaction:false\nreindex index my_index;\n";

    /// Applies the edit of the fix-all action to `text`.
    fn apply_fix_all(text: &str, actions: &[CodeAction]) -> String {
        assert_eq!(actions.len(), 1, "{actions:#?}");
        let edit = &actions[0].edit.as_ref().unwrap().changes.as_ref().unwrap()
            [&Uri::from_str("file:///test.sql").unwrap()][0];
        let line_index = LineIndex::new(text);
        let mut applied = text.to_string();
        applied.replace_range(
            position_to_offset(&line_index, edit.range.start)
                ..position_to_offset(&line_index, edit.range.end),
            &edit.new_text,
        );
        applied.to_lowercase()
    }

    #[test]
    fn test_initialization_options_configure_the_workspace() {
        let mut handler = test_handler();
        handler.handle_message(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "capabilities": {},
                    "initializationOptions": { "migrations": { "tool": "dbmate" } }
                }
            })
            .to_string(),
        );
        handler.handle_message(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": "file:///test.sql",
                        "languageId": "sql",
                        "version": 1,
                        "text": DBMATE_MIGRATION,
                    }
                }
            })
            .to_string(),
        );

        // With section markers, the migration surely runs outside a transaction, so the fix is
        // safe: preferred, and applied by fix-all.
        let actions = code_actions_at(&mut handler, Position::new(1, 2), None);
        assert_eq!(actions[0].title, "Add CONCURRENTLY", "{actions:#?}");
        assert_eq!(actions[0].is_preferred, Some(true));
        let actions = code_actions(&mut handler, Some(&["source.fixAll"]));
        assert_eq!(
            apply_fix_all(DBMATE_MIGRATION, &actions),
            "-- migrate:up transaction:false\nreindex index concurrently my_index;\n"
        );
    }

    #[test]
    fn test_invalid_initialization_options() {
        let mut handler = test_handler();
        let response = handler.handle_message(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{},"initializationOptions":{"unknown":true}}}"#,
        );
        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs[0]["error"]["code"], -32602, "{msgs:?}");
    }

    #[test]
    fn test_did_change_configuration() {
        let mut handler = test_handler();
        open(&mut handler, "{}", DBMATE_MIGRATION);
        let change_configuration = |handler: &mut LspHandler, settings: Value| -> Vec<Value> {
            let response = handler.handle_message(
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "workspace/didChangeConfiguration",
                    "params": { "settings": settings }
                })
                .to_string(),
            );
            serde_json::from_str(&response).unwrap()
        };

        // Without section markers, the fix is unsafe.
        assert!(code_actions(&mut handler, Some(&["source.fixAll"])).is_empty());

        let msgs = change_configuration(
            &mut handler,
            serde_json::json!({ "migrations": { "tool": "dbmate" } }),
        );
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0]["method"], "textDocument/publishDiagnostics");
        assert_eq!(msgs[0]["params"]["uri"], "file:///test.sql");
        let actions = code_actions(&mut handler, Some(&["source.fixAll"]));
        assert_eq!(
            apply_fix_all(DBMATE_MIGRATION, &actions),
            "-- migrate:up transaction:false\nreindex index concurrently my_index;\n"
        );

        // An invalid configuration is reported and keeps the previous one.
        let msgs = change_configuration(
            &mut handler,
            serde_json::json!({ "migrations": { "tool": "flyway" } }),
        );
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0]["method"], "window/showMessage");
        assert_eq!(
            code_actions(&mut handler, Some(&["source.fixAll"])).len(),
            1
        );

        // The settings replace the configuration.
        change_configuration(&mut handler, serde_json::json!({}));
        assert!(code_actions(&mut handler, Some(&["source.fixAll"])).is_empty());
    }

    #[test]
    fn test_fix_file_applies_unsafe_fixes() {
        let mut workspace = Workspace::new();
        workspace.insert_file("/test.sql", "refresh materialized view user_stats;");
        assert_eq!(
            workspace
                .fix_file("/test.sql", true)
                .unwrap()
                .code
                .to_lowercase(),
            "refresh materialized view concurrently user_stats;"
        );
        assert_eq!(
            workspace.fix_file("/test.sql", false).unwrap().code,
            "refresh materialized view user_stats;"
        );
    }

    #[test]
    fn test_shutdown() {
        let mut handler = test_handler();

        let response =
            handler.handle_message(r#"{"jsonrpc":"2.0","id":1,"method":"shutdown","params":{}}"#);

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["result"].is_null());
        assert!(msgs[0]["error"].is_null());
    }

    #[test]
    fn test_unknown_method() {
        let mut handler = test_handler();

        let response = handler
            .handle_message(r#"{"jsonrpc":"2.0","id":1,"method":"unknown/method","params":{}}"#);

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["error"].is_object());
        assert_eq!(msgs[0]["error"]["code"].as_i64().unwrap(), -32601);
    }

    #[test]
    fn test_parse_error() {
        let mut handler = test_handler();

        let response = handler.handle_message("not valid json");

        let msgs: Vec<Value> = serde_json::from_str(&response).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0]["error"].is_object());
        assert_eq!(msgs[0]["error"]["code"].as_i64().unwrap(), -32700);
    }

    #[test]
    fn test_position_conversion_utf16() {
        // Test with multi-byte characters
        let index = LineIndex::new("SELECT '日本語';");

        // The string has: SELECT ' (8 bytes) + 日本語 (9 bytes) + '; (2 bytes) = 19 bytes
        // In UTF-16: SELECT ' (8 units) + 日本語 (3 units) + '; (2 units) = 13 units

        // Position at the end of '日本語'
        // Byte offset of ';' is 17
        let pos = offset_to_position(&index, 17).unwrap();
        assert_eq!(pos.line, 0);
        assert_eq!(pos.character, 11); // 8 + 3 = 11 UTF-16 units
        assert_eq!(position_to_offset(&index, pos), 17);
    }

    #[test]
    fn test_position_conversion_lf() {
        let index = LineIndex::new("select 1;\nselect 2;\n");

        // Past the end of a line is the end of that line, past the last line the end of the file.
        assert_eq!(position_to_offset(&index, Position::new(0, 100)), 9);
        assert_eq!(position_to_offset(&index, Position::new(2, 0)), 20);
        assert_eq!(position_to_offset(&index, Position::new(5, 3)), 20);

        assert_eq!(offset_to_position(&index, 9), Some(Position::new(0, 9)));
        assert_eq!(offset_to_position(&index, 10), Some(Position::new(1, 0)));
        assert_eq!(offset_to_position(&index, 20), Some(Position::new(2, 0)));
    }

    #[test]
    fn test_position_conversion_crlf() {
        let index = LineIndex::new("select 1;\r\nselect '日本語';\r\nselect 3;");

        // "select 1;\r\n" is 11 bytes, "select '日本語';\r\n" 21 bytes.
        assert_eq!(position_to_offset(&index, Position::new(1, 0)), 11);
        assert_eq!(position_to_offset(&index, Position::new(1, 11)), 28);
        assert_eq!(position_to_offset(&index, Position::new(2, 7)), 39);
        assert_eq!(offset_to_position(&index, 39), Some(Position::new(2, 7)));
        assert_eq!(offset_to_position(&index, 28), Some(Position::new(1, 11)));

        // The `\r` is part of the line break, not of the line.
        assert_eq!(position_to_offset(&index, Position::new(0, 100)), 9);
        assert_eq!(offset_to_position(&index, 9), Some(Position::new(0, 9)));
        assert_eq!(offset_to_position(&index, 10), Some(Position::new(0, 9)));
        assert_eq!(offset_to_position(&index, 11), Some(Position::new(1, 0)));
    }

    #[test]
    fn test_position_conversion_surrogate_pairs() {
        // '😀' is 4 bytes in UTF-8 and a surrogate pair, 2 units, in UTF-16.
        let index = LineIndex::new("select '😀😀';\r\nselect 2;");

        assert_eq!(offset_to_position(&index, 12), Some(Position::new(0, 10)));
        assert_eq!(position_to_offset(&index, Position::new(0, 10)), 12);
        assert_eq!(offset_to_position(&index, 16), Some(Position::new(0, 12)));
        assert_eq!(position_to_offset(&index, Position::new(0, 14)), 18);
        assert_eq!(position_to_offset(&index, Position::new(1, 7)), 27);

        // A position inside a surrogate pair is the start of the character.
        assert_eq!(position_to_offset(&index, Position::new(0, 9)), 8);
    }

    #[test]
    fn test_position_conversion_lone_cr() {
        // A lone `\r` ends a line, as in the LSP and the native language server.
        let index = LineIndex::new("select '\r';\nselect 2;");

        assert_eq!(offset_to_position(&index, 8), Some(Position::new(0, 8)));
        assert_eq!(position_to_offset(&index, Position::new(0, 100)), 8);
        assert_eq!(offset_to_position(&index, 9), Some(Position::new(1, 0)));
        assert_eq!(position_to_offset(&index, Position::new(1, 100)), 11);
        assert_eq!(offset_to_position(&index, 12), Some(Position::new(2, 0)));
        assert_eq!(position_to_offset(&index, Position::new(2, 0)), 12);
    }

    #[test]
    fn test_fix_all_edit_keeps_crlf_whole() {
        for (old, new) in [
            ("select 1;\r\nselect 2;", "select 1;\nselect 2;"),
            ("select 1;\nselect 2;", "select 1;\r\nselect 2;"),
            ("select 1;\r\n", "select 1;\r\r\n"),
            ("select 1;\r\nselect 2;", "select 1;\r\n\r\nselect 2;"),
        ] {
            let index = LineIndex::new(old);
            let edit = fix_all_edit(old, &index, new).unwrap();
            let mut applied = old.to_string();
            applied.replace_range(
                position_to_offset(&index, edit.range.start)
                    ..position_to_offset(&index, edit.range.end),
                &edit.new_text,
            );
            assert_eq!(applied, new, "{edit:?}");
        }
    }
}
