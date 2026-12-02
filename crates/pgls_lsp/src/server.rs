use crate::capabilities::server_capabilities;
use crate::documents::Document;
use crate::handlers;
use crate::session::{DebounceDurations, Session, SessionHandle, SessionKey};
use crate::utils::{into_lsp_error, panic_to_lsp_error};
use futures::FutureExt;
use futures::future::ready;
use parking_lot::Mutex;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_fs::{FileSystem, OsFileSystem};
use pgls_workspace::{DynRef, Workspace, WorkspaceError, workspace};
use rustc_hash::FxHashMap;
use std::panic::RefUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tower_lsp_server::jsonrpc::{self, Result as LspResult};
use tower_lsp_server::{ClientSocket, ls_types::*};
use tower_lsp_server::{LanguageServer, LspService, Server};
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
}

impl RefUnwindSafe for LSPServer {}

impl LSPServer {
    /// Runs a request on the state of a document on the blocking thread pool, so that it doesn't
    /// hold up the runtime that applies the edits.
    ///
    /// `read` reads what the request needs from the workspace, and `convert` turns it into the
    /// response. The session can apply a change to the workspace while `read` runs, and then the
    /// workspace's offsets are of another text than the document's line index, so `convert` only
    /// runs if the document is still the same afterwards. Otherwise the request fails with
    /// `ContentModified`, which tells the client to ask again. As the session changes a document
    /// in the workspace and in the session at once, see [`Session::document_snapshot`], the
    /// workspace still had the document's text when `read` finished if the document is still
    /// current then.
    ///
    /// When the client cancels the request, tower-lsp drops this future, which tells `read` to
    /// stop through [`pgls_workspace::cancellation`].
    async fn run_document_request<R: Send + 'static, T: Send + 'static>(
        &self,
        uri: &Uri,
        read: impl FnOnce(&Session, &Document) -> Result<R, crate::diagnostics::LspError>
        + Send
        + 'static,
        convert: impl FnOnce(&Session, &Document, R) -> Result<T, crate::diagnostics::LspError>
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

        let Some(doc) = self.session.document_snapshot(uri).await else {
            return Err(into_lsp_error(WorkspaceError::not_found()));
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(Arc::clone(&cancelled));
        let (doc, read) = self
            .spawn_handler(move |session| {
                let read = pgls_workspace::cancellation::with_cancellation(cancelled, || {
                    read(session, &doc)
                });
                (doc, read)
            })
            .await?;
        // `read` fails, too, when the client closed the document meanwhile.
        if !self.session.is_current_snapshot(uri, &doc).await {
            return Err(jsonrpc::Error::content_modified());
        }
        let read = read.map_err(into_lsp_error)?;
        self.spawn_handler(move |session| convert(session, &doc, read))
            .await?
            .map_err(into_lsp_error)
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
    ) -> Self {
        Self {
            session,
            sessions,
            stop_on_disconnect,
            is_initialized,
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
        self.session.update_all_diagnostics().await;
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
        handlers::text_document::did_open(&self.session, params)
            .await
            .ok();
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let _handled = self.session.activity.notification();
        if let Err(e) = handlers::text_document::did_change(&self.session, params).await {
            error!("{}", e);
        };
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        let _handled = self.session.activity.notification();
        handlers::text_document::did_save(&self.session, params);
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let _handled = self.session.activity.notification();
        handlers::text_document::did_close(&self.session, params)
            .await
            .ok();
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
        self.session.update_all_diagnostics().await;
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn hover(&self, params: HoverParams) -> LspResult<Option<Hover>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .clone();
        let result = self
            .run_document_request(
                &uri,
                move |session, doc| handlers::hover::on_hover(session, doc, params),
                |_, _, contents| Ok(contents),
            )
            .await?;
        Ok(result.map(|contents| Hover {
            contents,
            range: None,
        }))
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn inlay_hint(&self, params: InlayHintParams) -> LspResult<Option<Vec<InlayHint>>> {
        let uri = params.text_document.uri.clone();
        self.run_document_request(
            &uri,
            move |session, doc| handlers::inlay_hints::pull_inlay_hints(session, doc, params),
            |session, doc, hints| Ok(handlers::inlay_hints::inlay_hints(session, doc, hints)),
        )
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> LspResult<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;
        let url = uri.clone();
        self.run_document_request(
            &uri,
            move |session, doc| {
                handlers::semantic_tokens::pull_semantic_tokens(session, doc, &url, None)
            },
            |session, doc, tokens| {
                Ok(
                    handlers::semantic_tokens::semantic_tokens(session, doc, tokens)
                        .map(SemanticTokensResult::Tokens),
                )
            },
        )
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn semantic_tokens_range(
        &self,
        params: SemanticTokensRangeParams,
    ) -> LspResult<Option<SemanticTokensRangeResult>> {
        let uri = params.text_document.uri;
        let url = uri.clone();
        self.run_document_request(
            &uri,
            move |session, doc| {
                handlers::semantic_tokens::pull_semantic_tokens(
                    session,
                    doc,
                    &url,
                    Some(params.range),
                )
            },
            |session, doc, tokens| {
                Ok(
                    handlers::semantic_tokens::semantic_tokens(session, doc, tokens)
                        .map(SemanticTokensRangeResult::Tokens),
                )
            },
        )
        .await
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn completion(&self, params: CompletionParams) -> LspResult<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri.clone();
        self.run_document_request(
            &uri,
            move |session, doc| handlers::completions::pull_completions(session, doc, params),
            |session, doc, completions| {
                Ok(Some(handlers::completions::get_completions(
                    session,
                    doc,
                    completions,
                )))
            },
        )
        .await
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn code_action(&self, params: CodeActionParams) -> LspResult<Option<CodeActionResponse>> {
        let uri = params.text_document.uri.clone();
        let result = self
            .run_document_request(
                &uri,
                move |session, doc| Ok(handlers::code_actions::pull_actions(session, doc, params)?),
                |session, doc, actions| {
                    Ok(handlers::code_actions::get_actions(session, doc, actions)?)
                },
            )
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
        self.run_document_request(
            &uri,
            move |session, _| handlers::formatting::pull_formatting(session, params),
            handlers::formatting::formatting,
        )
        .await
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn range_formatting(
        &self,
        params: DocumentRangeFormattingParams,
    ) -> LspResult<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri.clone();
        self.run_document_request(
            &uri,
            move |session, doc| handlers::formatting::pull_range_formatting(session, doc, params),
            handlers::formatting::formatting,
        )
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
            self.session.cancellation.notify_one();
        }
    }
}

/// Map of active sessions connected to a [ServerFactory].
type Sessions = Arc<Mutex<FxHashMap<SessionKey, SessionHandle>>>;

/// Helper method for wrapping a [Workspace] method in a `custom_method` for
/// the [LSPServer]
macro_rules! workspace_method {
    ( $builder:ident, $method:ident ) => {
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
    /// The database settings of the environment variables (DATABASE_URL, PGHOST, etc.).
    /// Computed once at factory creation and passed to each session.
    environment: Option<PartialDatabaseConfiguration>,
    /// How long the sessions' debounces wait.
    debounce: DebounceDurations,
    /// The delays of the sessions at their await points, see [ServerFactory::with_schedule].
    #[cfg(feature = "testing")]
    schedule: Option<Arc<crate::Schedule>>,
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
            environment: PartialDatabaseConfiguration::from_env(),
            debounce: DebounceDurations::default(),
            #[cfg(feature = "testing")]
            schedule: None,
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

    /// Delays the work of the sessions at their await points as `schedule` says, so that a test
    /// reaches more interleavings of it.
    #[cfg(feature = "testing")]
    pub fn with_schedule(mut self, schedule: crate::Schedule) -> Self {
        self.schedule = Some(Arc::new(schedule));
        self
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
        #[cfg(feature = "testing")]
        let schedule = self.schedule.clone();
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
            #[cfg(feature = "testing")]
            if let Some(schedule) = schedule {
                session.activity = crate::Activity::with_schedule(schedule);
            }
            let handle = Arc::new(session);

            let mut sessions = self.sessions.lock();
            sessions.insert(session_key, handle.clone());

            LSPServer::new(
                handle,
                self.sessions.clone(),
                self.stop_on_disconnect,
                self.is_initialized.clone(),
            )
        });

        // "shutdown" is not part of the Workspace API
        builder = builder.custom_method("pgls/shutdown", |server: &LSPServer, (): ()| {
            info!("Sending shutdown signal");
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
                $(workspace_method!($builder, $name);)*
            };
        }
        pgls_workspace::for_each_workspace_method!(register_workspace_methods[builder]);

        let (service, socket) = builder.finish();
        ServerConnection { socket, service }
    }

    /// Return a handle to the cancellation token for this server process
    pub fn cancellation(&self) -> Arc<Notify> {
        self.cancellation.clone()
    }
}

/// Handle type created by the server for each incoming connection
pub struct ServerConnection {
    socket: ClientSocket,
    service: LspService<LSPServer>,
}

impl ServerConnection {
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
            .serve(self.service)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::LspError;
    use crate::documents::Document;
    use crate::session::SessionHandle;
    use futures::{StreamExt, poll};
    use pgls_configuration::PartialConfiguration;
    use pgls_fs::{ConfigName, OsFileSystem, PgLSPath};
    use pgls_text_size::TextSize;
    use pgls_workspace::features::diagnostics::DatabaseChecks;
    use pgls_workspace::workspace::{GetFileContentParams, IsPathIgnoredParams, OpenFileParams};
    use serde_json::json;
    use std::future::ready;
    use std::path::Path;
    use std::pin::pin;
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

    fn is_ignored(session: &SessionHandle, path: &Path) -> bool {
        session
            .workspace
            .is_path_ignored(IsPathIgnoredParams {
                project_key: session.project_key(path),
                pgls_path: PgLSPath::new(path),
            })
            .expect("is_path_ignored")
    }

    /// A result computed for a document is outdated once the document is closed and opened again,
    /// even with the same version.
    #[tokio::test]
    async fn reopened_documents_are_not_current() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, _socket) = session_in(working_directory.path());
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");

        session.insert_document(url.clone(), Document::new(1, "select 1;"));
        let opened = session.document(&url).expect("the document is open");
        assert!(session.is_current_document(&url, &opened));

        session.close_document(url.clone()).await;
        assert!(!session.is_current_document(&url, &opened));

        session.insert_document(url.clone(), Document::new(1, "select 1;"));
        assert!(!session.is_current_document(&url, &opened));
    }

    /// The transport handles several messages at once, so a didOpen can overtake a didClose of the
    /// same document while the close waits for a publish. The close keeps the reopened document.
    #[tokio::test]
    async fn a_close_keeps_the_document_reopened_while_it_waits() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, _socket) = session_in(working_directory.path());
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        session.insert_document(url.clone(), Document::new(0, "select 1;"));

        // A run of the document publishes, and the client reads slowly.
        let publishing = session.publishing.lock().await;
        let mut close = pin!(session.close_document(url.clone()));
        assert!(
            poll!(&mut close).is_pending(),
            "the close waits for the publish"
        );
        session.insert_document(url.clone(), Document::new(0, "select 1;"));
        let reopened = session.document(&url).expect("the document is open");
        drop(publishing);
        close.await;

        assert!(
            session.is_current_document(&url, &reopened),
            "the close removed the reopened document"
        );
    }

    /// A close that waits for a publish can be overtaken by a reopen and a second close of the
    /// document. The second close clears the diagnostics, and the first clears nothing: the
    /// reopened document may have published meanwhile, and the client would read its clear as the
    /// second close's and then get one more.
    #[tokio::test]
    async fn a_close_overtaken_by_a_reopen_and_a_close_clears_nothing() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, _socket) = session_in(working_directory.path());
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        session.insert_document(url.clone(), Document::new(0, "select 1;"));

        // A run of another document publishes, and the client reads slowly.
        let publishing = session.publishing.lock().await;
        let mut first = pin!(session.close_document(url.clone()));
        assert!(
            poll!(&mut first).is_pending(),
            "the close waits for the publish"
        );
        session.insert_document(url.clone(), Document::new(1, "select 1;"));
        let mut second = pin!(session.close_document(url.clone()));
        assert!(
            poll!(&mut second).is_pending(),
            "the close waits for the publish"
        );
        drop(publishing);
        first.await;
        second.await;

        assert_eq!(
            session.activity.progress().diagnostics_published,
            1,
            "the closes cleared the diagnostics more than once"
        );
    }

    /// A close that waits for a publish forgets its document before it waits. The didClose
    /// handler closed the file in the workspace already, so a request that the transport handles
    /// meanwhile mustn't take the document as current: its handler fails on the closed file.
    #[tokio::test]
    async fn a_close_forgets_the_document_before_it_waits() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, _socket) = session_in(working_directory.path());
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        session.insert_document(url.clone(), Document::new(0, "select 1;"));

        // A run of another document publishes, and the client reads slowly.
        let publishing = session.publishing.lock().await;
        let mut close = pin!(session.close_document(url.clone()));
        assert!(
            poll!(&mut close).is_pending(),
            "the close waits for the publish"
        );
        assert!(
            session.document(&url).is_err(),
            "the closed document is current while its close waits"
        );
        drop(publishing);
        close.await;
    }

    /// The transport handles several messages at once, so the client can close a document while a
    /// request on it runs. The handler then fails, as the file is gone, and the request answers
    /// `ContentModified` instead of that error.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_on_a_document_closed_meanwhile_answers_content_modified() {
        let working_directory = tempfile::tempdir().unwrap();
        let (service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        let path = session.file_path(&url).unwrap();
        session
            .workspace
            .open_file(OpenFileParams {
                project_key: session.project_key(&path),
                path: path.clone(),
                version: 0,
                content: "select 1;".to_string(),
            })
            .unwrap();
        session.insert_document(url.clone(), Document::new(0, "select 1;"));

        let hovered = url.clone();
        let result = service
            .inner()
            .run_document_request(
                &url,
                move |session, doc| {
                    // The didClose of the document, while the handler runs.
                    session.workspace.close_file(workspace::CloseFileParams {
                        project_key: session.project_key(&path),
                        path,
                    })?;
                    tokio::runtime::Handle::current()
                        .block_on(session.close_document(hovered.clone()));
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
                },
                |_, _, contents| Ok(contents),
            )
            .await;

        assert_eq!(
            result.map(drop).map_err(|error| error.code),
            Err(jsonrpc::ErrorCode::ContentModified)
        );
    }

    /// A change that the session applies after a request took its document gives the workspace
    /// a text that the document's line index wasn't built from. Converting the workspace's
    /// offsets with that index would panic in debug builds and give wrong positions in release
    /// builds, so the request answers `ContentModified` before it converts anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_on_a_document_changed_meanwhile_converts_nothing() {
        let working_directory = tempfile::tempdir().unwrap();
        let (service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let url =
            Uri::from_file_path(working_directory.path().join("document.sql")).expect("a file url");
        let path = session.file_path(&url).unwrap();
        // The end of the new text is inside the second `ä` of the old one.
        session
            .workspace
            .open_file(OpenFileParams {
                project_key: session.project_key(&path),
                path: path.clone(),
                version: 0,
                content: "select 'ää';".to_string(),
            })
            .unwrap();
        session.insert_document(url.clone(), Document::new(0, "select 'ää';"));

        let changed = url.clone();
        let changing = Arc::clone(&session);
        let result = service
            .inner()
            .run_document_request(
                &url,
                move |session, _| {
                    // The didChange of the document, before the request reads the workspace.
                    tokio::runtime::Handle::current()
                        .block_on(handlers::text_document::did_change(
                            &changing,
                            DidChangeTextDocumentParams {
                                text_document: VersionedTextDocumentIdentifier {
                                    uri: changed.clone(),
                                    version: 1,
                                },
                                content_changes: vec![TextDocumentContentChangeEvent {
                                    range: None,
                                    range_length: None,
                                    text: "select 123;".into(),
                                }],
                            },
                        ))
                        .map_err(LspError::from)?;
                    Ok(session.workspace.get_file_content(GetFileContentParams {
                        project_key: session.project_key(&path),
                        path,
                    })?)
                },
                |session, doc, text| {
                    let end = TextSize::try_from(text.len()).expect("a short text");
                    Ok(crate::adapters::to_lsp::position(
                        &doc.line_index,
                        end,
                        session.position_encoding(),
                    )?)
                },
            )
            .await;

        assert_eq!(
            result.map(drop).map_err(|error| error.code),
            Err(jsonrpc::ErrorCode::ContentModified)
        );
    }

    /// A diagnostics run that finishes after a newer one doesn't replace its diagnostics, e.g. one
    /// that started before the linter was disabled and publishes after the refresh without it.
    /// The document is the same, so only the order the runs started in tells them apart.
    #[tokio::test]
    async fn older_diagnostics_runs_dont_replace_newer_ones() {
        let working_directory = tempfile::tempdir().unwrap();
        let (_service, session, socket) = session_in(working_directory.path());
        let (stream, _sink) = socket.split();
        tokio::spawn(stream.for_each(|_| ready(())));
        let path = working_directory.path().join("document.sql");
        let url = Uri::from_file_path(&path).expect("a file url");
        session
            .workspace
            .open_file(OpenFileParams {
                project_key: session.project_key(&path),
                path: PgLSPath::new(&path),
                version: 0,
                content: "drop table t;".to_string(),
            })
            .expect("open_file");
        session.insert_document(url.clone(), Document::new(0, "drop table t;"));
        let document = session.document(&url).expect("the document is open");

        let older = session.next_diagnostics_run();
        session
            .update_diagnostics(url.clone(), DatabaseChecks::Reuse)
            .await
            .expect("the newer run publishes");
        assert!(
            !session
                .publish_run(url.clone(), &document, older, Vec::new())
                .await,
            "the older run replaced the diagnostics of the newer one"
        );
        assert!(
            session
                .publish_run(url, &document, session.next_diagnostics_run(), Vec::new())
                .await,
            "a run that starts after them publishes"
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
        session
            .workspace
            .open_file(OpenFileParams {
                project_key: session.project_key(&document),
                path: PgLSPath::new(&document),
                version: 0,
                content: "select 1;".to_string(),
            })
            .expect("open_file");
        session.insert_document(
            Uri::from_file_path(&document).expect("a file url"),
            Document::new(0, "select 1;"),
        );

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
}
