use crate::capabilities::server_capabilities;
use crate::documents::Document;
use crate::handlers;
use crate::session::{CoreMessage, DebounceDurations, Session, SessionHandle, SessionKey};
use crate::session_state::Event;
use crate::utils::{into_lsp_error, panic_to_lsp_error};
use futures::FutureExt;
use futures::future::{self, BoxFuture, ready};
use parking_lot::Mutex;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_fs::{FileSystem, OsFileSystem};
use pgls_workspace::{DynRef, Workspace, WorkspaceError, workspace};
use rustc_hash::FxHashMap;
use std::panic::RefUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tower_lsp_server::jsonrpc::{self, Request, Result as LspResult};
use tower_lsp_server::{ClientSocket, ls_types::*};
use tower_lsp_server::{LanguageServer, LspService, Server};
use tower_service::Service;
use tracing::{Instrument, error, info};

pub struct LSPServer {
    session: SessionHandle,
    /// Map of all sessions connected to the same [ServerFactory] as this [LSPServer].
    sessions: Sessions,
    /// If this is true the server will broadcast a shutdown signal once the
    /// last client disconnected
    stop_on_disconnect: bool,
    /// This shared flag is set to true once at least one session has been
    /// initialized on this server instance
    is_initialized: Arc<AtomicBool>,
    /// See [ServerFactory::try_create].
    is_closing: Arc<AtomicBool>,
}

impl RefUnwindSafe for LSPServer {}

impl LSPServer {
    /// Runs a request on the state of a document after the messages the client sent before, on
    /// the blocking thread pool, so that it doesn't hold up the runtime that applies the edits.
    ///
    /// `request` reads the workspace with the document's generation, so the workspace reads
    /// exactly the text that the document's line index is of, and converts what it read with
    /// that index. If the session changed or closed the document since, the workspace answers
    /// `DocumentChanged` instead, and the request fails with `ContentModified`, which tells the
    /// client to ask again. That is a race with the client's edits, not an error, so it is logged
    /// at debug level; `into_lsp_error` logs the other errors at error level.
    ///
    /// When the client cancels the request, tower-lsp drops this future, which tells `request` to
    /// stop through [`pgls_workspace::cancellation`].
    async fn run_document_request<T: Send + 'static>(
        &self,
        uri: &Uri,
        request: impl FnOnce(&Session, &Document) -> Result<T, crate::diagnostics::LspError>
        + Send
        + 'static,
    ) -> LspResult<T> {
        /// Cancels the handler when the request is dropped, whether it finished or not.
        struct CancelOnDrop(Arc<AtomicBool>);

        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let Some(doc) = self.session.snapshot(uri).await else {
            return Err(into_lsp_error(WorkspaceError::not_found()));
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(Arc::clone(&cancelled));
        self.spawn_handler(move |session| {
            pgls_workspace::cancellation::with_cancellation(cancelled, || request(session, &doc))
        })
        .await?
        .map_err(|err| {
            if err.is_document_changed() {
                tracing::debug!("{} changed while a request ran on it", uri.as_str());
                jsonrpc::Error::content_modified()
            } else {
                into_lsp_error(err)
            }
        })
    }

    /// Runs `work` on the blocking thread pool, in the span of the request. A panic fails the
    /// request.
    async fn spawn_handler<R: Send + 'static>(
        &self,
        work: impl FnOnce(&Session) -> R + Send + 'static,
    ) -> LspResult<R> {
        let session = Arc::clone(&self.session);
        let span = tracing::Span::current();
        self.session
            .spawn_blocking(move || {
                let _guard = span.entered();
                work(&session)
            })
            .await
            .map_err(|err| match err.try_into_panic() {
                Ok(err) => panic_to_lsp_error(err),
                Err(err) => into_lsp_error(err),
            })
    }

    /// What the server is still doing, which a test waits for.
    #[cfg(feature = "testing")]
    pub(crate) fn activity(&self) -> &crate::Activity {
        &self.session.activity
    }

    fn new(
        session: SessionHandle,
        sessions: Sessions,
        stop_on_disconnect: bool,
        is_initialized: Arc<AtomicBool>,
        is_closing: Arc<AtomicBool>,
    ) -> Self {
        Self {
            session,
            sessions,
            stop_on_disconnect,
            is_initialized,
            is_closing,
        }
    }
}

impl LanguageServer for LSPServer {
    #[allow(
        deprecated,
        reason = "reads `root_uri` of clients that send no workspace folders"
    )]
    #[tracing::instrument(
        level = "info",
        skip_all,
        fields(
            root_uri = params.root_uri.as_ref().map(|uri| display(uri.as_str())),
            capabilities = debug(&params.capabilities),
            client_info = params.client_info.as_ref().map(debug),
            workspace_folders = params.workspace_folders.as_ref().map(debug),
        )
    )]
    async fn initialize(&self, params: InitializeParams) -> LspResult<InitializeResult> {
        info!("Starting Language Server...");
        self.is_initialized.store(true, Ordering::Relaxed);

        // The tree-sitter queries of completions compile on their first use, which made the
        // first completion take about 170 ms longer. Compile them on a blocking thread instead,
        // without waiting for it: a completion before they're done waits for them as before.
        tokio::task::spawn_blocking(|| {
            if !pgls_treesitter::compile_queries() {
                error!("a tree-sitter query of completions doesn't compile");
            }
        });

        let server_capabilities = server_capabilities(&params.capabilities);

        self.session.initialize(
            params.capabilities,
            params.root_uri,
            params.workspace_folders,
        );

        //
        let init = InitializeResult {
            capabilities: server_capabilities,
            server_info: Some(ServerInfo {
                name: String::from(env!("CARGO_PKG_NAME")),
                version: Some(pgls_env::VERSION.to_string()),
            }),
            offset_encoding: None,
        };

        Ok(init)
    }

    #[tracing::instrument(level = "info", skip_all)]
    async fn initialized(&self, params: InitializedParams) {
        let _handled = self.session.activity.notification();
        let _ = params;

        info!("Attempting to load the configuration",);

        self.session.reload_workspace_settings().await;

        let msg = format!("Server initialized with PID: {}", std::process::id());
        self.session
            .client
            .log_message(MessageType::INFO, msg)
            .await;

        self.session.setup_capabilities().await;

        // Diagnostics are disabled by default, so update them after fetching workspace config
        self.session.send(Event::Refresh.into());
    }

    #[tracing::instrument(level = "info", skip_all)]
    async fn shutdown(&self) -> LspResult<()> {
        Ok(())
    }

    #[tracing::instrument(level = "info", skip_all)]
    async fn did_change_configuration(&self, params: DidChangeConfigurationParams) {
        let _handled = self.session.activity.notification();
        handlers::configuration::did_change_configuration(&self.session, params).await;
        self.session.setup_capabilities().await;
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let _handled = self.session.activity.notification();
        self.session.set_client_watches_files();
        let is_configuration_change =
            params
                .changes
                .iter()
                .any(|change| match change.uri.to_file_path() {
                    Some(file_path) => self.session.is_configuration_change(&file_path),
                    None => {
                        error!(
                            "The URI {:?} could not be parsed as a filesystem path",
                            change.uri
                        );
                        false
                    }
                });
        if is_configuration_change {
            self.session.schedule_configuration_reload();
        }
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let _handled = self.session.activity.notification();
        let TextDocumentItem {
            uri, version, text, ..
        } = params.text_document;
        let event = Event::DidOpen {
            uri: uri.clone(),
            version,
            text,
        };
        self.session.handle(event.into(), &uri).await;
        self.session.check_configuration_files(&uri);
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let _handled = self.session.activity.notification();
        let uri = params.text_document.uri;
        let message = CoreMessage::Change {
            uri: uri.clone(),
            version: params.text_document.version,
            changes: params.content_changes,
        };
        self.session.handle(message, &uri).await;
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let _handled = self.session.activity.notification();
        let uri = params.text_document.uri;
        let event = Event::DidSave { uri: uri.clone() };
        self.session.handle(event.into(), &uri).await;
        self.session.check_configuration_files(&uri);
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let _handled = self.session.activity.notification();
        let uri = params.text_document.uri;
        let event = Event::DidClose { uri: uri.clone() };
        self.session.handle(event.into(), &uri).await;
    }

    async fn did_change_workspace_folders(&self, params: DidChangeWorkspaceFoldersParams) {
        let _handled = self.session.activity.notification();
        let paths = |folders: &[WorkspaceFolder]| -> Vec<PathBuf> {
            folders
                .iter()
                .filter_map(|folder| {
                    let path = folder.uri.to_file_path().map(|path| path.into_owned());
                    if path.is_none() {
                        error!(
                            "The Workspace root URI {:?} could not be parsed as a filesystem path",
                            folder.uri
                        );
                    }
                    path
                })
                .collect()
        };
        self.session
            .change_workspace_folders(paths(&params.event.added), &paths(&params.event.removed));

        // Loading the configuration registers the projects of the new folders and unregisters the
        // ones of the removed folders.
        self.session.reload_workspace_settings().await;
        self.session.setup_capabilities().await;
        self.session.send(Event::Refresh.into());
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn hover(&self, params: HoverParams) -> LspResult<Option<Hover>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .clone();
        let result = self
            .run_document_request(&uri, move |session, doc| {
                handlers::hover::on_hover(session, doc, params)
            })
            .await?;
        Ok(result.map(|contents| Hover {
            contents,
            range: None,
        }))
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> LspResult<Option<GotoDefinitionResponse>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .clone();
        let url = uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let result = handlers::goto_definition::pull_definition(session, doc, params)?;
            Ok(handlers::goto_definition::definition(
                session, doc, url, result,
            ))
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn references(&self, params: ReferenceParams) -> LspResult<Option<Vec<Location>>> {
        let uri = params.text_document_position.text_document.uri.clone();
        let url = uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let result = handlers::references::pull_references(session, doc, params)?;
            Ok(handlers::references::references(session, doc, url, result))
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn inlay_hint(&self, params: InlayHintParams) -> LspResult<Option<Vec<InlayHint>>> {
        let uri = params.text_document.uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let hints = handlers::inlay_hints::pull_inlay_hints(session, doc, params)?;
            Ok(handlers::inlay_hints::inlay_hints(session, doc, hints))
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> LspResult<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;
        let url = uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let tokens = handlers::semantic_tokens::pull_semantic_tokens(session, doc, &url, None)?;
            Ok(
                handlers::semantic_tokens::semantic_tokens(session, doc, tokens)
                    .map(SemanticTokensResult::Tokens),
            )
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn semantic_tokens_range(
        &self,
        params: SemanticTokensRangeParams,
    ) -> LspResult<Option<SemanticTokensRangeResult>> {
        let uri = params.text_document.uri;
        let url = uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let range = Some(params.range);
            let tokens =
                handlers::semantic_tokens::pull_semantic_tokens(session, doc, &url, range)?;
            Ok(
                handlers::semantic_tokens::semantic_tokens(session, doc, tokens)
                    .map(SemanticTokensRangeResult::Tokens),
            )
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn completion(&self, params: CompletionParams) -> LspResult<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let completions = handlers::completions::pull_completions(session, doc, params)?;
            Ok(Some(handlers::completions::get_completions(
                session,
                doc,
                completions,
            )))
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn code_action(&self, params: CodeActionParams) -> LspResult<Option<CodeActionResponse>> {
        let uri = params.text_document.uri.clone();
        let result = self
            .run_document_request(&uri, move |session, doc| {
                let actions = handlers::code_actions::pull_actions(session, doc, params)?;
                Ok(handlers::code_actions::get_actions(session, doc, actions)?)
            })
            .await?;
        tracing::trace!("Got {} Code Action(s)", result.len());
        Ok(Some(result))
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn execute_command(
        &self,
        params: ExecuteCommandParams,
    ) -> LspResult<Option<serde_json::Value>> {
        match handlers::code_actions::execute_command(&self.session, params).await {
            Ok(result) => LspResult::Ok(result),
            Err(err) => LspResult::Err(
                err.downcast::<jsonrpc::Error>()
                    .unwrap_or_else(into_lsp_error),
            ),
        }
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn formatting(
        &self,
        params: DocumentFormattingParams,
    ) -> LspResult<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let formatted = handlers::formatting::pull_formatting(session, doc, params)?;
            handlers::formatting::formatting(session, doc, formatted)
        })
        .await
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn range_formatting(
        &self,
        params: DocumentRangeFormattingParams,
    ) -> LspResult<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri.clone();
        self.run_document_request(&uri, move |session, doc| {
            let formatted = handlers::formatting::pull_range_formatting(session, doc, params)?;
            handlers::formatting::formatting(session, doc, formatted)
        })
        .await
    }
}

impl Drop for LSPServer {
    fn drop(&mut self) {
        let mut sessions = self.sessions.lock();
        let _removed = sessions.remove(&self.session.key);
        debug_assert!(_removed.is_some(), "Session did not exist.");

        if self.stop_on_disconnect
            && sessions.is_empty()
            && self.is_initialized.load(Ordering::Relaxed)
        {
            // Set while the sessions are locked, see [ServerFactory::try_create].
            self.is_closing.store(true, Ordering::Relaxed);
            self.session.cancellation.notify_one();
        }
    }
}

/// Map of active sessions connected to a [ServerFactory].
type Sessions = Arc<Mutex<FxHashMap<SessionKey, SessionHandle>>>;

/// Helper method for wrapping a [Workspace] method in a `custom_method` for
/// the [LSPServer]
macro_rules! workspace_method {
    ( $builder:ident, open_file($params:ty) ) => {
        workspace_method!($builder, @write open_file($params));
    };
    ( $builder:ident, change_file($params:ty) ) => {
        workspace_method!($builder, @write change_file($params));
    };
    ( $builder:ident, close_file($params:ty) ) => {
        workspace_method!($builder, @write close_file($params));
    };
    // The methods that write documents go through the session's task, see `Session::write_file`.
    ( $builder:ident, @write $method:ident($params:ty) ) => {
        $builder = $builder.custom_method(
            concat!("pgls/", stringify!($method)),
            |server: &LSPServer, params: $params| {
                let span = tracing::trace_span!(concat!("pgls/", stringify!($method)), params = ?params).or_current();
                tracing::info!("Received request: {}", stringify!($method));

                let session = Arc::clone(&server.session);
                async move {
                    let path = params.path.clone();
                    session
                        .write_file(path, move |workspace| {
                            let _guard = span.entered();
                            workspace.$method(params)
                        })
                        .await
                        .map_err(into_lsp_error)
                }
            },
        );
    };
    ( $builder:ident, $method:ident($params:ty) ) => {
        $builder = $builder.custom_method(
            concat!("pgls/", stringify!($method)),
            |server: &LSPServer, params| {
                let span = tracing::trace_span!(concat!("pgls/", stringify!($method)), params = ?params).or_current();
                tracing::info!("Received request: {}", stringify!($method));

                let workspace = server.session.workspace.clone();
                let result = server.session.spawn_blocking(move || {
                    let _guard = span.entered();
                    workspace.$method(params)
                });

                result.map(move |result| {
                    // The type of `result` is `Result<Result<R, RomeError>, JoinError>`,
                    // where the inner result is the return value of `$method` while the
                    // outer one is added by `spawn_blocking` to catch panics or
                    // cancellations of the task
                    match result {
                        Ok(Ok(result)) => Ok(result),
                        Ok(Err(err)) => Err(into_lsp_error(err)),
                        Err(err) => match err.try_into_panic() {
                            Ok(err) => Err(panic_to_lsp_error(err)),
                            Err(err) => Err(into_lsp_error(err)),
                        },
                    }
                })
            },
        );
    };
}

/// The most messages of a client that are handled at once; the others wait for their turn.
///
/// Completions, hovers and code actions wait for the first load of the schema, which takes seconds on
/// a slow network. With tower-lsp's four, a few of them hold back every other request, and one that
/// waits for its turn fails if the client edits the document meanwhile ([`InOrder`]). A client that
/// cancels frees the place at once; this leaves room for one that doesn't, and asks with every
/// keystroke.
pub(crate) const MESSAGES_CONCURRENT_MAX: usize = 32;

/// Factory data structure responsible for creating [ServerConnection] handles
/// for each incoming connection accepted by the server
#[derive(Default)]
pub struct ServerFactory {
    /// Synchronization primitive used to broadcast a shutdown signal to all
    /// active connections
    cancellation: Arc<Notify>,
    /// Optional [Workspace] instance shared between all clients. Without one,
    /// each connection gets its own workspace. Only tests set one, see
    /// [ServerFactory::with_workspace], until we figure out how to handle
    /// concurrent access to the same workspace from multiple clients
    workspace: Option<Arc<dyn Workspace>>,

    /// The sessions of the connected clients indexed by session key.
    sessions: Sessions,

    /// Session key generator. Stores the key of the next session.
    next_session_key: AtomicU64,

    /// If this is true the server will broadcast a shutdown signal once the
    /// last client disconnected
    stop_on_disconnect: bool,
    /// This shared flag is set to true once at least one sessions has been
    /// initialized on this server instance
    is_initialized: Arc<AtomicBool>,
    /// Whether the server decided to stop, see [ServerFactory::try_create].
    is_closing: Arc<AtomicBool>,
    /// The database settings of the environment variables (DATABASE_URL, PGHOST, etc.).
    /// Computed once at factory creation and passed to each session.
    environment: Option<PartialDatabaseConfiguration>,
    /// How long the sessions' debounces wait.
    debounce: DebounceDurations,
}

impl ServerFactory {
    pub fn new(stop_on_disconnect: bool) -> Self {
        Self {
            cancellation: Arc::default(),
            workspace: None,
            sessions: Sessions::default(),
            next_session_key: AtomicU64::new(0),
            stop_on_disconnect,
            is_initialized: Arc::default(),
            is_closing: Arc::default(),
            environment: PartialDatabaseConfiguration::from_env(),
            debounce: DebounceDurations::default(),
        }
    }

    /// Serves every connection with `workspace`, e.g. a workspace with short backoffs for a test.
    pub fn with_workspace(mut self, workspace: Arc<dyn Workspace>) -> Self {
        self.workspace = Some(workspace);
        self
    }

    /// Debounces as `debounce` says, e.g. short ones for a test.
    pub fn with_debounce(mut self, debounce: DebounceDurations) -> Self {
        self.debounce = debounce;
        self
    }

    /// Creates the connection of a client, unless the server decided to stop: the client would get
    /// its first answers, and then lose the server. It has to connect to another one.
    ///
    /// The server decides to stop while the sessions are locked and there are none, and
    /// [Self::create] adds one with the same lock. So either this sees the decision, or the new
    /// session keeps the server running.
    pub fn try_create(&self, config_path: Option<PathBuf>) -> Option<ServerConnection> {
        let connection = self.create(config_path);
        (!self.is_closing.load(Ordering::Relaxed)).then_some(connection)
    }

    /// Stops a server that stops on disconnect if no client initializes a session within
    /// `duration`: without a session, nothing disconnects.
    pub fn stop_unless_used(&self, duration: Duration) -> impl Future<Output = ()> + use<> {
        let stop_on_disconnect = self.stop_on_disconnect;
        let sessions = self.sessions.clone();
        let is_initialized = self.is_initialized.clone();
        let is_closing = self.is_closing.clone();
        let cancellation = self.cancellation.clone();
        async move {
            while stop_on_disconnect && !is_closing.load(Ordering::Relaxed) {
                tokio::time::sleep(duration).await;
                if is_initialized.load(Ordering::Relaxed) {
                    return;
                }
                let sessions = sessions.lock();
                if sessions.is_empty() {
                    info!("No client used the server");
                    is_closing.store(true, Ordering::Relaxed);
                    cancellation.notify_one();
                }
            }
        }
    }

    pub fn create(&self, config_path: Option<PathBuf>) -> ServerConnection {
        self.create_with_fs(config_path, DynRef::Owned(Box::<OsFileSystem>::default()))
    }

    /// Create a new [ServerConnection] from this factory
    pub fn create_with_fs(
        &self,
        config_path: Option<PathBuf>,
        fs: DynRef<'static, dyn FileSystem>,
    ) -> ServerConnection {
        let workspace = self
            .workspace
            .clone()
            .unwrap_or_else(workspace::server_sync);

        let session_key = SessionKey(self.next_session_key.fetch_add(1, Ordering::Relaxed));

        let environment = self.environment.clone();
        let debounce = self.debounce;
        let mut builder = LspService::build(move |client| {
            let mut session = Session::new(
                session_key,
                client,
                workspace,
                self.cancellation.clone(),
                fs,
                environment,
                debounce,
            );
            if let Some(path) = config_path {
                session.set_config_path(path);
            }
            let handle = Arc::new(session);

            let mut sessions = self.sessions.lock();
            sessions.insert(session_key, handle.clone());

            LSPServer::new(
                handle,
                self.sessions.clone(),
                self.stop_on_disconnect,
                self.is_initialized.clone(),
                self.is_closing.clone(),
            )
        });

        // "shutdown" is not part of the Workspace API
        builder = builder.custom_method("pgls/shutdown", |server: &LSPServer, (): ()| {
            info!("Sending shutdown signal");
            server.is_closing.store(true, Ordering::Relaxed);
            server.session.broadcast_shutdown();
            ready(Ok(Some(())))
        });

        // Snake case matches this server's other pgls methods; pgls/setSchema is on the separate WASM surface.
        builder = builder.custom_method(
            "pgls/set_configuration_overrides",
            |server: &LSPServer,
             params: handlers::configuration::SetConfigurationOverridesParams| {
                // The payload is deliberately kept out of the span: it carries whatever the client
                // wants to override, including database credentials.
                let span = tracing::trace_span!("pgls/set_configuration_overrides").or_current();
                let session = server.session.clone();
                async move {
                    handlers::configuration::set_configuration_overrides(&session, params)
                        .await
                        .map(Some)
                }
                .instrument(span)
            },
        );

        // Every method of the workspace is a request `pgls/<name>`, which `WorkspaceClient` sends.
        macro_rules! register_workspace_methods {
            ([$builder:ident] $($(#[$attr:meta])* fn $name:ident($params:ty) -> $result:ty;)*) => {
                $(workspace_method!($builder, $name($params));)*
            };
        }
        pgls_workspace::for_each_workspace_method!(register_workspace_methods[builder]);

        let (service, socket) = builder.finish();
        ServerConnection {
            socket,
            service,
            messages_concurrent_max: MESSAGES_CONCURRENT_MAX,
        }
    }

    /// Return a handle to the cancellation token for this server process
    pub fn cancellation(&self) -> Arc<Notify> {
        self.cancellation.clone()
    }
}

/// Starts the handler of each message when the message arrives, up to where it first waits. So the
/// handlers send to the session's task in the order of the client ([`Session::send`]), and every
/// request sees the changes before it, and no others.
///
/// The transport alone doesn't start them in order: it polls several in one task, and once that did
/// as much as tokio allows at a time, tokio puts them off and wakes them in the reverse order.
pub(crate) struct InOrder<S>(S);

impl<S> Service<Request> for InOrder<S>
where
    S: Service<Request>,
    S::Response: Send + 'static,
    S::Error: Send + 'static,
    S::Future: Unpin + Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<S::Response, S::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let mut handled = self.0.call(request);
        // The transport polls it again, which registers its waker.
        match (&mut handled).now_or_never() {
            Some(response) => future::ready(response).boxed(),
            None => handled.boxed(),
        }
    }
}

/// Handle type created by the server for each incoming connection
pub struct ServerConnection {
    socket: ClientSocket,
    service: LspService<LSPServer>,
    /// See [`MESSAGES_CONCURRENT_MAX`].
    messages_concurrent_max: usize,
}

impl ServerConnection {
    /// Handles up to `max` messages at once.
    #[cfg(feature = "testing")]
    pub fn with_messages_concurrent_max(mut self, max: usize) -> Self {
        self.messages_concurrent_max = max;
        self
    }

    /// What the server of this connection is still doing, which a test waits for.
    #[cfg(feature = "testing")]
    pub fn activity(&self) -> crate::Activity {
        self.service.inner().activity().clone()
    }

    /// Destructure a connection into its inner service instance and socket
    pub fn into_inner(self) -> (LspService<LSPServer>, ClientSocket) {
        (self.service, self.socket)
    }

    /// Accept an incoming connection and run the server async I/O loop to
    /// completion
    pub async fn accept<I, O>(self, stdin: I, stdout: O)
    where
        I: AsyncRead + Unpin,
        O: AsyncWrite,
    {
        Server::new(stdin, stdout, self.socket)
            .concurrency_level(self.messages_concurrent_max)
            .serve(InOrder(self.service))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionHandle;
    use futures::StreamExt;
    use pgls_configuration::PartialConfiguration;
    use pgls_fs::{ConfigName, OsFileSystem, PgLSPath};
    use pgls_text_size::TextSize;
    use pgls_workspace::workspace::{GetFileContentParams, IsPathIgnoredParams};
    use serde_json::json;
    use std::future::ready;
    use std::path::Path;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tower_lsp_server::ls_types::Uri;

    /// A session backed by a real working directory, whose project every configuration reload
    /// updates.
    ///
    /// The caller owns the client socket so it can decide how to drain it; nothing drains it by
    /// default, and logging to a client that is never read would block a transition.
    fn session_in(
        working_directory: &Path,
    ) -> (LspService<LSPServer>, SessionHandle, ClientSocket) {
        std::fs::write(working_directory.join(ConfigName::pgls_jsonc()), "{}")
            .expect("failed to write the configuration file");

        let factory = ServerFactory::default();
        let connection = factory.create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(working_directory.to_path_buf()))),
        );
        let session = factory
            .sessions
            .lock()
            .values()
            .next()
            .cloned()
            .expect("the factory registers the session it creates");

        let (service, socket) = connection.into_inner();
        (service, session, socket)
    }

    /// An override layer that ignores a single file name. `files.ignore` makes the settings that
    /// the workspace actually applied observable through the public [`Workspace::is_path_ignored`],
    /// without needing a database.
    fn ignore_override() -> PartialConfiguration {
        serde_json::from_value(json!({ "files": { "ignore": ["ignored.sql"] } }))
            .expect("a valid configuration")
    }

    fn open_event(uri: &Uri, text: &str) -> CoreMessage {
        Event::DidOpen {
            uri: uri.clone(),
            version: 0,
            text: text.to_string(),
        }
        .into()
    }

    fn is_ignored(session: &SessionHandle, path: &Path) -> bool {
        session
            .workspace
            .is_path_ignored(IsPathIgnoredParams {
                project_key: session.project_key(path),
                pgls_path: PgLSPath::new(path),
            })
            .expect("is_path_ignored")
    }

    /// Once a task did as much as tokio lets it do at a time, tokio puts off what else runs in it,
    /// and wakes that in the reverse order. The changes that the transport handles at once were
    /// then applied last to first, and a request read the document before them.
    #[tokio::test(flavor = "multi_thread")]
    async fn messages_are_handled_in_the_order_they_arrive() {
        for messages in [4, 32] {
            let directory = tempfile::tempdir().expect("a directory");
            let (mut service, session, socket) = session_in(directory.path());
            tokio::spawn(socket.for_each(|_| ready(())));
            let url = Uri::from_file_path(directory.path().join("test.sql")).expect("a URI");
            let request =
                |method: &'static str, params| Request::build(method).params(params).id(1).finish();
            let notification =
                |method: &'static str, params| Request::build(method).params(params).finish();
            let mut handle = InOrder(&mut service);
            handle
                .call(request("initialize", json!({ "capabilities": {} })))
                .await
                .expect("initialize");
            let document = json!({ "uri": url, "languageId": "sql", "version": 0, "text": "" });
            let opened = notification("textDocument/didOpen", json!({ "textDocument": document }));
            handle.call(opened).await.expect("didOpen");

            // Each change inserts a character at the start.
            let changes: Vec<_> = (1..=messages)
                .map(|version| {
                    let start = json!({ "line": 0, "character": 0 });
                    let text = char::from(b'0' + (version % 10) as u8).to_string();
                    let change = json!({ "range": { "start": start, "end": start }, "text": text });
                    let document = json!({ "uri": url, "version": version });
                    let params = json!({ "textDocument": document, "contentChanges": [change] });
                    notification("textDocument/didChange", params)
                })
                .collect();
            let expected: String = (1..=messages)
                .rev()
                .map(|version| char::from(b'0' + (version % 10) as u8))
                .collect();
            let handled = tokio::spawn(async move {
                std::future::poll_fn(|cx| {
                    // Until the task has nothing left of what it may do.
                    while std::pin::pin!(tokio::task::coop::consume_budget())
                        .poll(cx)
                        .is_ready()
                    {}
                    Poll::Ready(())
                })
                .await;
                let mut service = InOrder(service);
                let mut handled = futures::stream::FuturesUnordered::new();
                for change in changes {
                    handled.push(service.call(change));
                }
                while handled.next().await.is_some() {}
            });
            handled.await.expect("the changes");
            let doc = session.snapshot(&url).await.expect("an open document");
            let text = session
                .workspace
                .get_file_content(GetFileContentParams {
                    project_key: session.project_key(&directory.path().join("test.sql")),
                    path: PgLSPath::new(directory.path().join("test.sql")),
                    generation: doc.generation,
                })
                .expect("the text");
            assert_eq!(text, expected, "{messages} changes");
        }
    }

    /// A client that sends edits faster than the session's task applies them, here as the task is held,
    /// is held back: the queue stays below [`crate::session::EVENTS_QUEUED_MAX`], which the task
    /// checks, and no edit is lost.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_flood_of_edits_is_held_back() {
        const EDITS: i32 = 2_000;
        let directory = tempfile::tempdir().expect("a directory");
        let (service, session, socket) = session_in(directory.path());
        let connection = ServerConnection {
            socket,
            service,
            messages_concurrent_max: MESSAGES_CONCURRENT_MAX,
        };
        let (mut client, input) = tokio::io::duplex(1 << 20);
        let (output, mut responses) = tokio::io::duplex(1 << 20);
        tokio::spawn(connection.accept(input, output));
        let frame = |mut message: serde_json::Value| {
            message["jsonrpc"] = json!("2.0");
            let body = message.to_string();
            format!("Content-Length: {}\r\n\r\n{body}", body.len())
        };
        let initialize =
            json!({ "id": 1, "method": "initialize", "params": { "capabilities": {} } });
        client
            .write_all(frame(initialize).as_bytes())
            .await
            .expect("a server");
        responses.read_u8().await.expect("the response");

        let path = directory.path().join("test.sql");
        let url = Uri::from_file_path(&path).expect("a URI");
        let document = json!({ "uri": url, "languageId": "sql", "version": 0, "text": "" });
        let opened =
            json!({ "method": "textDocument/didOpen", "params": { "textDocument": document } });
        client
            .write_all(frame(opened).as_bytes())
            .await
            .expect("a server");
        while session.snapshot(&url).await.is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let (release, held) = std::sync::mpsc::channel::<()>();
        let holding = tokio::spawn({
            let (session, other) = (Arc::clone(&session), directory.path().join("other.sql"));
            async move {
                let hold = move |_: &dyn Workspace| Ok(held.recv().is_ok());
                session.write_file(PgLSPath::new(other), hold).await
            }
        });
        let start = json!({ "line": 0, "character": 0 });
        let edits: String = (1..=EDITS)
            .map(|version| {
                let change = json!({ "range": { "start": start, "end": start }, "text": "1" });
                let document = json!({ "uri": url, "version": version });
                let params = json!({ "textDocument": document, "contentChanges": [change] });
                frame(json!({ "method": "textDocument/didChange", "params": params }))
            })
            .collect();
        client.write_all(edits.as_bytes()).await.expect("a server");
        // The transport reads what it takes meanwhile.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        release.send(()).expect("the task is held");
        holding.await.expect("no panic").expect("the write");

        let last = async {
            loop {
                let doc = session.snapshot(&url).await.expect("the task runs");
                if doc.version == EDITS {
                    return doc;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        let limit = std::time::Duration::from_secs(60);
        let doc = tokio::time::timeout(limit, last).await.expect("every edit");
        let text = session.workspace.get_file_content(GetFileContentParams {
            project_key: session.project_key(&path),
            path: PgLSPath::new(path),
            generation: doc.generation,
        });
        assert_eq!(text.expect("the text"), "1".repeat(EDITS as usize));
    }

    /// The transport handles several messages at once, so the client can close a document while a
    /// request on it runs. The workspace then no longer has the generation the handler reads, and
    /// the request answers `ContentModified`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_on_a_document_closed_meanwhile_answers_content_modified() {
        let working_directory = tempfile::tempdir().unwrap();
        let (service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        session.send(open_event(&url, "select 1;"));

        let hovered = url.clone();
        let closing = Arc::clone(&session);
        let result = service
            .inner()
            .run_document_request(&url, move |session, doc| {
                // The didClose of the document, while the handler runs.
                let runtime = tokio::runtime::Handle::current();
                closing.send(
                    Event::DidClose {
                        uri: hovered.clone(),
                    }
                    .into(),
                );
                assert!(runtime.block_on(closing.snapshot(&hovered)).is_none());
                handlers::hover::on_hover(
                    session,
                    doc,
                    HoverParams {
                        text_document_position_params: TextDocumentPositionParams {
                            text_document: TextDocumentIdentifier { uri: hovered },
                            position: Position::new(0, 0),
                        },
                        work_done_progress_params: WorkDoneProgressParams::default(),
                    },
                )
            })
            .await;

        assert_eq!(
            result.map(drop).map_err(|error| error.code),
            Err(jsonrpc::ErrorCode::ContentModified)
        );
    }

    /// #1503: a change that the session applies after a request took its snapshot gives the
    /// workspace a text that the snapshot's line index wasn't built from. Converting the
    /// workspace's offsets with that index would panic in debug builds and give wrong positions in
    /// release builds. The read names the snapshot's generation, so the workspace refuses it, and
    /// the request answers `ContentModified` before it converts anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_on_a_document_changed_meanwhile_converts_nothing() {
        let working_directory = tempfile::tempdir().unwrap();
        let (service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        // The end of the new text is inside the second `ä` of the old one.
        session.send(open_event(&url, "select 'ää';"));

        let changed = url.clone();
        let changing = Arc::clone(&session);
        let result = service
            .inner()
            .run_document_request(&url, move |session, doc| {
                // The didChange of the document, before the request reads the workspace.
                let runtime = tokio::runtime::Handle::current();
                changing.send(
                    Event::DidChange {
                        uri: changed.clone(),
                        version: 1,
                        text: "select 123;".into(),
                    }
                    .into(),
                );
                let current = runtime.block_on(changing.snapshot(&changed));
                assert_eq!(current.map(|doc| doc.version), Some(1));
                let path = session.file_path(&changed)?;
                let text = session.workspace.get_file_content(GetFileContentParams {
                    project_key: session.project_key(&path),
                    path,
                    generation: doc.generation,
                })?;
                let end = TextSize::try_from(text.len()).expect("a short text");
                Ok(crate::adapters::to_lsp::position(
                    &doc.line_index,
                    end,
                    session.position_encoding(),
                )?)
            })
            .await;

        assert_eq!(
            result.map(drop).map_err(|error| error.code),
            Err(jsonrpc::ErrorCode::ContentModified)
        );
    }

    /// Clearing an override has to restore the baseline. The configuration file is `{}` and there is
    /// no environment configuration, so nothing below the override layer configures `files`: the
    /// root settings are replaced on every load, so the section goes back to its defaults.
    #[tokio::test]
    async fn clearing_client_overrides_restores_the_baseline() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let ignored = working_directory.path().join("ignored.sql");

        session.set_client_overrides(Some(ignore_override())).await;
        assert!(
            is_ignored(&session, &ignored),
            "the override should have been applied to the workspace"
        );

        session.set_client_overrides(None).await;
        assert!(
            !is_ignored(&session, &ignored),
            "clearing the override should have reset `files` to its defaults"
        );
    }

    /// Concurrent set/clear transitions must not interleave: each one stores the layer, reloads the
    /// workspace settings and refreshes the diagnostics of every open document, so two of them
    /// running at once could apply their steps out of order.
    ///
    /// The load-bearing assertion is that no two transitions ever run at the same time. A
    /// transition only suspends where the server has to wait for something, which is why
    /// [`Session::set_client_overrides`] yields once under `cfg(test)` — without that yield these
    /// transitions would run to completion one after another even with the lock removed.
    ///
    /// That the workspace settings agree with the session's layer afterwards holds either way,
    /// because the layer is read immediately before the settings are applied. It is asserted here
    /// as a guard for the sticky-section reset, which it does catch.
    #[tokio::test]
    async fn concurrent_client_override_changes_keep_session_and_workspace_in_sync() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, socket) = session_in(working_directory.path());
        let ignored = working_directory.path().join("ignored.sql");
        let untouched = working_directory.path().join("kept.sql");

        // A transition refreshes the diagnostics of every open document, so give it one to publish.
        let document = working_directory.path().join("document.sql");
        session.send(open_event(
            &Uri::from_file_path(&document).expect("a file url"),
            "select 1;",
        ));

        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));

        for round in 0..4 {
            let transitions: Vec<_> = (0..16)
                .map(|index| {
                    let session = session.clone();
                    let overrides = (index % 2 == 0).then(ignore_override);
                    tokio::spawn(async move { session.set_client_overrides(overrides).await })
                })
                .collect();

            for transition in transitions {
                transition.await.expect("a transition panicked");
            }

            assert_eq!(
                is_ignored(&session, &ignored),
                session.has_client_overrides(),
                "round {round}: the workspace settings disagree with the session's override layer"
            );
            assert!(
                !is_ignored(&session, &untouched),
                "round {round}: an unrelated path must never be ignored"
            );
            assert_eq!(
                session.max_concurrent_transitions(),
                1,
                "round {round}: configuration transitions overlapped"
            );
        }
    }

    /// A load may have read an extended file before it changed, so the file counts as part of the
    /// configuration while it is loading, also if the file that extends it can't be read.
    #[tokio::test]
    async fn a_change_of_an_extended_file_during_a_load_is_noticed() {
        let root = tempfile::tempdir().expect("a directory");
        let path = |name: &str| root.path().join(name);
        for folder in ["a", "b", "shared"] {
            std::fs::create_dir(path(folder)).expect("a folder");
        }
        let extended = path("shared").join("base.jsonc");
        std::fs::write(&extended, "{}").expect("the extended file");
        std::fs::write(
            path("a").join(ConfigName::pgls_jsonc()),
            r#"{ "extends": ["../shared/base.jsonc"] }"#,
        )
        .expect("the configuration file");
        let (_service, session, socket) = session_in(root.path());
        tokio::spawn(socket.for_each(|_| ready(())));
        session.change_workspace_folders(vec![path("a"), path("b")], &[]);
        session.reload_workspace_settings().await;
        assert!(session.is_configuration_change(&extended));

        std::fs::write(&extended, "{ broken").expect("the extended file");
        {
            let mut load = std::pin::pin!(session.reload_workspace_settings());
            // Up to the search for the nested configuration files of `b`, which can be done already.
            let is_loading = futures::poll!(&mut load).is_pending();
            assert!(session.is_configuration_change(&extended));
            if is_loading {
                load.await;
            }
        }
        assert!(session.is_configuration_change(&extended));
    }

    /// What the first `initialize` of a client does.
    fn initialize(factory: &ServerFactory) {
        factory.is_initialized.store(true, Ordering::Relaxed);
    }

    #[tokio::test]
    async fn a_server_that_stops_serves_no_new_client() {
        let factory = ServerFactory::new(true);
        let first = factory.try_create(None).expect("it runs");
        let second = factory.try_create(None).expect("it runs");
        initialize(&factory);

        drop(first);
        let third = factory.try_create(None).expect("a client is left");
        drop(second);
        drop(third);
        assert!(factory.try_create(None).is_none());
        factory.cancellation().notified().await;
        assert!(factory.try_create(None).is_none(), "it can't start again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_no_client_uses_stops() {
        const LIMIT: Duration = Duration::from_secs(60);

        let factory = ServerFactory::new(true);
        let connected = factory.try_create(None).expect("it runs");
        let stopped = tokio::spawn(factory.stop_unless_used(LIMIT));
        tokio::time::sleep(LIMIT * 5).await;
        assert!(!stopped.is_finished(), "the client may still initialize");
        drop(connected);
        stopped.await.expect("no panic");
        assert!(factory.try_create(None).is_none());
        factory.cancellation().notified().await;

        let used = ServerFactory::new(true);
        initialize(&used);
        used.stop_unless_used(LIMIT).await;
        assert!(used.try_create(None).is_some());

        let started_by_hand = ServerFactory::new(false);
        started_by_hand.stop_unless_used(LIMIT).await;
        assert!(started_by_hand.try_create(None).is_some());
    }
}
