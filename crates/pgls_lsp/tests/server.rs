#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use anyhow::Context;
use anyhow::Error;
use anyhow::Result;
use anyhow::bail;
use futures::Sink;
use futures::SinkExt;
use futures::Stream;
use futures::StreamExt;
use futures::channel::mpsc::{Receiver, Sender, channel};
use pgls_configuration::Merge;
use pgls_configuration::PartialConfiguration;
use pgls_configuration::StringSet;
use pgls_configuration::database::PartialDatabaseConfiguration;
use pgls_configuration::migrations::{MigrationTool, PartialMigrationsConfiguration};
use pgls_configuration::{PartialLinterConfiguration, PartialTypecheckConfiguration};
use pgls_fs::{ConfigName, MemoryFileSystem, OsFileSystem};
use pgls_lsp::DebounceDurations;
use pgls_lsp::ServerFactory;
use pgls_lsp::testing::{Client, Server, ServerNotification};
use pgls_workspace::DynRef;
use pgls_workspace::workspace::ServerInfo;
use pgls_workspace::workspace::server::{BackoffDurations, Clock, WorkspaceServer};
use pgls_workspace::{Workspace, WorkspaceError};
use serde_json::Value;
use serde_json::json;
use sqlx::Executor;
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tower_lsp_server::jsonrpc;
use tower_lsp_server::jsonrpc::Response;
use tower_lsp_server::ls_types as lsp;
use tower_lsp_server::ls_types::CodeActionContext;
use tower_lsp_server::ls_types::CodeActionParams;
use tower_lsp_server::ls_types::CodeActionResponse;
use tower_lsp_server::ls_types::CompletionParams;
use tower_lsp_server::ls_types::CompletionResponse;
use tower_lsp_server::ls_types::ExecuteCommandParams;
use tower_lsp_server::ls_types::PartialResultParams;
use tower_lsp_server::ls_types::Position;
use tower_lsp_server::ls_types::Range;
use tower_lsp_server::ls_types::TextDocumentPositionParams;
use tower_lsp_server::ls_types::WorkDoneProgressParams;
use tower_lsp_server::ls_types::WorkspaceFolder;
use tower_lsp_server::ls_types::{
    ClientCapabilities, DidChangeConfigurationParams, DidChangeWatchedFilesParams,
    DidChangeWorkspaceFoldersParams, DidCloseTextDocumentParams, FileChangeType, FileEvent,
    PublishDiagnosticsParams, TextDocumentContentChangeEvent, TextDocumentIdentifier, Uri,
    WorkspaceFoldersChangeEvent,
};

/// How long a test waits for a message of the server. A passing test doesn't wait for it, and 5
/// seconds were too short on a loaded machine.
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(60);

/// A client that goes away while requests are still in flight must not take the server down.
/// tower-lsp 0.20 hit an `unreachable!()` once a response was produced after writing to the
/// client had failed (ebkalderon/tower-lsp#413).
#[tokio::test]
async fn client_disconnecting_mid_request_does_not_panic() -> Result<()> {
    let factory = ServerFactory::default();
    let connection = factory.create(None);

    let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
    let (server_write, client_read) = tokio::io::duplex(64);
    // Nobody reads the responses anymore, so the first one the server writes fails.
    drop(client_read);

    let server = tokio::spawn(connection.accept(server_read, server_write));

    // The server answers these with an error since it is not initialized, which is all it takes
    // to have responses ready after the write to the client failed.
    for id in 0..32 {
        let body =
            json!({ "jsonrpc": "2.0", "id": id, "method": "textDocument/hover", "params": {} })
                .to_string();
        let message = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        client_write.write_all(message.as_bytes()).await?;
    }
    drop(client_write);

    tokio::time::timeout(NOTIFICATION_TIMEOUT, server)
        .await
        .context("the server did not stop after the client disconnected")?
        .context("the server panicked after the client disconnected")?;

    Ok(())
}

/// The `pgls/*` methods that write files don't write the file of a document that the client has
/// open, which only the session's steps write, and write it again once the document is closed.
#[tokio::test]
async fn workspace_methods_dont_write_open_documents() -> Result<()> {
    use pgls_fs::PgLSPath;
    use pgls_workspace::workspace::{
        ChangeFileParams, CloseFileParams, GetFileContentParams, OpenFileParams, OpenFileResult,
        ProjectKey,
    };

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(MemoryFileSystem::default())))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));
    server.initialize().await?;
    server.initialized().await?;
    server.open_document("select 1;").await?;

    let project_key = ProjectKey::default();
    let path = PgLSPath::new(Server::uri("document.sql").to_file_path().unwrap());
    let open = OpenFileParams {
        project_key,
        path: path.clone(),
        content: "select 2;".into(),
        version: 7,
    };
    let change = ChangeFileParams {
        project_key,
        path: path.clone(),
        version: 7,
        content: "select 2;".into(),
    };
    let close = CloseFileParams {
        project_key,
        path: path.clone(),
    };
    let content = GetFileContentParams {
        project_key,
        path: path.clone(),
        generation: None,
    };
    let refused = |response: Option<Response>| {
        let error = response.and_then(|response| response.into_parts().1.err());
        error.is_some_and(|error| error.message.contains("is protected"))
    };

    let opened = server.send_request("pgls/open_file", "open", &open).await?;
    assert!(refused(opened.await?));
    let changed = server
        .send_request("pgls/change_file", "change", &change)
        .await?;
    assert!(refused(changed.await?));
    let closed = server
        .send_request("pgls/close_file", "close", &close)
        .await?;
    assert!(refused(closed.await?));
    let text: Option<String> = server
        .request("pgls/get_file_content", "content", &content)
        .await?;
    assert_eq!(text.as_deref(), Some("select 1;"));

    server.close_document().await?;
    server
        .request::<_, OpenFileResult>("pgls/open_file", "reopen", &open)
        .await?;
    let text: Option<String> = server
        .request("pgls/get_file_content", "reopened", &content)
        .await?;
    assert_eq!(text.as_deref(), Some("select 2;"));
    server
        .request::<_, ()>("pgls/close_file", "reclose", &close)
        .await?;

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_database_connection(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_document("select unknown from public.users; ")
        .await?;

    // in this test, we want to ensure a database connection is established and the snapshot is
    // loaded. This is the case when the server sends typecheck diagnostics for the query above.
    // so we wait for diagnostics to be sent.
    let notification = tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(msg)) => {
                    if msg.diagnostics.iter().any(is_database_backed) {
                        return true;
                    }
                }
                _ => continue,
            }
        }
    })
    .await
    .is_ok();

    assert!(notification, "expected diagnostics for unknown column");

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// Two changes within the debounce publish the diagnostics of the second change only. The test
/// waits until the server is idle on the real clock, then reads every diagnostics it published.
#[tokio::test]
async fn diagnostics_are_debounced() -> Result<()> {
    // Long enough that the second change comes within the debounce of the first.
    let debounce = Duration::from_secs(1);
    let factory = ServerFactory::default().with_debounce(DebounceDurations {
        diagnostics_min: debounce,
        diagnostics_max: debounce,
        ..DebounceDurations::default()
    });
    let mut fs = MemoryFileSystem::default();
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;
    server.open_document("select 1;\n").await?;
    let opened = server.wait_until_idle(IDLE_TIMEOUT).await?;
    receive_diagnostics(&mut receiver, opened.diagnostics_published).await?;

    let start = Instant::now();
    server.replace_document(1, "select 2;\n").await?;
    server.replace_document(2, "select 3;\n").await?;
    let changed = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let published = receive_diagnostics(
        &mut receiver,
        changed.diagnostics_published - opened.diagnostics_published,
    )
    .await?;
    let versions: Vec<_> = published.iter().map(|params| params.version).collect();
    assert_eq!(versions, [Some(2)]);
    assert!(start.elapsed() >= debounce);

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// How long a test waits for the server to become idle.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Receives the next `count` diagnostics, skipping the other notifications.
async fn receive_diagnostics(
    receiver: &mut Receiver<ServerNotification>,
    count: u64,
) -> Result<Vec<PublishDiagnosticsParams>> {
    let mut published = Vec::new();
    while (published.len() as u64) < count {
        match tokio::time::timeout(IDLE_TIMEOUT, receiver.next()).await? {
            Some(ServerNotification::PublishDiagnostics(params)) => published.push(params),
            Some(_) => {}
            None => bail!("the server closed the connection"),
        }
    }
    Ok(published)
}

/// The type check error below can only be produced with a database connection and the schema of the
/// test database.
fn is_database_backed(diagnostic: &lsp::Diagnostic) -> bool {
    matches!(
        &diagnostic.code,
        Some(lsp::NumberOrString::String(code)) if code == "lint/unknownColumn"
    )
}

/// Drops every notification that is already queued, so that a later assertion cannot be satisfied
/// by a stale one.
fn drain_notifications(receiver: &mut Receiver<ServerNotification>) {
    while receiver.try_recv().is_ok() {}
}

/// Waits for the diagnostics of the given document version.
async fn wait_for_diagnostics(
    receiver: &mut Receiver<ServerNotification>,
    version: i32,
) -> Result<PublishDiagnosticsParams> {
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(params))
                    if params.version == Some(version) =>
                {
                    return Ok(params);
                }
                Some(_) => {}
                None => bail!("the server closed the connection"),
            }
        }
    })
    .await
    .with_context(|| format!("timed out waiting for diagnostics of version {version}"))?
}

/// The configuration file has neither a `db` nor a `typecheck` section and there is no environment
/// configuration, so the client override layer is the only thing that can enable database features
/// here — and clearing it has to disable them again.
#[pgls_test_utils::db_test]
async fn client_configuration_overrides_are_sticky_and_clearable(test_db: PgPool) -> Result<()> {
    const STATEMENT: &str = "select unknown from public.users;";

    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        "{}".to_string(),
    );

    test_db
        .execute(
            r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#,
        )
        .await
        .expect("Failed to setup test database");

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.open_document(STATEMENT).await?;

    let options = test_db.connect_options();
    server
        .set_configuration_overrides(json!({
            "overrides": {
                "db": {
                    "host": options.get_host(),
                    "port": options.get_port(),
                    "username": "postgres",
                    "password": "postgres",
                    "database": options.get_database().unwrap(),
                }
            }
        }))
        .await?;

    // The request acknowledged the overrides, and they reached the workspace: the diagnostic below
    // requires a connection to the test database.
    let connected = tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(params)) => {
                    if params.diagnostics.iter().any(is_database_backed) {
                        return true;
                    }
                }
                Some(ServerNotification::ShowMessage(_)) => {}
                Some(ServerNotification::Refresh(_)) => {}
                None => return false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        connected,
        "expected a database-backed diagnostic after setting the configuration overrides"
    );

    // A configuration reload carries no client configuration, but the sticky layer survives it.
    drain_notifications(&mut receiver);
    server.change_watched_configuration_file().await?;
    // The reload refreshes the diagnostics of the open document.
    wait_for_diagnostics(&mut receiver, 0).await?;
    drain_notifications(&mut receiver);
    server.replace_document(1, STATEMENT).await?;
    assert!(
        wait_for_diagnostics(&mut receiver, 1)
            .await?
            .diagnostics
            .iter()
            .any(is_database_backed),
        "the overrides should have survived a configuration reload"
    );

    // Clearing them falls back to the configuration file, which has no database at all.
    server
        .set_configuration_overrides(json!({ "overrides": null }))
        .await?;
    drain_notifications(&mut receiver);
    server.replace_document(2, STATEMENT).await?;
    assert!(
        !wait_for_diagnostics(&mut receiver, 2)
            .await?
            .diagnostics
            .iter()
            .any(is_database_backed),
        "clearing the overrides should have disabled the database features again"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[tokio::test]
async fn server_shutdown() -> Result<()> {
    let factory = ServerFactory::default();
    let (service, client) = factory.create(None).into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    let cancellation = factory.cancellation();
    let cancellation = cancellation.notified();

    // this is called when `postgres-language-server stop` is run by the user
    server.pgls_shutdown().await?;

    cancellation.await;

    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_completions(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_document("alter table appointment alter column end_time drop not null;\n")
        .await?;

    server
        .change_document(
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 24,
                    },
                    end: Position {
                        line: 0,
                        character: 24,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    let res = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 25,
                },
            },
        })
        .await?;

    let list = match res.context("expected a completion response")? {
        CompletionResponse::List(l) => l,
        other => bail!("expected CompletionResponse::List, got {other:?}"),
    };

    assert!(!list.items.is_empty(), "expected completion items");
    assert!(!list.is_incomplete, "result should not be truncated");

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// A server with the database configuration `db`, with `document.sql` open.
async fn server_with_database(
    db: PartialDatabaseConfiguration,
    text: &str,
) -> Result<(Server, tokio::task::JoinHandle<Result<()>>)> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(db),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;
    server.open_document(text).await?;

    Ok((server, reader))
}

/// The plain text of the hover at `position` in `document.sql`.
async fn hover_text(server: &mut Server, position: Position) -> Result<String> {
    let hover: Option<lsp::Hover> = server
        .request(
            "textDocument/hover",
            "hover",
            lsp::HoverParams {
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: Server::uri("document.sql"),
                    },
                    position,
                },
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
        )
        .await?;
    match hover.context("expected a hover")?.contents {
        lsp::HoverContents::Markup(content) => Ok(content.value),
        contents => bail!("expected plain text, got {contents:?}"),
    }
}

/// A query that fails on a working connection isn't reported as a connection failure: hover says
/// why the schema couldn't be loaded.
#[pgls_test_utils::db_test]
async fn hover_reports_why_the_schema_could_not_be_loaded(test_db: PgPool) -> Result<()> {
    // The server's connections run as `test_login`, a role of the test migrations that isn't a
    // superuser. Both settings belong to the test's own database, which is dropped afterwards, so
    // no role or privilege outlives the test.
    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    test_db
        .execute(sqlx::AssertSqlSafe(format!(
            r#"
                revoke select on pg_catalog.pg_proc from public;
                alter database "{database}" set role = 'test_login';
                "#
        )))
        .await?;

    let (mut server, reader) = server_with_database(
        PartialDatabaseConfiguration {
            database: Some(database),
            ..Default::default()
        },
        "select 1;\n",
    )
    .await?;

    let text = hover_text(&mut server, Position::new(0, 7)).await?;
    assert!(
        text.starts_with("Cannot load the database schema: permission denied for table pg_proc"),
        "unexpected hover: {text}"
    );

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Go to definition and find references on a variable of a PL/pgSQL function.
#[pgls_test_utils::db_test]
async fn definition_and_references_of_plpgsql_variables(test_db: PgPool) -> Result<()> {
    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let text = "create function f(a int) returns int language plpgsql as $$
declare
  total int := a;
begin
  total := total * 2;
  return total + 1;
end $$;
";
    let (mut server, reader) = server_with_database(
        PartialDatabaseConfiguration {
            database: Some(database),
            ..Default::default()
        },
        text,
    )
    .await?;
    let uri = Server::uri("document.sql");
    let at = |position| TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        position,
    };
    let location = |line, start, end| {
        lsp::Location::new(
            uri.clone(),
            Range::new(Position::new(line, start), Position::new(line, end)),
        )
    };

    // On `total` in `return total + 1`, and on the target of `total := total * 2`.
    for position in [Position::new(5, 10), Position::new(4, 3)] {
        let definition: Option<Option<lsp::GotoDefinitionResponse>> = server
            .request(
                "textDocument/definition",
                "definition",
                lsp::GotoDefinitionParams {
                    text_document_position_params: at(position),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                },
            )
            .await?;
        assert_eq!(
            definition,
            Some(Some(lsp::GotoDefinitionResponse::Array(vec![location(
                2, 2, 7
            )])))
        );
    }

    // On the declaration of `total`.
    let references: Option<Option<Vec<lsp::Location>>> = server
        .request(
            "textDocument/references",
            "references",
            lsp::ReferenceParams {
                text_document_position: at(Position::new(2, 3)),
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: lsp::ReferenceContext {
                    include_declaration: true,
                },
            },
        )
        .await?;
    assert_eq!(
        references,
        Some(Some(vec![
            location(2, 2, 7),
            location(4, 2, 7),
            location(4, 11, 16),
            location(5, 9, 14)
        ]))
    );

    // `f` is no variable, but the label of the function's parameters, so it is its own
    // definition.
    let definition: Option<Option<lsp::GotoDefinitionResponse>> = server
        .request(
            "textDocument/definition",
            "definition",
            lsp::GotoDefinitionParams {
                text_document_position_params: at(Position::new(0, 16)),
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
            },
        )
        .await?;
    assert_eq!(
        definition,
        Some(Some(lsp::GotoDefinitionResponse::Array(vec![location(
            0, 16, 17
        )])))
    );

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_inlay_hints(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute(
            "create function make_point(x int, y int) returns int language sql as 'select x + y';",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_document("select 1;\nselect make_point(1, y => 2);\n")
        .await?;

    let hints: Option<Vec<lsp::InlayHint>> = server
        .request(
            "textDocument/inlayHint",
            "inlay_hints",
            lsp::InlayHintParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                range: Range {
                    start: Position::new(0, 0),
                    end: Position::new(2, 0),
                },
            },
        )
        .await?;

    let hints = hints.context("expected inlay hints")?;
    assert_eq!(hints.len(), 1, "expected one hint, got {hints:?}");
    assert_eq!(hints[0].position, Position::new(1, 18));
    assert!(matches!(&hints[0].label, lsp::InlayHintLabel::String(label) if label == "x:"));
    assert_eq!(hints[0].kind, Some(lsp::InlayHintKind::PARAMETER));

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_semantic_tokens(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute("create table people (id int, name text);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_document("select 1;\nselect name, now() from public.people;\n")
        .await?;

    let tokens: Option<lsp::SemanticTokensResult> = server
        .request(
            "textDocument/semanticTokens/full",
            "semantic_tokens",
            lsp::SemanticTokensParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: lsp::PartialResultParams::default(),
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
            },
        )
        .await?;

    let Some(lsp::SemanticTokensResult::Tokens(tokens)) = tokens else {
        bail!("expected semantic tokens, got {tokens:?}");
    };
    let token =
        |delta_line, delta_start, length, token_type, token_modifiers_bitset| lsp::SemanticToken {
            delta_line,
            delta_start,
            length,
            token_type,
            token_modifiers_bitset,
        };
    assert_eq!(
        tokens.data,
        vec![
            // `name`, a property.
            token(1, 7, 4, 2, 0),
            // `now`, a function of `pg_catalog`.
            token(0, 6, 3, 3, 1),
            // `public`, a namespace, and `people`, a class.
            token(0, 11, 6, 0, 0),
            token(0, 7, 6, 1, 0),
        ]
    );

    // A range that ends past the end of the document still gets the tokens.
    let in_range: Option<lsp::SemanticTokensRangeResult> = server
        .request(
            "textDocument/semanticTokens/range",
            "semantic_tokens_range",
            lsp::SemanticTokensRangeParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: lsp::PartialResultParams::default(),
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                range: Range {
                    start: Position::new(0, 0),
                    end: Position::new(5, 0),
                },
            },
        )
        .await?;
    let Some(lsp::SemanticTokensRangeResult::Tokens(in_range)) = in_range else {
        bail!("expected semantic tokens, got {in_range:?}");
    };
    assert_eq!(in_range.data, tokens.data);

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// A request that the client cancels while the server works on it answers `RequestCancelled`,
/// and the server answers the next requests.
#[pgls_test_utils::db_test]
async fn cancelled_requests_answer_request_cancelled(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute("create table people (id int, name text);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        // Only the semantic tokens take long: the diagnostics that opening the file computes
        // stay short.
        linter: Some(PartialLinterConfiguration {
            enabled: Some(false),
            ..Default::default()
        }),
        typecheck: Some(PartialTypecheckConfiguration {
            enabled: Some(false),
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    // The semantic tokens of every statement of a long file take seconds the first time.
    let statements = 2_000;
    server
        .open_document("select 1;\nselect name, now() from public.people;\n".repeat(statements / 2))
        .await?;
    let tokens_params = || lsp::SemanticTokensParams {
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: lsp::PartialResultParams::default(),
        text_document: TextDocumentIdentifier {
            uri: Server::uri("document.sql"),
        },
    };

    let request = tokio::spawn(
        server
            .send_request(
                "textDocument/semanticTokens/full",
                "cancelled",
                tokens_params(),
            )
            .await?,
    );
    // Let the server start working on it: the test runs on one thread, so the spawned request
    // only makes progress while this task yields. A timed wait would let a fast machine finish
    // the request before it is cancelled.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(
        !request.is_finished(),
        "the request took less than the wait"
    );
    server.cancel_request("cancelled").await?;

    let response = tokio::time::timeout(NOTIFICATION_TIMEOUT, request)
        .await
        .context("the cancelled request didn't answer")??
        .context("the cancelled request")?
        .context("a response to the cancelled request")?;
    let (id, body) = response.into_parts();
    assert_eq!(id, jsonrpc::Id::String("cancelled".into()));
    let Err(error) = body else {
        bail!("expected the request to be cancelled, got {body:?}");
    };
    assert_eq!(error.code, jsonrpc::ErrorCode::RequestCancelled);

    // The server still answers, with the tokens of every statement.
    let tokens: Option<lsp::SemanticTokensResult> = server
        .request(
            "textDocument/semanticTokens/full",
            "semantic_tokens",
            tokens_params(),
        )
        .await?;
    let Some(lsp::SemanticTokensResult::Tokens(tokens)) = tokens else {
        bail!("expected semantic tokens, got {tokens:?}");
    };
    // `name`, `now`, `public` and `people` in each query.
    assert_eq!(tokens.data.len(), statements / 2 * 4);

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_completions_is_incomplete_when_truncated(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    // Create 55 tables — more than pgls_completions::LIMIT (50)
    // so table-name completions at "select * from " will exceed the limit
    // and be truncated.
    let setup = r#"
        do $$
        begin
            for i in 0..54 loop
                execute format('create table public.t%s (id int);', lpad(i::text, 3, '0'));
            end loop;
        end
        $$;
    "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    server.open_document("select * from t\n").await?;

    let res = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 15,
                },
            },
        })
        .await?;

    let list = match res.context("expected a completion response")? {
        CompletionResponse::List(l) => l,
        other => bail!("expected CompletionResponse::List, got {other:?}"),
    };

    assert_eq!(
        list.items.len(),
        pgls_completions::LIMIT,
        "items should be truncated to LIMIT"
    );
    assert!(
        list.is_incomplete,
        "is_incomplete must be true when results are truncated at LIMIT"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[tokio::test]
async fn test_completions_is_complete_when_no_db_configured() -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    // No DB connection configured.
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    server.open_document("select * from users\n").await?;

    let res = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 14,
                },
            },
        })
        .await?;

    let list = match res.context("expected a completion response")? {
        CompletionResponse::List(l) => l,
        other => bail!("expected CompletionResponse::List, got {other:?}"),
    };

    assert!(
        list.items.is_empty(),
        "expected no items without a DB connection, got {}",
        list.items.len()
    );
    assert!(
        !list.is_incomplete,
        "is_incomplete must be false when items is empty due to no DB being configured (0 != LIMIT)"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_issue_271(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_document("CREATE COLLATION ignore_accent_case (provider = icu, deterministic = false, locale = 'und-u-ks-level1');\n\n-- CREATE OR REPLACE FUNCTION\n--     add_one(integer)\n-- RETURNS\n--     integer\n-- AS\n--     'add_one.so', 'add_one'\n-- LANGUAGE\n--     C \n-- STRICT;\n\n\nSELECT pwhash, FROM users;")
        .await?;

    server
        .change_document(
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 13,
                    },
                    end: Position {
                        line: 13,
                        character: 14,
                    },
                }),
                range_length: Some(0),
                text: "".to_string(),
            }],
        )
        .await?;

    server
        .change_document(
            1,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 13,
                    },
                    end: Position {
                        line: 13,
                        character: 13,
                    },
                }),
                range_length: Some(0),
                text: ",".to_string(),
            }],
        )
        .await?;

    server
        .change_document(
            2,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 14,
                    },
                    end: Position {
                        line: 13,
                        character: 14,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    server
        .change_document(
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 15,
                    },
                    end: Position {
                        line: 13,
                        character: 15,
                    },
                }),
                range_length: Some(0),
                text: "county_name".to_string(),
            }],
        )
        .await?;

    server
        .change_document(
            4,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 13,
                    },
                    end: Position {
                        line: 13,
                        character: 26,
                    },
                }),
                range_length: Some(13),
                text: "".to_string(),
            }],
        )
        .await?;

    server
        .change_document(
            5,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 13,
                        character: 13,
                    },
                    end: Position {
                        line: 13,
                        character: 13,
                    },
                }),
                range_length: Some(0),
                text: ",".to_string(),
            }],
        )
        .await?;

    // crashes with range end index 37 out of range for slice of length 26
    let res = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 13,
                    character: 14,
                },
            },
        })
        .await?;

    assert!(res.is_some());

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// An invalid connection string disables the database features with a warning instead of crashing
/// the server, on every configuration transition.
#[tokio::test]
async fn invalid_connection_string_warns_instead_of_crashing() -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        "{}".to_string(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.open_document("select 1 from;").await?;
    drain_notifications(&mut receiver);

    async fn wait_for_warning(receiver: &mut Receiver<ServerNotification>) -> Option<String> {
        tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
            loop {
                match receiver.next().await {
                    Some(ServerNotification::ShowMessage(params))
                        if params.typ == lsp::MessageType::WARNING =>
                    {
                        return Some(params.message);
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    server
        .set_configuration_overrides(json!({
            "overrides": {
                "db": { "connectionString": "postgres://postgres:hunter2@localhost:not-a-port/postgres" }
            }
        }))
        .await?;

    let warning = wait_for_warning(&mut receiver)
        .await
        .expect("expected a warning about the connection string");
    assert_eq!(
        warning,
        "Invalid `db.connectionString`: invalid port number. Expected a URL like `postgres://user:password@host:5432/database`. Database features are disabled."
    );

    // A reload with the invalid connection string warns again, and the server keeps working.
    server.change_watched_configuration_file().await?;
    assert!(wait_for_warning(&mut receiver).await.is_some());

    server.replace_document(1, "select 1 from;").await?;
    let diagnostics = wait_for_diagnostics(&mut receiver, 1).await?;
    assert!(
        diagnostics
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("syntax error")),
        "{diagnostics:?}"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// A server whose configuration allows executing statements against `test_db`.
fn statement_execution_server(test_db: &PgPool) -> Server {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let host = test_db.connect_options().get_host().to_string();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(database),
            allow_statement_executions_against: Some(StringSet::from_iter([format!("{host}/*")])),
            host: Some(host),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    tokio::spawn(Client::run(stream, sink, sender));

    server
}

/// Runs the `pgls.executeStatement` command of the statement at `position`.
async fn execute_statement_at(
    server: &mut Server,
    doc_url: &Uri,
    position: Position,
) -> Result<Option<Value>> {
    let params = execute_statement_command(server, doc_url, position).await?;
    let result = server
        .request::<ExecuteCommandParams, Option<Value>>(
            "workspace/executeCommand",
            "_execStmt",
            params,
        )
        .await?;

    Ok(result.flatten())
}

/// The `pgls.executeStatement` command of the statement at `position`.
async fn execute_statement_command(
    server: &mut Server,
    doc_url: &Uri,
    position: Position,
) -> Result<ExecuteCommandParams> {
    let code_actions_response = server
        .request::<CodeActionParams, CodeActionResponse>(
            "textDocument/codeAction",
            "_code_action",
            CodeActionParams {
                text_document: TextDocumentIdentifier {
                    uri: doc_url.clone(),
                },
                range: Range {
                    start: position,
                    end: position,
                },
                context: CodeActionContext::default(),
                partial_result_params: PartialResultParams::default(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
        )
        .await?
        .unwrap();

    let exec_statement_command: (String, Vec<Value>) = code_actions_response
        .iter()
        .find_map(|action_or_cmd| match action_or_cmd {
            lsp::CodeActionOrCommand::CodeAction(code_action) => {
                let command = code_action.command.as_ref();
                if command.is_some_and(|cmd| &cmd.command == "pgls.executeStatement") {
                    let command = command.unwrap();
                    let arguments = command.arguments.as_ref().unwrap().clone();
                    Some((command.command.clone(), arguments))
                } else {
                    None
                }
            }

            _ => None,
        })
        .expect("Did not find executeStatement command!");

    Ok(ExecuteCommandParams {
        command: exec_statement_command.0,
        arguments: exec_statement_command.1,
        ..Default::default()
    })
}

#[pgls_test_utils::db_test]
async fn test_execute_statement(test_db: PgPool) -> Result<()> {
    let mut server = statement_execution_server(&test_db);

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    let users_tbl_exists = async || {
        sqlx::query_scalar::<_, bool>(
            r#"
            select exists (
                select 1
                from pg_catalog.pg_tables
                where tablename = 'users'
            )
        "#,
        )
        .fetch_one(&test_db.clone())
        .await
        .unwrap()
    };

    assert!(
        !(users_tbl_exists().await),
        "The user table shouldn't exist at this point."
    );

    let doc_content = r#"
        create table users (
            id serial primary key,
            name text,
            email text
        );
    "#;

    let doc_url = Server::uri("test.sql");

    server
        .open_named_document(doc_content.to_string(), doc_url.clone(), "sql")
        .await?;

    // Just somewhere within the statement.
    let result = execute_statement_at(&mut server, &doc_url, Position::new(3, 7)).await?;

    assert_eq!(
        result,
        Some(json!({
            "message": "Successfully executed statement. Rows affected: 0",
            "columns": [],
            "rows": [],
            "truncated": false,
            "rowsAffected": 0,
        }))
    );

    assert!(
        users_tbl_exists().await,
        "Users table did not exists even though it should've been created by the workspace/executeStatement command."
    );

    server.shutdown().await?;

    Ok(())
}

#[pgls_test_utils::db_test]
async fn execute_statement_returns_the_postgres_error_at_its_position(
    test_db: PgPool,
) -> Result<()> {
    let mut server = statement_execution_server(&test_db);

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    let doc_url = Server::uri("test.sql");
    server
        .open_named_document(
            "select 1;\nselect 'ä' as a, missing_column from pg_class;\n",
            doc_url.clone(),
            "sql",
        )
        .await?;

    let result = execute_statement_at(&mut server, &doc_url, Position::new(1, 3)).await?;

    // The position counts UTF-16 code units, the default position encoding.
    assert_eq!(
        result,
        Some(json!({
            "message": "Statement failed: column \"missing_column\" does not exist",
            "columns": [],
            "rows": [],
            "truncated": false,
            "error": {
                "message": "column \"missing_column\" does not exist",
                "code": "42703",
                "position": { "line": 1, "character": 17 },
            },
        }))
    );

    // The error does not take the database offline.
    let result = execute_statement_at(&mut server, &doc_url, Position::new(0, 3)).await?;
    assert_eq!(
        result.as_ref().and_then(|result| result.get("rows")),
        Some(&json!([["1"]]))
    );

    server.shutdown().await?;

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_lint_fix_code_actions(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let host = test_db.connect_options().get_host().to_string();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(database),
            host: Some(host),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    let users_tbl_exists = async || {
        sqlx::query_scalar::<_, bool>(
            r#"
            select exists (
                select 1
                from pg_catalog.pg_tables
                where tablename = 'users'
            )
        "#,
        )
        .fetch_one(&test_db.clone())
        .await
        .unwrap()
    };

    assert!(
        !(users_tbl_exists().await),
        "The user table shouldn't exist at this point."
    );

    let doc_content = "reindex index my_index;";
    let doc_url = Server::uri("test.sql");
    server
        .open_named_document(doc_content.to_string(), doc_url.clone(), "sql")
        .await?;

    let code_actions_response = server
        .request::<CodeActionParams, CodeActionResponse>(
            "textDocument/codeAction",
            "_code_action",
            CodeActionParams {
                text_document: TextDocumentIdentifier {
                    uri: doc_url.clone(),
                },
                range: Range {
                    start: Position::new(0, 3),
                    end: Position::new(0, 3),
                },
                context: CodeActionContext::default(),
                partial_result_params: PartialResultParams::default(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
        )
        .await?
        .unwrap();

    let actions: Vec<lsp::CodeAction> = code_actions_response
        .into_iter()
        .filter_map(|action| match action {
            lsp::CodeActionOrCommand::CodeAction(action) => Some(action),
            lsp::CodeActionOrCommand::Command(_) => None,
        })
        .collect();

    let fix = actions
        .iter()
        .find(|action| action.title == "Add CONCURRENTLY")
        .expect("expected a fix for requireConcurrentReindex");
    // Without section markers, we don't know whether the statement runs in a transaction, so
    // the fix is unsafe.
    assert_eq!(fix.is_preferred, None);
    let edits = &fix.edit.as_ref().unwrap().changes.as_ref().unwrap()[&doc_url];
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, " concurrently");
    assert_eq!(edits[0].range.start, Position::new(0, 13));

    let suppression = actions
        .iter()
        .find(|action| action.title == "Suppress rule requireConcurrentReindex for this statement")
        .expect("expected a suppression action");
    let edits = &suppression.edit.as_ref().unwrap().changes.as_ref().unwrap()[&doc_url];
    assert_eq!(
        edits[0].new_text,
        "-- pgls-ignore requireConcurrentReindex\n"
    );
    assert_eq!(edits[0].range.start, Position::new(0, 0));

    // Only the kinds in `context.only`, e.g. when the editor asks for quick fixes.
    for (only, expected) in [
        (
            lsp::CodeActionKind::QUICKFIX,
            vec![
                "Add CONCURRENTLY",
                "Suppress rule requireConcurrentReindex for this statement",
            ],
        ),
        (lsp::CodeActionKind::SOURCE_FIX_ALL, vec![]),
    ] {
        let titles: Vec<String> = server
            .request::<CodeActionParams, CodeActionResponse>(
                "textDocument/codeAction",
                "_code_action",
                CodeActionParams {
                    text_document: TextDocumentIdentifier {
                        uri: doc_url.clone(),
                    },
                    range: Range {
                        start: Position::new(0, 3),
                        end: Position::new(0, 3),
                    },
                    context: CodeActionContext {
                        only: Some(vec![only.clone()]),
                        ..Default::default()
                    },
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await?
            .unwrap_or_default()
            .into_iter()
            .map(|action| match action {
                lsp::CodeActionOrCommand::CodeAction(action) => action.title,
                lsp::CodeActionOrCommand::Command(command) => command.title,
            })
            .collect();
        assert_eq!(titles, expected, "{only:?}");
    }

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_expand_star_code_action(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute("create table star_users (id int, name text);")
        .await?;

    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let host = test_db.connect_options().get_host().to_string();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(database),
            host: Some(host),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    let doc_content = "select * from star_users;";
    let doc_url = Server::uri("test.sql");
    server
        .open_named_document(doc_content.to_string(), doc_url.clone(), "sql")
        .await?;

    let code_actions_response = server
        .request::<CodeActionParams, CodeActionResponse>(
            "textDocument/codeAction",
            "_code_action",
            CodeActionParams {
                text_document: TextDocumentIdentifier {
                    uri: doc_url.clone(),
                },
                range: Range {
                    start: Position::new(0, 7),
                    end: Position::new(0, 7),
                },
                context: CodeActionContext::default(),
                partial_result_params: PartialResultParams::default(),
                work_done_progress_params: WorkDoneProgressParams::default(),
            },
        )
        .await?
        .unwrap();

    let action = code_actions_response
        .into_iter()
        .find_map(|action| match action {
            lsp::CodeActionOrCommand::CodeAction(action)
                if action.title == "Expand `*` into its columns" =>
            {
                Some(action)
            }
            _ => None,
        })
        .expect("expected the expand star action");
    assert_eq!(
        action.kind,
        Some(lsp::CodeActionKind::from("refactor.rewrite.pgls"))
    );
    assert_eq!(action.is_preferred, None);
    let edits = &action.edit.as_ref().unwrap().changes.as_ref().unwrap()[&doc_url];
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].new_text, "id, name");
    assert_eq!(
        edits[0].range,
        Range {
            start: Position::new(0, 7),
            end: Position::new(0, 8),
        }
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn cancel_request_cancels_the_executed_statement(test_db: PgPool) -> Result<()> {
    let mut server = statement_execution_server(&test_db);

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    let doc_url = Server::uri("test.sql");
    server
        .open_named_document("select pg_sleep(30);", doc_url.clone(), "sql")
        .await?;
    let params = execute_statement_command(&mut server, &doc_url, Position::new(0, 3)).await?;

    let sleeping = async || {
        sqlx::query_scalar::<_, i64>(
            "select count(*) from pg_stat_activity where state = 'active' and query like '%pg_sleep(30)%' and pid <> pg_backend_pid()",
        )
        .fetch_one(&test_db)
        .await
        .unwrap()
    };

    // The executed statement runs on a blocking thread, so the server handles the cancel
    // request while it waits for the database.
    let execution = tokio::spawn(
        server
            .send_request("workspace/executeCommand", "exec", params)
            .await?,
    );
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        while sleeping().await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("the statement did not start")?;

    server
        .notify(
            "$/cancelRequest",
            lsp::CancelParams {
                id: lsp::NumberOrString::String("exec".into()),
            },
        )
        .await?;

    let response = execution.await??.unwrap();
    assert_eq!(
        response.error().map(|error| error.code),
        Some(tower_lsp_server::jsonrpc::ErrorCode::RequestCancelled)
    );

    // The database cancels the statement as well.
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        while sleeping().await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("the statement still runs")?;

    server.shutdown().await?;

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_invalidate_snapshot(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let host = test_db.connect_options().get_host().to_string();

    // Setup: Create a table with only id column (no name column yet)
    let setup = r#"
        create table public.users (
            id serial primary key
        );
    "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(database),
            host: Some(host),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    // Open a document to get completions from
    let doc_content = "select  from public.users;";
    server.open_document(doc_content).await?;

    // Get completions before adding the column - 'name' should NOT be present
    let completions_before = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 7,
                },
            },
        })
        .await?
        .unwrap();

    let items_before = match completions_before {
        CompletionResponse::Array(ref a) => a,
        CompletionResponse::List(ref l) => &l.items,
    };

    let has_name_before = items_before.iter().any(|item| {
        item.label == "name"
            && item.label_details.as_ref().is_some_and(|d| {
                d.description
                    .as_ref()
                    .is_some_and(|desc| desc.contains("public.users"))
            })
    });

    assert!(
        !has_name_before,
        "Column 'name' should not be in completions before it's added to the table"
    );

    // Add the missing column to the database
    let alter_table = r#"
        alter table public.users
        add column name text;
    "#;

    test_db
        .execute(alter_table)
        .await
        .expect("Failed to add column to table");

    // Invalidate the schemas loaded from database connections
    server
        .request::<_, ()>(
            "pgls/invalidate_snapshot",
            "_invalidate_cache",
            serde_json::json!({ "scope": "connections" }),
        )
        .await?;

    // The documents are checked again, which loads the new catalog.
    server.wait_until_idle(IDLE_TIMEOUT).await?;

    // Get completions after invalidating cache - 'name' should NOW be present
    let completions_after = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 7,
                },
            },
        })
        .await?
        .unwrap();

    let items_after = match completions_after {
        CompletionResponse::Array(ref a) => a,
        CompletionResponse::List(ref l) => &l.items,
    };

    let has_name_after = items_after.iter().any(|item| {
        item.label == "name"
            && item.label_details.as_ref().is_some_and(|d| {
                d.description
                    .as_ref()
                    .is_some_and(|desc| desc.contains("public.users"))
            })
    });

    assert!(
        has_name_after,
        "Column 'name' should be in completions after the snapshot is invalidated"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// The edit of a completion contains the cursor, also when it follows the closing quote of a
/// quoted name: the edit replaces the closing quote too. Positions are UTF-16, so the multibyte
/// `ä` moves the bytes but not the characters.
#[pgls_test_utils::db_test]
async fn test_completion_edit_contains_cursor_after_closing_quote(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let database = test_db
        .connect_options()
        .get_database()
        .unwrap()
        .to_string();
    let host = test_db.connect_options().get_host().to_string();

    test_db
        .execute("create table public.users (name bool);")
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(database),
            host: Some(host),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    for (uri, literal) in [
        (Server::uri("ascii.sql"), "'e'"),
        (Server::uri("multibyte.sql"), "'ä'"),
    ] {
        let text = format!(r#"select {literal}, "na" from users"#);
        server
            .open_named_document(text.as_str(), uri.clone(), "sql")
            .await?;

        // The cursor follows `"na"`.
        let cursor = text.find(" from").unwrap();
        let character = u32::try_from(text[..cursor].encode_utf16().count()).unwrap();
        let position = Position { line: 0, character };

        let completions = server
            .get_completion(CompletionParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: None,
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position,
                },
            })
            .await?
            .context("no completions")?;
        let items = match completions {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        };

        let item = items
            .iter()
            .find(|item| item.label == "name")
            .with_context(|| format!("no completion for `name` in {text}"))?;
        let Some(lsp::CompletionTextEdit::Edit(edit)) = &item.text_edit else {
            bail!("no edit for `name` in {text}: {item:?}");
        };

        assert!(
            edit.range.start <= position && position <= edit.range.end,
            "{text}: the edit {:?} doesn't contain the cursor {position:?}",
            edit.range
        );

        // Apply the edit to the line, by UTF-16 positions.
        let byte = |character: u32| {
            let mut units = 0;
            text.char_indices()
                .find(|(_, c)| {
                    let before = units;
                    units += c.len_utf16() as u32;
                    before >= character
                })
                .map_or(text.len(), |(byte, _)| byte)
        };
        let edited = format!(
            "{}{}{}",
            &text[..byte(edit.range.start.character)],
            edit.new_text,
            &text[byte(edit.range.end.character)..]
        );
        assert_eq!(edited, format!(r#"select {literal}, "name" from users"#));
    }

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_issue_281(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server.open_document("\n------------- Meta -------------\n\n-- name: GetValueFromMetaKVStore :one\nSELECT value FROM meta_kv\nWHERE key = $1;\n\n-- name: SetValueToMetaKVStore :exec\nINSERT INTO meta_kv (key, value)\nVALUES ($1, $2)\nON CONFLICT (key) DO UPDATE\nSET value = excluded.value;\n\n\nasdsadsad\n\nыывфыв khgk\nasdыdsf\ndsdsjdfnfmdsвтьвыаыdsfsmndf,m\nы\n").await?;

    let chars = ["s", "n", ",", "d", "f", "j", "s", "d", "f", "в"];

    for (i, c) in chars.iter().enumerate() {
        server
            .change_document(
                i as i32 + 4,
                vec![TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 20,
                            character: i as u32,
                        },
                        end: Position {
                            line: 20,
                            character: i as u32,
                        },
                    }),
                    range_length: Some(0),
                    text: c.to_string(),
                }],
            )
            .await?;
    }

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_issue_303(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server.open_document("").await?;

    let chars = [
        "c", "r", "e", "a", "t", "e", " ", "t", "a", "b", "l", "e", " ", "\"\"", "h", "e", "l",
        "l", "o",
    ];
    let mut version = 1;

    for (i, c) in chars.iter().enumerate() {
        version += 1;
        server
            .change_document(
                version,
                vec![TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 0,
                            character: i as u32,
                        },
                        end: Position {
                            line: 0,
                            character: i as u32,
                        },
                    }),
                    range_length: Some(0),
                    text: c.to_string(),
                }],
            )
            .await?;
    }

    version += 1;
    server
        .change_document(
            version,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 20,
                    },
                    end: Position {
                        line: 0,
                        character: 20,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    version += 1;
    server
        .change_document(
            version,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 20,
                    },
                    end: Position {
                        line: 0,
                        character: 21,
                    },
                }),
                range_length: Some(0),
                text: "".to_string(),
            }],
        )
        .await?;

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn multiple_projects(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.users (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    // Setup configurations
    // - test_one with db connection
    let mut conf_with_db = PartialConfiguration::init();
    conf_with_db.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("test_one/postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf_with_db).unwrap(),
    );

    // -- test_two without db connection
    let mut conf_without_db = PartialConfiguration::init();
    conf_without_db.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("test_two/postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf_without_db).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize_workspaces().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    // do the same change in both workspaces and request completions in both workspaces

    server
        .open_named_document(
            "select  from public.users;\n",
            Server::uri("test_one/document.sql"),
            "sql",
        )
        .await?;

    server
        .change_named_document(
            Server::uri("test_one/document.sql"),
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 7,
                    },
                    end: Position {
                        line: 0,
                        character: 7,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    let res_ws_one = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("test_one/document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 8,
                },
            },
        })
        .await?
        .unwrap();

    server
        .open_named_document(
            "select  from public.users;\n",
            Server::uri("test_two/document.sql"),
            "sql",
        )
        .await?;

    server
        .change_named_document(
            Server::uri("test_two/document.sql"),
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 7,
                    },
                    end: Position {
                        line: 0,
                        character: 7,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    let res_ws_two = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("test_two/document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 8,
                },
            },
        })
        .await?
        .unwrap();

    // only the first one has a db connection and should return completion items
    assert!(!match res_ws_one {
        CompletionResponse::Array(a) => a.is_empty(),
        CompletionResponse::List(l) => l.items.is_empty(),
    });
    assert!(match res_ws_two {
        CompletionResponse::Array(a) => a.is_empty(),
        CompletionResponse::List(l) => l.items.is_empty(),
    });

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn extends_config(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.extends_config_test (
                id serial primary key,
                name varchar(255) not null
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    // shared config with default db connection
    let conf_with_db = PartialConfiguration::init();
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf_with_db).unwrap(),
    );

    let relative_path = if cfg!(windows) {
        "..\\postgres-language-server.jsonc"
    } else {
        "../postgres-language-server.jsonc"
    };

    // test_one extends the shared config but sets our test db
    let mut conf_with_db = PartialConfiguration::init();
    conf_with_db.merge_with(PartialConfiguration {
        extends: Some(StringSet::from_iter([relative_path.to_string()])),
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });

    fs.insert(
        Server::uri("test_one/postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf_with_db).unwrap(),
    );

    // test_two extends it but keeps the default one
    let mut conf_without_db = PartialConfiguration::init();
    conf_without_db.merge_with(PartialConfiguration {
        extends: Some(StringSet::from_iter([relative_path.to_string()])),
        ..Default::default()
    });
    fs.insert(
        Server::uri("test_two/postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf_without_db).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize_workspaces().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    server
        .open_named_document(
            "select  from public.extends_config_test;\n",
            Server::uri("test_one/document.sql"),
            "sql",
        )
        .await?;

    server
        .change_named_document(
            Server::uri("test_one/document.sql"),
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 7,
                    },
                    end: Position {
                        line: 0,
                        character: 7,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    let res_ws_one = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("test_one/document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 8,
                },
            },
        })
        .await?
        .unwrap();

    server
        .open_named_document(
            "select  from public.users;\n",
            Server::uri("test_two/document.sql"),
            "sql",
        )
        .await?;

    server
        .change_named_document(
            Server::uri("test_two/document.sql"),
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 0,
                        character: 7,
                    },
                    end: Position {
                        line: 0,
                        character: 7,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    let res_ws_two = server
        .get_completion(CompletionParams {
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
            context: None,
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("test_two/document.sql"),
                },
                position: Position {
                    line: 0,
                    character: 8,
                },
            },
        })
        .await?
        .unwrap();

    let items_one = match res_ws_one {
        CompletionResponse::Array(ref a) => a,
        CompletionResponse::List(ref l) => &l.items,
    };

    // test one should have our test db connection and should return the completion items for the `extends_config_test` table
    assert!(items_one.iter().any(|item| {
        item.label_details.clone().is_some_and(|details| {
            details
                .description
                .is_some_and(|desc| desc.contains("public.extends_config_test"))
        })
    }));

    let items_two = match res_ws_two {
        CompletionResponse::Array(ref a) => a,
        CompletionResponse::List(ref l) => &l.items,
    };

    // test two should not have a db connection and should not return the completion items for the `extends_config_test` table
    assert!(!items_two.iter().any(|item| {
        item.label_details.clone().is_some_and(|details| {
            details
                .description
                .is_some_and(|desc| desc.contains("public.extends_config_test"))
        })
    }));

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_multiple_content_changes_single_request(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let setup = r#"
            create table public.campaign_contact_list (
                id serial primary key,
                contact_list_id integer
            );

            create table public.contact_list (
                id serial primary key,
                name varchar(255)
            );

            create table public.journey_node_contact_list (
                id serial primary key,
                contact_list_id integer
            );
        "#;

    test_db
        .execute(setup)
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    // Open document with initial content that matches the log trace
    let initial_content = r#"



ALTER TABLE ONLY "public"."campaign_contact_list"
    ADD CONSTRAINT "campaign_contact_list_contact_list_id_fkey" FOREIGN KEY ("contact_list_id") REFERENCES "public"."contact_list"("id") ON UPDATE RESTRICT ON DELETE CASCADE;
"#;

    server.open_document(initial_content).await?;

    // Apply multiple content changes in a single request, similar to the log trace
    // This simulates changing "campaign" to "journey_node" in two places simultaneously
    server
        .change_document(
            4,
            vec![
                // First change: line 4, character 27-35 (changing "campaign" to "journey_node")
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 4,
                            character: 27,
                        },
                        end: Position {
                            line: 4,
                            character: 35,
                        },
                    }),
                    range_length: Some(8),
                    text: "journey_node".to_string(),
                },
                // Second change: line 5, character 20-28 (changing "campaign" to "journey_node")
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 5,
                            character: 20,
                        },
                        end: Position {
                            line: 5,
                            character: 28,
                        },
                    }),
                    range_length: Some(8),
                    text: "journey_node".to_string(),
                },
            ],
        )
        .await?;

    // make sure there is no diagnostics
    let notification = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(msg)) => {
                    if msg
                        .diagnostics
                        .iter()
                        .filter(|d| {
                            d.code.as_ref().is_none_or(|c| match c {
                                lsp::NumberOrString::Number(_) => true,
                                lsp::NumberOrString::String(s) => !s.starts_with("lint/"),
                            })
                        })
                        .count()
                        > 0
                    {
                        return true;
                    }
                }
                _ => continue,
            }
        }
    })
    .await
    .is_ok();

    assert!(!notification, "did not expect diagnostics");

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_plpgsql(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();

    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    server.load_configuration().await?;

    let initial_content = r#"
create function test_organisation_id ()
    returns setof text
    language plpgsql
    security invoker
    as $$
    declre
        v_organisation_id uuid;
begin
    return next is(private.organisation_id(), v_organisation_id, 'should return organisation_id of token');
end
$$;
"#;

    server.open_document(initial_content).await?;

    let got_notification = tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(msg)) => {
                    if msg.diagnostics.iter().any(|d| {
                        d.message
                            .contains("Invalid statement: syntax error at or near \"declre\"")
                            // At the token, not over the whole body.
                            && d.range
                                == Range {
                                    start: Position {
                                        line: 6,
                                        character: 4,
                                    },
                                    end: Position {
                                        line: 6,
                                        character: 10,
                                    },
                                }
                    }) {
                        return true;
                    }
                }
                _ => continue,
            }
        }
    })
    .await
    .is_ok();

    assert!(
        got_notification,
        "expected diagnostics for invalid declare statement"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

#[tokio::test]
async fn test_crash_on_delete_character() -> Result<()> {
    let factory = ServerFactory::default();
    let (service, client) = factory.create(None).into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    // Open document with initial CREATE INDEX statement - exactly as in log
    let initial_content = "\n\n\n\nCREATE INDEX \"idx_analytics_read_ratio\" ON \"public\".\"message\" USING \"btree\" (\"inbox_id\", \"timestamp\") INCLUDE (\"status\") WHERE (\"is_inbound\" = false);\n";

    server.open_document(initial_content).await?;

    // Add a space after false (position 148 from the log)
    server
        .change_document(
            3,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 148,
                    },
                    end: Position {
                        line: 4,
                        character: 148,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    // Follow the exact sequence from the logfile
    // Type character by character in exact order

    // Version 4: "a" at 149
    server
        .change_document(
            4,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 149,
                    },
                    end: Position {
                        line: 4,
                        character: 149,
                    },
                }),
                range_length: Some(0),
                text: "a".to_string(),
            }],
        )
        .await?;

    // Version 5: "n" at 150
    server
        .change_document(
            5,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 150,
                    },
                    end: Position {
                        line: 4,
                        character: 150,
                    },
                }),
                range_length: Some(0),
                text: "n".to_string(),
            }],
        )
        .await?;

    // Version 6: "d" at 151
    server
        .change_document(
            6,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 151,
                    },
                    end: Position {
                        line: 4,
                        character: 151,
                    },
                }),
                range_length: Some(0),
                text: "d".to_string(),
            }],
        )
        .await?;

    // Version 7: " " at 152
    server
        .change_document(
            7,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 152,
                    },
                    end: Position {
                        line: 4,
                        character: 152,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    // Version 8: "c" at 153
    server
        .change_document(
            8,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 153,
                    },
                    end: Position {
                        line: 4,
                        character: 153,
                    },
                }),
                range_length: Some(0),
                text: "c".to_string(),
            }],
        )
        .await?;

    // Version 10: "h" at 154 and "a" at 155 (two changes in one version)
    server
        .change_document(
            10,
            vec![
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 4,
                            character: 154,
                        },
                        end: Position {
                            line: 4,
                            character: 154,
                        },
                    }),
                    range_length: Some(0),
                    text: "h".to_string(),
                },
                TextDocumentContentChangeEvent {
                    range: Some(Range {
                        start: Position {
                            line: 4,
                            character: 155,
                        },
                        end: Position {
                            line: 4,
                            character: 155,
                        },
                    }),
                    range_length: Some(0),
                    text: "a".to_string(),
                },
            ],
        )
        .await?;

    // Version 11: "n" at 156
    server
        .change_document(
            11,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 156,
                    },
                    end: Position {
                        line: 4,
                        character: 156,
                    },
                }),
                range_length: Some(0),
                text: "n".to_string(),
            }],
        )
        .await?;

    // Version 12: "n" at 157
    server
        .change_document(
            12,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 157,
                    },
                    end: Position {
                        line: 4,
                        character: 157,
                    },
                }),
                range_length: Some(0),
                text: "n".to_string(),
            }],
        )
        .await?;

    // Version 13: "e" at 158
    server
        .change_document(
            13,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 158,
                    },
                    end: Position {
                        line: 4,
                        character: 158,
                    },
                }),
                range_length: Some(0),
                text: "e".to_string(),
            }],
        )
        .await?;

    // Version 14: "l" at 159
    server
        .change_document(
            14,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 159,
                    },
                    end: Position {
                        line: 4,
                        character: 159,
                    },
                }),
                range_length: Some(0),
                text: "l".to_string(),
            }],
        )
        .await?;

    // Version 15: "_" at 160
    server
        .change_document(
            15,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 160,
                    },
                    end: Position {
                        line: 4,
                        character: 160,
                    },
                }),
                range_length: Some(0),
                text: "_".to_string(),
            }],
        )
        .await?;

    // Version 16: "t" at 161
    server
        .change_document(
            16,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 161,
                    },
                    end: Position {
                        line: 4,
                        character: 161,
                    },
                }),
                range_length: Some(0),
                text: "t".to_string(),
            }],
        )
        .await?;

    // Version 17: "y" at 162
    server
        .change_document(
            17,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 162,
                    },
                    end: Position {
                        line: 4,
                        character: 162,
                    },
                }),
                range_length: Some(0),
                text: "y".to_string(),
            }],
        )
        .await?;

    // Version 18: "p" at 163
    server
        .change_document(
            18,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 163,
                    },
                    end: Position {
                        line: 4,
                        character: 163,
                    },
                }),
                range_length: Some(0),
                text: "p".to_string(),
            }],
        )
        .await?;

    // Version 19: "e" at 164
    server
        .change_document(
            19,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 164,
                    },
                    end: Position {
                        line: 4,
                        character: 164,
                    },
                }),
                range_length: Some(0),
                text: "e".to_string(),
            }],
        )
        .await?;

    // Version 20: " " at 165
    server
        .change_document(
            20,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 165,
                    },
                    end: Position {
                        line: 4,
                        character: 165,
                    },
                }),
                range_length: Some(0),
                text: " ".to_string(),
            }],
        )
        .await?;

    // Now we should have: "WHERE ("is_inbound" = false and channel_type )"

    // Version 21: Paste the problematic text with double single quotes
    server
        .change_document(
            21,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 166,
                    },
                    end: Position {
                        line: 4,
                        character: 166,
                    },
                }),
                range_length: Some(0),
                text: "channel_type not in (''postal'', ''sms'')".to_string(),
            }],
        )
        .await?;

    // Delete "channel_type"
    server
        .change_document(
            22,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 166,
                    },
                    end: Position {
                        line: 4,
                        character: 178,
                    },
                }),
                range_length: Some(12),
                text: "".to_string(),
            }],
        )
        .await?;

    // Delete one more character
    server
        .change_document(
            23,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 166,
                    },
                    end: Position {
                        line: 4,
                        character: 167,
                    },
                }),
                range_length: Some(1),
                text: "".to_string(),
            }],
        )
        .await?;

    // This final delete should trigger the panic
    let result = server
        .change_document(
            24,
            vec![TextDocumentContentChangeEvent {
                range: Some(Range {
                    start: Position {
                        line: 4,
                        character: 175,
                    },
                    end: Position {
                        line: 4,
                        character: 176,
                    },
                }),
                range_length: Some(1),
                text: "".to_string(),
            }],
        )
        .await;

    assert!(result.is_ok());

    reader.abort();

    Ok(())
}

/// Waits for the `workspace/*/refresh` requests of inlay hints and semantic tokens.
async fn wait_for_editor_feature_refresh(
    receiver: &mut Receiver<ServerNotification>,
) -> Result<()> {
    let mut pending = vec![
        "workspace/inlayHint/refresh",
        "workspace/semanticTokens/refresh",
    ];
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        while !pending.is_empty() {
            match receiver.next().await {
                Some(ServerNotification::Refresh(method)) => {
                    pending.retain(|pending| *pending != method);
                }
                Some(
                    ServerNotification::PublishDiagnostics(_) | ServerNotification::ShowMessage(_),
                ) => {}
                None => bail!("the server closed the connection"),
            }
        }
        Ok(())
    })
    .await
    .context("timed out waiting for the inlay hint and semantic token refresh")?
}

/// The number of inlay hints of the first line, where `null` counts as none.
async fn inlay_hint_count(server: &mut Server) -> Result<usize> {
    let hints: Option<Option<Vec<lsp::InlayHint>>> = server
        .request(
            "textDocument/inlayHint",
            "inlay_hints",
            lsp::InlayHintParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
                range: Range {
                    start: Position::new(0, 0),
                    end: Position::new(1, 0),
                },
            },
        )
        .await?;
    Ok(hints.flatten().map_or(0, |hints| hints.len()))
}

/// The number of semantic tokens of the document, where `null` counts as none.
async fn semantic_token_count(server: &mut Server) -> Result<usize> {
    let tokens: Option<Option<lsp::SemanticTokensResult>> = server
        .request(
            "textDocument/semanticTokens/full",
            "semantic_tokens",
            lsp::SemanticTokensParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: lsp::PartialResultParams::default(),
                text_document: TextDocumentIdentifier {
                    uri: Server::uri("document.sql"),
                },
            },
        )
        .await?;
    Ok(match tokens.flatten() {
        Some(lsp::SemanticTokensResult::Tokens(tokens)) => tokens.data.len(),
        _ => 0,
    })
}

/// Inlay hints and semantic tokens are refreshed when the snapshot is invalidated and when the
/// configuration changes, and the configuration can turn them off.
#[pgls_test_utils::db_test]
async fn test_editor_features_refresh_and_settings(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute(
            "create table people (id int, name text);
             create function make_point(x int, y int) returns int language sql as 'select x + y';",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_capabilities(ClientCapabilities {
            workspace: Some(lsp::WorkspaceClientCapabilities {
                inlay_hint: Some(lsp::InlayHintWorkspaceClientCapabilities {
                    refresh_support: Some(true),
                }),
                semantic_tokens: Some(lsp::SemanticTokensWorkspaceClientCapabilities {
                    refresh_support: Some(true),
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await?;
    server.initialized().await?;
    server.load_configuration().await?;
    wait_for_editor_feature_refresh(&mut receiver).await?;

    server
        .open_document("select name, make_point(1, 2) from people;\n")
        .await?;
    // Requests don't wait for the catalog.
    server.wait_until_idle(IDLE_TIMEOUT).await?;

    assert_eq!(inlay_hint_count(&mut server).await?, 2);
    assert_eq!(semantic_token_count(&mut server).await?, 3);

    drain_notifications(&mut receiver);
    server
        .request::<ExecuteCommandParams, Option<Value>>(
            "workspace/executeCommand",
            "_invalidate",
            ExecuteCommandParams {
                command: "pgls.invalidateSnapshot".to_string(),
                arguments: vec![],
                ..Default::default()
            },
        )
        .await?;
    wait_for_editor_feature_refresh(&mut receiver).await?;

    drain_notifications(&mut receiver);
    server
        .notify(
            "workspace/didChangeConfiguration",
            DidChangeConfigurationParams {
                settings: json!({
                    "inlayHints": { "enabled": false },
                    "semanticTokens": { "enabled": false },
                }),
            },
        )
        .await?;
    wait_for_editor_feature_refresh(&mut receiver).await?;

    assert_eq!(inlay_hint_count(&mut server).await?, 0);
    assert_eq!(semantic_token_count(&mut server).await?, 0);

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A TCP proxy in front of the test database that closes every connection right away until
/// [`DatabaseProxy::forward`] is called, like a database that is not up yet.
struct DatabaseProxy {
    port: u16,
    forwarding: Arc<AtomicBool>,
    /// The workspace blocks the thread of the test while it connects, so the proxy needs a runtime
    /// of its own.
    runtime: Option<tokio::runtime::Runtime>,
}

impl DatabaseProxy {
    fn start(database: &PgPool) -> Result<Self> {
        let options = database.connect_options();
        let target = (options.get_host().to_string(), options.get_port());
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let forwarding = Arc::new(AtomicBool::new(false));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_io()
            .build()?;
        runtime.spawn({
            let forwarding = Arc::clone(&forwarding);
            async move {
                let listener = tokio::net::TcpListener::from_std(listener)
                    .expect("failed to register the proxy listener");
                while let Ok((mut client, _)) = listener.accept().await {
                    if !forwarding.load(Ordering::SeqCst) {
                        drop(client);
                        continue;
                    }
                    let target = target.clone();
                    tokio::spawn(async move {
                        if let Ok(mut database) = tokio::net::TcpStream::connect(target).await {
                            tokio::io::copy_bidirectional(&mut client, &mut database)
                                .await
                                .ok();
                        }
                    });
                }
            }
        });
        Ok(Self {
            port,
            forwarding,
            runtime: Some(runtime),
        })
    }

    /// Forwards the connections from now on, like a database that came up.
    fn forward(&self) {
        self.forwarding.store(true, Ordering::SeqCst);
    }
}

impl Drop for DatabaseProxy {
    fn drop(&mut self) {
        // Dropping a runtime waits for its tasks, which must not happen in the async test.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Waits for the diagnostics of the given document version, and fails on an inlay hint or semantic
/// token refresh before them.
async fn wait_for_diagnostics_without_refresh(
    receiver: &mut Receiver<ServerNotification>,
    version: i32,
) -> Result<()> {
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(params))
                    if params.version == Some(version) =>
                {
                    return Ok(());
                }
                Some(ServerNotification::Refresh(method)) => {
                    bail!("unexpected {method} before the diagnostics of version {version}")
                }
                Some(_) => {}
                None => bail!("the server closed the connection"),
            }
        }
    })
    .await
    .with_context(|| format!("timed out waiting for diagnostics of version {version}"))?
}

/// When inlay hints or semantic tokens were requested while the database could not be reached, the
/// client is asked to request them again once a diagnostics run finds the database reachable, and
/// not before.
#[pgls_test_utils::db_test]
async fn test_editor_features_refresh_when_the_database_becomes_reachable(
    test_db: PgPool,
) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute(
            "create table people (id int, name text);
             create function make_point(x int, y int) returns int language sql as 'select x + y';",
        )
        .await
        .expect("Failed to setup test database");

    let proxy = DatabaseProxy::start(&test_db)?;
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            port: Some(proxy.port),
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_capabilities(ClientCapabilities {
            workspace: Some(lsp::WorkspaceClientCapabilities {
                inlay_hint: Some(lsp::InlayHintWorkspaceClientCapabilities {
                    refresh_support: Some(true),
                }),
                semantic_tokens: Some(lsp::SemanticTokensWorkspaceClientCapabilities {
                    refresh_support: Some(true),
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await?;
    // Loading the configuration on `initialized` refreshes them.
    server.initialized().await?;
    wait_for_editor_feature_refresh(&mut receiver).await?;

    // Opening the document runs its diagnostics, which fail to connect and start the reconnect
    // backoff. The requests during the backoff fail with the connection error too.
    let text = "select name, make_point(1, 2) from people;\n";
    server.open_document(text).await?;
    assert_eq!(inlay_hint_count(&mut server).await?, 0);
    assert_eq!(semantic_token_count(&mut server).await?, 0);

    // Diagnostics runs don't refresh them while the database can't be reached. The second run
    // makes sure that the connection check at the end of the first one is done.
    for version in 1..=2 {
        server.replace_document(version, text).await?;
        wait_for_diagnostics_without_refresh(&mut receiver, version).await?;
    }

    // The connection manager retries the connection only after its backoff, so keep editing the
    // document until a diagnostics run gets through.
    proxy.forward();
    let mut pending = vec![
        "workspace/inlayHint/refresh",
        "workspace/semanticTokens/refresh",
    ];
    let mut version = 3;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !pending.is_empty() {
            server.replace_document(version, text).await?;
            version += 1;
            tokio::time::timeout(Duration::from_millis(500), async {
                while let Some(notification) = receiver.next().await {
                    if let ServerNotification::Refresh(method) = notification {
                        pending.retain(|pending| *pending != method);
                        if pending.is_empty() {
                            return;
                        }
                    }
                }
            })
            .await
            .ok();
        }
        Ok::<_, Error>(())
    })
    .await
    .context("timed out waiting for the refresh once the database became reachable")??;

    assert_eq!(inlay_hint_count(&mut server).await?, 2);
    assert_eq!(semantic_token_count(&mut server).await?, 3);

    // The refresh is sent once. A run sends it after publishing its diagnostics, so the second run
    // makes sure that a refresh at the end of the first one is caught.
    for version in version..version + 2 {
        server.replace_document(version, text).await?;
        wait_for_diagnostics_without_refresh(&mut receiver, version).await?;
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A workspace server that stops the next diagnostics pull once `stop_next_pull` is set, as a
/// change of the settings or of the document does while a pull runs.
#[derive(Default)]
struct StoppingWorkspace {
    inner: WorkspaceServer,
    stop_next_pull: AtomicBool,
}

/// Implements the methods of [Workspace] on [StoppingWorkspace] by calling its inner server, except
/// `pull_file_diagnostics`, which stops the pull if `stop_next_pull` is set.
macro_rules! stopping_workspace_methods {
    () => {};
    ($(#[$attr:meta])* fn pull_file_diagnostics($params:ty) -> $result:ty; $($rest:tt)*) => {
        fn pull_file_diagnostics(&self, params: $params) -> Result<$result, WorkspaceError> {
            let stop = self.stop_next_pull.swap(false, Ordering::AcqRel);
            pgls_workspace::cancellation::with_cancellation(Arc::new(AtomicBool::new(stop)), || {
                self.inner.pull_file_diagnostics(params)
            })
        }
        stopping_workspace_methods!($($rest)*);
    };
    ($(#[$attr:meta])* fn $name:ident($params:ty) -> $result:ty; $($rest:tt)*) => {
        fn $name(&self, params: $params) -> Result<$result, WorkspaceError> {
            self.inner.$name(params)
        }
        stopping_workspace_methods!($($rest)*);
    };
}

impl Workspace for StoppingWorkspace {
    pgls_workspace::for_each_workspace_method!(stopping_workspace_methods);

    fn server_info(&self) -> Option<&ServerInfo> {
        self.inner.server_info()
    }
}

/// A diagnostics pull that the workspace stops has no diagnostics, which doesn't mean that the
/// document has none, so the server doesn't publish them. The workspace stops the pull of the
/// settings reload here as a settings change that comes while it runs does: the document keeps
/// its version, so only the result tells that the pull stopped.
#[tokio::test]
async fn a_stopped_diagnostics_pull_publishes_nothing() -> Result<()> {
    let workspace = Arc::new(StoppingWorkspace::default());
    let factory = ServerFactory::default().with_workspace(workspace.clone());
    let mut fs = MemoryFileSystem::default();
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            disable_connection: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;
    server
        .open_document("alter table items drop column name;\n".repeat(200))
        .await?;
    let opened = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let published = receive_diagnostics(&mut receiver, opened.diagnostics_published).await?;
    assert!(
        published
            .last()
            .is_some_and(|params| !params.diagnostics.is_empty()),
        "{published:#?}"
    );

    // The settings reload pulls the diagnostics of the open document again, and the pull stops.
    workspace.stop_next_pull.store(true, Ordering::Release);
    server.load_configuration().await?;
    let reloaded = server.wait_until_idle(IDLE_TIMEOUT).await?;
    assert!(!workspace.stop_next_pull.load(Ordering::Acquire));
    let published = receive_diagnostics(
        &mut receiver,
        reloaded.diagnostics_published - opened.diagnostics_published,
    )
    .await?;
    assert!(
        published
            .iter()
            .all(|params| !params.diagnostics.is_empty()),
        "{published:#?}"
    );

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// While the database doesn't answer, the document is checked without it at once. The first
/// diagnostics leave out what the database might refute, here that
/// a suppression is unused. Once the connection timed out, one more publish adds it.
#[tokio::test]
async fn the_first_diagnostics_do_not_wait_for_the_database() -> Result<()> {
    const TIMEOUT_SECS: u16 = 5;
    // Accepts connections, but never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    let fs = configured(PartialDatabaseConfiguration {
        host: Some("127.0.0.1".to_string()),
        port: Some(silent.local_addr()?.port()),
        conn_timeout_secs: Some(TIMEOUT_SECS),
        ..Default::default()
    });
    let (service, client) = ServerFactory::default()
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));
    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    let codes = |params: &PublishDiagnosticsParams| -> Vec<String> {
        let code = |diagnostic: &lsp::Diagnostic| match &diagnostic.code {
            Some(lsp::NumberOrString::String(code)) => code.clone(),
            _ => String::new(),
        };
        let mut codes: Vec<_> = params.diagnostics.iter().map(code).collect();
        codes.sort();
        codes
    };
    let start = std::time::Instant::now();
    server
        .open_document(
            "drop table t;\n-- pgls-ignore unknownColumn: b has it\nselect a from b;\nsel\n",
        )
        .await?;
    let first = receive_diagnostics(&mut receiver, 1).await?.remove(0);
    let provisional = codes(&first);
    assert!(
        provisional.iter().any(|code| code.contains("banDropTable")),
        "{first:#?}"
    );
    let unused = |params: &PublishDiagnosticsParams| {
        params
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("suppression has no effect"))
    };
    assert!(!unused(&first), "{first:#?}");

    let timeout = Duration::from_secs(TIMEOUT_SECS.into());
    assert!(start.elapsed() < timeout, "{:?}", start.elapsed());

    let second = receive_diagnostics(&mut receiver, 1).await?.remove(0);
    assert!(unused(&second), "{second:#?}");
    let complete = codes(&second);
    assert!(
        provisional.iter().all(|code| complete.contains(code)),
        "{provisional:?} {complete:?}"
    );
    // The probes go on, but publish nothing while the database stays down.
    let third = tokio::time::timeout(
        Duration::from_secs(1),
        receive_diagnostics(&mut receiver, 1),
    );
    assert!(third.await.is_err());

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// While the catalog loads again after a schema change, the client keeps the findings that the
/// database gave: every publish has them, and completions still know the tables.
#[pgls_test_utils::db_test]
async fn a_reload_of_the_catalog_takes_no_findings_away(test_db: PgPool) -> Result<()> {
    test_db
        .execute("create table public.users (id int, name text);")
        .await?;
    let (mut server, mut receiver, reader) = server_of_database(&test_db).await?;
    server
        .open_document("select  from public.users;\nselect unknown from public.users;\n")
        .await?;
    let loaded = server.wait_until_idle(IDLE_TIMEOUT).await?;
    receive_diagnostics(&mut receiver, loaded.diagnostics_published).await?;

    assert!(offers_name(&mut server).await?);
    // The columns that completions offer in the select list.
    async fn offers_name(server: &mut Server) -> Result<bool> {
        let completions = server
            .get_completion(CompletionParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: None,
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: Server::uri("document.sql"),
                    },
                    position: Position::new(0, 7),
                },
            })
            .await?;
        let Some(CompletionResponse::List(completions)) = completions else {
            bail!("expected a list, got {completions:?}");
        };
        Ok(completions.items.iter().any(|item| item.label == "name"))
    }

    for scope in ["connections", "all"] {
        let before = server.wait_until_idle(IDLE_TIMEOUT).await?;
        server
            .request::<_, ()>(
                "pgls/invalidate_snapshot",
                "_invalidate",
                serde_json::json!({ "scope": scope }),
            )
            .await?;
        assert!(offers_name(&mut server).await?);

        let after = server.wait_until_idle(IDLE_TIMEOUT).await?;
        let count = after.diagnostics_published - before.diagnostics_published;
        assert!((1..=2).contains(&count), "{count}");
        for published in receive_diagnostics(&mut receiver, count).await? {
            assert!(
                published.diagnostics.iter().any(is_database_backed),
                "{published:#?}"
            );
        }
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// While a changed schema takes long to load, here as it waits for the lock of a migration, answers
/// come from the old one and say so: hover has a note, completions are incomplete, and nothing is
/// published again. Once it's loaded, they are current.
#[pgls_test_utils::db_test]
async fn answers_from_an_old_schema_say_so(test_db: PgPool) -> Result<()> {
    const NOTE: &str = "The schema changed and is loading again";
    test_db
        .execute("create table public.users (id int, name text);")
        .await?;
    let (mut server, mut receiver, reader) = server_of_database(&test_db).await?;
    server
        .open_document("select id from public.users;\n")
        .await?;
    let loaded = server.wait_until_idle(IDLE_TIMEOUT).await?;
    receive_diagnostics(&mut receiver, loaded.diagnostics_published).await?;

    async fn hover(server: &mut Server) -> Result<String> {
        let hover: Option<lsp::Hover> = server
            .request(
                "textDocument/hover",
                "hover",
                lsp::HoverParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier {
                            uri: Server::uri("document.sql"),
                        },
                        position: Position::new(0, 7),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await?;
        Ok(format!("{:?}", hover.context("expected a hover")?.contents))
    }
    async fn is_incomplete(server: &mut Server) -> Result<bool> {
        let completions = server
            .get_completion(CompletionParams {
                work_done_progress_params: WorkDoneProgressParams::default(),
                partial_result_params: PartialResultParams::default(),
                context: None,
                text_document_position: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier {
                        uri: Server::uri("document.sql"),
                    },
                    // In the name of the table, where the list isn't cut off at its limit.
                    position: Position::new(0, 24),
                },
            })
            .await?;
        match completions {
            Some(CompletionResponse::List(list)) => Ok(list.is_incomplete),
            other => bail!("expected a list, got {other:?}"),
        }
    }
    assert!(!hover(&mut server).await?.contains(NOTE));
    assert!(!is_incomplete(&mut server).await?);

    let mut locked = test_db.begin().await?;
    locked
        .execute("lock table pg_catalog.pg_description in access exclusive mode")
        .await?;
    server
        .request::<_, ()>(
            "pgls/invalidate_snapshot",
            "_invalidate",
            serde_json::json!({ "scope": "connections" }),
        )
        .await?;
    let outdated = hover(&mut server).await?;
    assert!(
        outdated.contains(NOTE) && outdated.contains("users"),
        "{outdated}"
    );
    assert!(is_incomplete(&mut server).await?);
    locked.commit().await?;

    let reloaded = server.wait_until_idle(IDLE_TIMEOUT).await?;
    assert_eq!(
        reloaded.diagnostics_published - loaded.diagnostics_published,
        1
    );
    assert!(!hover(&mut server).await?.contains(NOTE));
    assert!(!is_incomplete(&mut server).await?);

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A request that a user waits for, whose answer depends on the catalog.
#[derive(Clone, Copy, Debug)]
enum UserRequest {
    Completion,
    Hover,
    CodeAction,
}

impl UserRequest {
    const ALL: [Self; 3] = [Self::Completion, Self::Hover, Self::CodeAction];
    const TEXT: &str = "select  from public.users;\nselect * from public.users;\n";

    /// What the client shows for it in a document with [`Self::TEXT`], to compare two answers.
    async fn answer(self, server: &mut Server) -> Result<String> {
        let document = TextDocumentIdentifier {
            uri: Server::uri("document.sql"),
        };
        let position = |line, character| TextDocumentPositionParams {
            text_document: document.clone(),
            position: Position::new(line, character),
        };
        let answer = match self {
            Self::Completion => {
                let params = CompletionParams {
                    text_document_position: position(0, 7),
                    context: None,
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                serde_json::to_value(server.get_completion(params).await?)?
            }
            Self::Hover => {
                let params = lsp::HoverParams {
                    text_document_position_params: position(1, 23),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                let method = "textDocument/hover";
                server
                    .request(method, "hover", params)
                    .await?
                    .unwrap_or_default()
            }
            // To expand the `*` into the columns.
            Self::CodeAction => {
                let params = CodeActionParams {
                    text_document: document.clone(),
                    range: Range::new(Position::new(1, 7), Position::new(1, 7)),
                    context: CodeActionContext::default(),
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                let method = "textDocument/codeAction";
                server
                    .request(method, "action", params)
                    .await?
                    .unwrap_or_default()
            }
        };
        Ok(serde_json::to_string_pretty::<serde_json::Value>(&answer)?)
    }
}

/// When a user sends a request whose catalog isn't loaded.
#[derive(Clone, Copy, Debug)]
enum Cold {
    /// So long after opening the first document.
    Opened(Duration),
    /// While the catalog takes longer to load than a request waits after a schema change.
    SlowLoad,
    /// After the server idled so long that it dropped the catalog.
    Idle,
    /// Once the database is back that was down when the document was opened, and the backoff
    /// ended, before the server tried it again.
    Restarted,
    /// Right after a statement changed the schema.
    SchemaChanged,
}

/// Whether the first answer to `request` is the one that a server gives that waits for the catalog:
/// the answer once this server has nothing left to do.
async fn is_answered_like_by_a_waiting_server(
    test_db: &PgPool,
    request: UserRequest,
    cold: Cold,
) -> Result<bool> {
    const BACKOFF: Duration = Duration::from_secs(2);
    let proxy = DatabaseProxy::start(test_db)?;
    if !matches!(cold, Cold::Restarted) {
        proxy.forward();
    }
    let clock = Clock::default();
    let backoff = BackoffDurations {
        initial: BACKOFF,
        max: BACKOFF,
    };
    let workspace = Arc::new(WorkspaceServer::with_clock(backoff, clock.clone()));
    let factory = ServerFactory::default().with_workspace(workspace);
    let (mut server, _receiver, reader) =
        server_of_database_at(factory, test_db, Some(proxy.port)).await?;
    let mut migration = None;
    if matches!(cold, Cold::SlowLoad) {
        // The load waits for the lock of a migration.
        let mut transaction = test_db.begin().await?;
        transaction
            .execute("lock table pg_catalog.pg_description in access exclusive mode")
            .await?;
        migration = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            transaction.commit().await
        }));
    }
    server.open_document(UserRequest::TEXT).await?;
    match cold {
        Cold::SlowLoad => {}
        Cold::Opened(delay) => tokio::time::sleep(delay).await,
        Cold::Idle => {
            server.wait_until_idle(IDLE_TIMEOUT).await?;
            clock.advance(Duration::from_secs(31 * 60));
        }
        Cold::Restarted => {
            // The first load fails at once. The session tries it again after the real backoff.
            tokio::time::sleep(BACKOFF / 4).await;
            proxy.forward();
            clock.advance(backoff.max);
        }
        Cold::SchemaChanged => {
            server.wait_until_idle(IDLE_TIMEOUT).await?;
            // The pause after the look at the schema that followed the open.
            clock.advance(Duration::from_secs(1));
            test_db
                .execute("alter table public.users add column if not exists added int;")
                .await?;
            server
                .request::<_, ()>(
                    "pgls/invalidate_snapshot",
                    "_invalidate",
                    serde_json::json!({ "scope": "connections" }),
                )
                .await?;
        }
    }
    let first = request.answer(&mut server).await?;
    if let Some(migration) = migration {
        assert!(migration.is_finished(), "the load didn't wait for the lock");
        migration.await??;
    }
    server.wait_until_idle(IDLE_TIMEOUT).await?;
    let settled = request.answer(&mut server).await?;
    let expected = match cold {
        Cold::SchemaChanged => "added",
        _ => "name",
    };
    assert!(
        settled.contains(expected),
        "{request:?} {cold:?}: {settled}"
    );

    test_db
        .execute("alter table public.users drop column if exists added;")
        .await?;
    server.shutdown().await?;
    reader.abort();
    Ok(first == settled)
}

/// The requests that a user waits for, and that nothing asks the client to send again, get the
/// answer of a server that waits for the catalog, if it loads fast: not an empty or an old one.
#[pgls_test_utils::db_test]
async fn the_first_answers_are_those_of_a_server_that_waits(test_db: PgPool) -> Result<()> {
    /// On a busy machine, a load can take longer than a request waits.
    const ATTEMPTS_MAX: usize = 3;
    test_db
        .execute("create table public.users (id int, name text);")
        .await?;
    let opened = [0, 100, 200].map(|millis| Cold::Opened(Duration::from_millis(millis)));
    let others = [
        Cold::SlowLoad,
        Cold::Idle,
        Cold::Restarted,
        Cold::SchemaChanged,
    ];
    let mut worse = Vec::new();
    for cold in opened.into_iter().chain(others) {
        for request in UserRequest::ALL {
            let mut is_equal = false;
            for _ in 0..ATTEMPTS_MAX {
                is_equal = is_answered_like_by_a_waiting_server(&test_db, request, cold).await?;
                if is_equal {
                    break;
                }
            }
            if !is_equal {
                worse.push((request, cold));
            }
        }
    }
    assert!(
        worse.is_empty(),
        "worse than with a server that waits: {worse:?}"
    );
    Ok(())
}

/// A file system whose configuration file has the database configuration `db`.
fn configured(db: PartialDatabaseConfiguration) -> MemoryFileSystem {
    let mut configuration = PartialConfiguration::init();
    configuration.merge_with(PartialConfiguration {
        db: Some(db),
        ..Default::default()
    });
    let path = Server::uri("postgres-language-server.jsonc")
        .to_file_path()
        .unwrap()
        .into_owned();
    let mut fs = MemoryFileSystem::default();
    fs.insert(path, serde_json::to_string_pretty(&configuration).unwrap());
    fs
}

/// A server of `test_db` with its notifications, initialized and configured.
async fn server_of_database(
    test_db: &PgPool,
) -> Result<(
    Server,
    Receiver<ServerNotification>,
    tokio::task::JoinHandle<Result<()>>,
)> {
    server_of_database_at(ServerFactory::default(), test_db, None).await
}

/// Like [`server_of_database`], with a server of `factory` that connects to `port` if it's given.
async fn server_of_database_at(
    factory: ServerFactory,
    test_db: &PgPool,
    port: Option<u16>,
) -> Result<(
    Server,
    Receiver<ServerNotification>,
    tokio::task::JoinHandle<Result<()>>,
)> {
    let database = test_db.connect_options().get_database().map(String::from);
    let fs = configured(PartialDatabaseConfiguration {
        database,
        port,
        ..Default::default()
    });
    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));
    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;
    Ok((server, receiver, reader))
}

/// The first load of the catalog refreshes a document at most once: a publish without the catalog
/// and one with it, or only that one if the load was as fast as the run.
#[pgls_test_utils::db_test]
async fn the_catalog_refreshes_an_open_document_once(test_db: PgPool) -> Result<()> {
    test_db
        .execute("create table public.users (id int, name text);")
        .await?;
    let (mut server, mut receiver, reader) = server_of_database(&test_db).await?;

    const DOCUMENTS: usize = 3;
    for index in 0..DOCUMENTS {
        server
            .open_named_document(
                "select unknown from public.users;\n",
                Server::uri(&format!("{index}.sql")),
                "sql",
            )
            .await?;
    }
    let idle = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let published = receive_diagnostics(&mut receiver, idle.diagnostics_published).await?;
    for index in 0..DOCUMENTS {
        let uri = Server::uri(&format!("{index}.sql"));
        let of_document: Vec<_> = published
            .iter()
            .filter(|params| params.uri == uri)
            .collect();
        assert!((1..=2).contains(&of_document.len()), "{of_document:#?}");
        let last = of_document.last().unwrap();
        assert!(last.diagnostics.iter().any(is_database_backed), "{last:#?}");
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Two folders have databases of their own, and the one of the document opened first never answers:
/// the other document gets the findings of its database long before that one times out.
#[pgls_test_utils::db_test]
async fn a_database_that_does_not_answer_holds_back_no_other(test_db: PgPool) -> Result<()> {
    const TIMEOUT_SECS: u16 = 20;
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    let root = tempfile::tempdir()?;
    let write_config = |directory: &str, db: PartialDatabaseConfiguration| -> Result<()> {
        let configuration = PartialConfiguration {
            db: Some(db),
            ..Default::default()
        };
        let directory = root.path().join(directory);
        std::fs::create_dir_all(&directory)?;
        let content = serde_json::to_string(&configuration)?;
        std::fs::write(directory.join(ConfigName::pgls_jsonc()), content)?;
        Ok(())
    };
    std::fs::write(root.path().join(ConfigName::pgls_jsonc()), "{}")?;
    write_config(
        "hangs",
        PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            port: Some(silent.local_addr()?.port()),
            conn_timeout_secs: Some(TIMEOUT_SECS),
            ..Default::default()
        },
    )?;
    write_config(
        "answers",
        PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            database: test_db.connect_options().get_database().map(String::from),
            ..Default::default()
        },
    )?;
    let (service, client) = ServerFactory::default()
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));
    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let start = std::time::Instant::now();
    let document = |path: &str| Uri::from_file_path(root.path().join(path)).unwrap();
    let sql = "select not_a_column from pg_class;\n";
    for path in ["hangs/a.sql", "hangs/b.sql", "answers/a.sql"] {
        server
            .open_named_document(sql, document(path), "sql")
            .await?;
    }
    loop {
        let found = wait_for_diagnostics_of(&mut receiver, &document("answers/a.sql")).await?;
        if found.iter().any(is_database_backed) {
            break;
        }
    }
    let waited = start.elapsed();
    assert!(
        waited < std::time::Duration::from_secs(u64::from(TIMEOUT_SECS) / 2),
        "the document waited {waited:?} for another database"
    );

    reader.abort();
    Ok(())
}

/// Requests that wait for a database that doesn't answer hold back neither an edit nor its
/// diagnostics, and one that the client cancels is answered at once.
#[tokio::test]
async fn requests_that_wait_hold_back_no_edit() -> Result<()> {
    /// More than the messages that tower-lsp handles at once by default.
    const REQUESTS: u64 = 8;
    // Accepts connections, but never answers. The requests wait far longer than the test takes.
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    let fs = configured(PartialDatabaseConfiguration {
        host: Some("127.0.0.1".to_string()),
        port: Some(silent.local_addr()?.port()),
        conn_timeout_secs: Some(30),
        ..Default::default()
    });
    let connection = ServerFactory::default().create_with_fs(None, DynRef::Owned(Box::new(fs)));
    let (mut client_write, server_read) = tokio::io::duplex(64 * 1024);
    let (server_write, client_read) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(connection.accept(server_read, server_write));

    async fn send(client: &mut tokio::io::DuplexStream, message: serde_json::Value) -> Result<()> {
        let body = message.to_string();
        let framed = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        Ok(client.write_all(framed.as_bytes()).await?)
    }
    /// Reads messages until `is_expected` one, at most [`NOTIFICATION_TIMEOUT`].
    async fn wait_for(
        client: &mut BufReader<tokio::io::DuplexStream>,
        is_expected: impl Fn(&serde_json::Value) -> bool,
    ) -> Result<serde_json::Value> {
        let read = async {
            loop {
                let (mut length, mut line) = (0, String::new());
                while client.read_line(&mut line).await? > 0 && line != "\r\n" {
                    if let Some(value) = line.strip_prefix("Content-Length: ") {
                        length = value.trim().parse()?;
                    }
                    line.clear();
                }
                let mut body = vec![0; length];
                client.read_exact(&mut body).await?;
                let message = serde_json::from_slice(&body)?;
                if is_expected(&message) {
                    return anyhow::Ok(message);
                }
            }
        };
        tokio::time::timeout(NOTIFICATION_TIMEOUT, read)
            .await
            .context("the message didn't come")?
    }
    let mut client_read = BufReader::new(client_read);
    let (root, uri) = (Server::uri(""), Server::uri("document.sql"));
    let message =
        |method: &str, params| json!({ "jsonrpc": "2.0", "method": method, "params": params });
    let request = |id: u64, method: &str, params| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let initialize = json!({ "rootUri": root, "capabilities": {} });
    send(&mut client_write, request(0, "initialize", initialize)).await?;
    wait_for(&mut client_read, |message| message["id"] == 0).await?;
    send(&mut client_write, message("initialized", json!({}))).await?;
    let document = |version: i32, text: &str| json!({ "uri": uri, "languageId": "sql", "version": version, "text": text });
    let opened = json!({ "textDocument": document(1, "select 1;\n") });
    send(&mut client_write, message("textDocument/didOpen", opened)).await?;
    let is_checked = |version: i32| {
        move |message: &serde_json::Value| {
            message["method"] == "textDocument/publishDiagnostics"
                && message["params"]["version"] == version
        }
    };
    wait_for(&mut client_read, is_checked(1)).await?;

    let position =
        json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 3 } });
    for id in 1..=REQUESTS {
        let completion = request(id, "textDocument/completion", position.clone());
        send(&mut client_write, completion).await?;
    }
    let changed = json!({
        "textDocument": { "uri": uri, "version": 2 },
        "contentChanges": [{ "text": "drop table t;\n" }],
    });
    send(
        &mut client_write,
        message("textDocument/didChange", changed),
    )
    .await?;
    let checked = wait_for(&mut client_read, |message| {
        // One that didn't read the old text yet gets an error.
        assert!(message["result"].is_null(), "it didn't wait: {message}");
        is_checked(2)(message)
    })
    .await?;
    assert!(checked.to_string().contains("banDropTable"), "{checked}");

    let last = REQUESTS + 1;
    let completion = request(last, "textDocument/completion", position);
    send(&mut client_write, completion).await?;
    send(
        &mut client_write,
        message("$/cancelRequest", json!({ "id": last })),
    )
    .await?;
    let cancelled = wait_for(&mut client_read, |message| message["id"] == last).await?;
    assert_eq!(cancelled["error"]["code"], -32800, "{cancelled}");

    // Resets the connections, so that the load ends, which the runtime waits for.
    drop(silent);
    server.abort();
    Ok(())
}

/// The diagnostics of a document checked while the database could not be reached miss the checks
/// against it. Once a diagnostics run finds the database reachable, they are checked again without
/// an edit of the document.
#[pgls_test_utils::db_test]
async fn test_diagnostics_are_checked_again_when_the_database_becomes_reachable(
    test_db: PgPool,
) -> Result<()> {
    // Without a backoff, every run tries to connect, so the first one after the database comes up
    // gets through.
    let factory = ServerFactory::default().with_workspace(Arc::new(WorkspaceServer::with_backoff(
        BackoffDurations {
            initial: Duration::ZERO,
            max: Duration::ZERO,
        },
    )));
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute("create table public.users (id int, name text);")
        .await
        .expect("Failed to setup test database");

    let proxy = DatabaseProxy::start(&test_db)?;
    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            host: Some("127.0.0.1".to_string()),
            port: Some(proxy.port),
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    let users = Server::uri("users.sql");
    server
        .open_named_document("select unknown from public.users;\n", users.clone(), "sql")
        .await?;
    let opened = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let published = receive_diagnostics(&mut receiver, opened.diagnostics_published).await?;
    assert!(
        !published
            .iter()
            .any(|params| params.diagnostics.iter().any(is_database_backed)),
        "{published:#?}"
    );

    // Opening another document runs its diagnostics, which find the database reachable.
    proxy.forward();
    server
        .open_named_document("select 1;\n", Server::uri("other.sql"), "sql")
        .await?;
    let reachable = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let published = receive_diagnostics(
        &mut receiver,
        reachable.diagnostics_published - opened.diagnostics_published,
    )
    .await?;
    let checked_again = published
        .iter()
        .rfind(|params| params.uri == users)
        .is_some_and(|params| params.diagnostics.iter().any(is_database_backed));
    assert!(checked_again, "{published:#?}");

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A document of another scheme with the path of an open file, like the `git:` side of a diff in
/// VS Code, has a workspace document of its own. Closing it used to close the document of the
/// file, and the next edit of the file was never analysed.
#[tokio::test]
async fn closing_a_document_of_another_scheme_keeps_the_file() -> Result<()> {
    let factory = ServerFactory::default();
    let (service, client) = factory.create(None).into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    let file = Server::uri("a.sql");
    let git = if cfg!(windows) {
        Uri::from_str("git:/z%3A/workspace/a.sql?%7B%22ref%22%3A%22HEAD%22%7D").unwrap()
    } else {
        Uri::from_str("git:/workspace/a.sql?%7B%22ref%22%3A%22HEAD%22%7D").unwrap()
    };

    server
        .open_named_document("select 1;", file.clone(), "sql")
        .await?;
    server
        .open_named_document("selec 1;", git.clone(), "sql")
        .await?;
    server
        .notify(
            "textDocument/didClose",
            DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: git },
            },
        )
        .await?;
    drain_notifications(&mut receiver);

    server
        .change_named_document(
            file.clone(),
            2,
            vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: "selec 1;".to_string(),
            }],
        )
        .await?;

    let published = wait_for_diagnostics(&mut receiver, 2).await?;
    assert_eq!(published.uri, file);
    assert!(!published.diagnostics.is_empty(), "{published:?}");

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// `pgls.executeStatement` without its arguments is an invalid request, not a panic.
#[tokio::test]
async fn execute_statement_without_arguments_is_invalid() -> Result<()> {
    let factory = ServerFactory::default();
    let (service, client) = factory.create(None).into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    for arguments in [vec![], vec![json!("not a statement"), json!(1)]] {
        let result: Result<Option<Value>> = server
            .request(
                "workspace/executeCommand",
                "_execute",
                ExecuteCommandParams {
                    command: "pgls.executeStatement".to_string(),
                    arguments,
                    work_done_progress_params: Default::default(),
                },
            )
            .await;
        let error = result.expect_err("expected an error response");
        let code = error
            .chain()
            .find_map(|error| error.downcast_ref::<jsonrpc::Error>())
            .map(|error| error.code);
        assert_eq!(code, Some(jsonrpc::ErrorCode::InvalidParams), "{error:?}");
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Inlay hints after multi-byte characters are positioned in UTF-16, and a range that ends past
/// the end of the document, as some clients send, still gets them.
#[pgls_test_utils::db_test]
async fn test_inlay_hints_utf16_and_out_of_range(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    test_db
        .execute(
            "create function make_point(x int, y int) returns int language sql as 'select x + y';",
        )
        .await
        .expect("Failed to setup test database");

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;
    server.load_configuration().await?;

    // No line break at the end: the document has lines 0 and 1.
    server
        .open_document("select 1;\nselect '😀', make_point(1, 2)")
        .await?;

    for end in [
        Position::new(1, 29),
        Position::new(1, 500),
        Position::new(2, 0),
    ] {
        let hints: Option<Vec<lsp::InlayHint>> = server
            .request(
                "textDocument/inlayHint",
                "inlay_hints",
                lsp::InlayHintParams {
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    text_document: TextDocumentIdentifier {
                        uri: Server::uri("document.sql"),
                    },
                    range: Range {
                        start: Position::new(0, 0),
                        end,
                    },
                },
            )
            .await?;
        let positions: Vec<_> = hints
            .context("expected inlay hints")?
            .into_iter()
            .map(|hint| hint.position)
            .collect();
        // `1` starts at UTF-16 column 24, 26 in bytes.
        assert_eq!(
            positions,
            [Position::new(1, 24), Position::new(1, 27)],
            "{end:?}"
        );
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

#[pgls_test_utils::db_test]
async fn test_fix_all_code_action(test_db: PgPool) -> Result<()> {
    let factory = ServerFactory::default();
    let mut fs = MemoryFileSystem::default();

    let mut conf = PartialConfiguration::init();
    conf.merge_with(PartialConfiguration {
        db: Some(PartialDatabaseConfiguration {
            database: Some(
                test_db
                    .connect_options()
                    .get_database()
                    .unwrap()
                    .to_string(),
            ),
            host: Some(test_db.connect_options().get_host().to_string()),
            ..Default::default()
        }),
        migrations: Some(PartialMigrationsConfiguration {
            tool: Some(MigrationTool::Dbmate),
            ..Default::default()
        }),
        ..Default::default()
    });
    fs.insert(
        Server::uri("postgres-language-server.jsonc")
            .to_file_path()
            .unwrap()
            .into_owned(),
        serde_json::to_string_pretty(&conf).unwrap(),
    );

    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, _) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    // The client supports versioned edits.
    server
        .initialize_with_capabilities(lsp::ClientCapabilities {
            workspace: Some(lsp::WorkspaceClientCapabilities {
                workspace_edit: Some(lsp::WorkspaceEditClientCapabilities {
                    document_changes: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await?;
    server.initialized().await?;
    server.load_configuration().await?;

    // The section runs outside a transaction, so adding `CONCURRENTLY` is a safe fix.
    let doc_url = Server::uri("test.sql");
    server
        .open_named_document(
            "-- migrate:up transaction:false\nreindex index my_index;\n",
            doc_url.clone(),
            "sql",
        )
        .await?;

    let code_actions = async |server: &mut Server, only: Vec<lsp::CodeActionKind>| {
        let response = server
            .request::<CodeActionParams, CodeActionResponse>(
                "textDocument/codeAction",
                "_code_action",
                CodeActionParams {
                    text_document: TextDocumentIdentifier {
                        uri: doc_url.clone(),
                    },
                    range: Range {
                        start: Position::new(0, 0),
                        end: Position::new(0, 0),
                    },
                    context: CodeActionContext {
                        only: Some(only),
                        ..Default::default()
                    },
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                },
            )
            .await
            .unwrap()
            .unwrap();
        response
            .into_iter()
            .filter_map(|action| match action {
                lsp::CodeActionOrCommand::CodeAction(action) => Some(action),
                lsp::CodeActionOrCommand::Command(_) => None,
            })
            .collect::<Vec<_>>()
    };

    // On save, editors ask for `source.fixAll.pgls`, or for one of its parents.
    for only in ["source.fixAll.pgls", "source.fixAll", "source"] {
        let actions = code_actions(&mut server, vec![lsp::CodeActionKind::from(only)]).await;
        let fix_all = actions
            .iter()
            .find(|action| action.title == "Apply all safe fixes")
            .unwrap_or_else(|| panic!("expected a fix-all action for {only}: {actions:#?}"));
        assert_eq!(
            fix_all.kind,
            Some(lsp::CodeActionKind::from("source.fixAll.pgls"))
        );
        let Some(lsp::DocumentChanges::Edits(changes)) = fix_all
            .edit
            .as_ref()
            .and_then(|edit| edit.document_changes.as_ref())
        else {
            panic!("expected versioned edits: {fix_all:#?}");
        };
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].text_document.uri, doc_url);
        assert_eq!(changes[0].text_document.version, Some(0));
        let [lsp::OneOf::Left(edit)] = changes[0].edits.as_slice() else {
            panic!("expected one text edit: {changes:#?}");
        };
        assert_eq!(edit.range.start.line, 1);
        assert_eq!(edit.range.end.line, 1);
        let mut line = "reindex index my_index;".to_string();
        line.replace_range(
            edit.range.start.character as usize..edit.range.end.character as usize,
            &edit.new_text,
        );
        assert_eq!(line.to_lowercase(), "reindex index concurrently my_index;");
    }

    // Quick fixes don't come with the fix-all action.
    let actions = code_actions(&mut server, vec![lsp::CodeActionKind::QUICKFIX]).await;
    assert!(
        actions
            .iter()
            .all(|action| action.title != "Apply all safe fixes"),
        "{actions:#?}"
    );

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// Waits for the next diagnostics of the document at `uri`.
async fn wait_for_diagnostics_of(
    receiver: &mut Receiver<ServerNotification>,
    uri: &Uri,
) -> Result<Vec<lsp::Diagnostic>> {
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            match receiver.next().await {
                Some(ServerNotification::PublishDiagnostics(params)) if &params.uri == uri => {
                    return Ok(params.diagnostics);
                }
                Some(_) => {}
                None => bail!("the server closed the connection"),
            }
        }
    })
    .await
    .with_context(|| format!("timed out waiting for diagnostics of {}", uri.as_str()))?
}

/// The severities of the `banDropColumn` diagnostics.
fn ban_drop_column_severities(diagnostics: &[lsp::Diagnostic]) -> Vec<lsp::DiagnosticSeverity> {
    diagnostics
        .iter()
        .filter(|diagnostic| {
            matches!(
                &diagnostic.code,
                Some(lsp::NumberOrString::String(code)) if code == "lint/banDropColumn"
            )
        })
        .filter_map(|diagnostic| diagnostic.severity)
        .collect()
}

/// Opens a document that drops a column, and returns the severities of its `banDropColumn`
/// diagnostics.
async fn open_and_check(
    server: &mut Server,
    receiver: &mut Receiver<ServerNotification>,
    uri: Uri,
) -> Result<Vec<lsp::DiagnosticSeverity>> {
    server
        .open_named_document("alter table users drop column name;", uri.clone(), "sql")
        .await?;
    Ok(ban_drop_column_severities(
        &wait_for_diagnostics_of(receiver, &uri).await?,
    ))
}

/// A configuration file below the workspace root applies to the files in its directory, and the
/// server picks up configuration files that are created or deleted while it runs.
#[tokio::test]
async fn nested_configuration_files_apply_to_their_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let write_config = |directory: &str, content: &str| -> Result<()> {
        let directory = root.path().join(directory);
        std::fs::create_dir_all(&directory)?;
        std::fs::write(directory.join(ConfigName::pgls_jsonc()), content)?;
        Ok(())
    };
    write_config("", "{}")?;
    write_config("db1", r#"{ "linter": { "enabled": false } }"#)?;
    write_config(
        "db2",
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    )?;

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let document = |path: &str| Uri::from_file_path(root.path().join(path)).unwrap();

    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("a.sql")).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("db1/a.sql")).await?,
        []
    );
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("db2/schema/a.sql")).await?,
        [lsp::DiagnosticSeverity::ERROR]
    );

    // A configuration file created while the server runs.
    write_config("db3", r#"{ "linter": { "enabled": false } }"#)?;
    server
        .notify(
            "workspace/didChangeWatchedFiles",
            DidChangeWatchedFilesParams {
                changes: vec![FileEvent {
                    uri: document("db3/postgres-language-server.jsonc"),
                    typ: FileChangeType::CREATED,
                }],
            },
        )
        .await?;
    drain_notifications(&mut receiver);
    // The reload can come after the document is first checked.
    server
        .open_named_document(
            "alter table users drop column name;",
            document("db3/a.sql"),
            "sql",
        )
        .await?;
    wait_for_severities(&mut receiver, &document("db3/a.sql"), &[]).await?;

    // A deleted one no longer applies, and the open documents are checked again.
    std::fs::remove_file(root.path().join("db1").join(ConfigName::pgls_jsonc()))?;
    drain_notifications(&mut receiver);
    server
        .notify(
            "workspace/didChangeWatchedFiles",
            DidChangeWatchedFilesParams {
                changes: vec![FileEvent {
                    uri: document("db1/postgres-language-server.jsonc"),
                    typ: FileChangeType::DELETED,
                }],
            },
        )
        .await?;
    // Diagnostics published before the deletion can still be on their way.
    let db1 = document("db1/a.sql");
    let refreshed = tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            let diagnostics = wait_for_diagnostics_of(&mut receiver, &db1).await?;
            if !ban_drop_column_severities(&diagnostics).is_empty() {
                return Ok::<_, Error>(ban_drop_column_severities(&diagnostics));
            }
        }
    })
    .await
    .context("the diagnostics were not refreshed after deleting the configuration file")??;
    assert_eq!(refreshed, [lsp::DiagnosticSeverity::WARNING]);

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// Waits until the diagnostics of the document at `uri` have the given `banDropColumn` severities.
async fn wait_for_severities(
    receiver: &mut Receiver<ServerNotification>,
    uri: &Uri,
    expected: &[lsp::DiagnosticSeverity],
) -> Result<()> {
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        loop {
            let diagnostics = wait_for_diagnostics_of(receiver, uri).await?;
            if ban_drop_column_severities(&diagnostics) == expected {
                return Ok::<_, Error>(());
            }
        }
    })
    .await
    .with_context(|| format!("the diagnostics of {} were not refreshed", uri.as_str()))?
}

/// A workspace folder added after the initialization gets its own project with its configuration,
/// and a removed one no longer applies.
#[tokio::test]
async fn workspace_folders_can_be_added_and_removed() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (folder, configuration) in [
        ("one", "{}"),
        (
            "two",
            r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
    ] {
        std::fs::create_dir_all(root.path().join(folder))?;
        std::fs::write(
            root.path().join(folder).join(ConfigName::pgls_jsonc()),
            configuration,
        )?;
    }
    let folder = |name: &str| WorkspaceFolder {
        uri: Uri::from_file_path(root.path().join(name)).unwrap(),
        name: name.to_string(),
    };

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);

    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_folders(folder("one").uri, Some(vec![folder("one")]))
        .await?;
    server.initialized().await?;

    // Outside of every workspace folder, the project of the shallowest one applies.
    let document = Uri::from_file_path(root.path().join("two").join("a.sql")).unwrap();
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document.clone()).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );

    let change = |added: Vec<WorkspaceFolder>, removed: Vec<WorkspaceFolder>| {
        DidChangeWorkspaceFoldersParams {
            event: WorkspaceFoldersChangeEvent { added, removed },
        }
    };

    server
        .notify(
            "workspace/didChangeWorkspaceFolders",
            change(vec![folder("two")], vec![]),
        )
        .await?;
    wait_for_severities(&mut receiver, &document, &[lsp::DiagnosticSeverity::ERROR]).await?;

    server
        .notify(
            "workspace/didChangeWorkspaceFolders",
            change(vec![], vec![folder("two")]),
        )
        .await?;
    wait_for_severities(
        &mut receiver,
        &document,
        &[lsp::DiagnosticSeverity::WARNING],
    )
    .await?;

    server.shutdown().await?;
    reader.abort();

    Ok(())
}

/// A burst of configuration file changes, e.g. from a `git checkout`, reloads the configuration
/// once, and a change in a folder the nested configuration search skips doesn't reload it.
#[tokio::test]
async fn configuration_changes_are_coalesced() -> Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join(ConfigName::pgls_jsonc());
    std::fs::write(&config, "{}")?;
    let skipped = root
        .path()
        .join("node_modules/pkg")
        .join(ConfigName::pgls_jsonc());
    std::fs::create_dir_all(skipped.parent().unwrap())?;
    std::fs::write(&skipped, r#"{ "linter": { "enabled": false } }"#)?;

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let document = Uri::from_file_path(root.path().join("a.sql")).unwrap();
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document.clone()).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );

    let changed = |path: &Path| DidChangeWatchedFilesParams {
        changes: vec![FileEvent {
            uri: Uri::from_file_path(path).unwrap(),
            typ: FileChangeType::CHANGED,
        }],
    };
    // Counts the times the diagnostics of the document are refreshed within a second.
    async fn refreshes(receiver: &mut Receiver<ServerNotification>, uri: &Uri) -> usize {
        let mut refreshes = 0;
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while let Some(notification) = receiver.next().await {
                if let ServerNotification::PublishDiagnostics(params) = notification
                    && &params.uri == uri
                {
                    refreshes += 1;
                }
            }
        })
        .await;
        refreshes
    }

    server
        .notify("workspace/didChangeWatchedFiles", changed(&skipped))
        .await?;
    assert_eq!(
        refreshes(&mut receiver, &document).await,
        0,
        "a configuration file in node_modules reloaded the configuration"
    );

    for _ in 0..5 {
        server
            .notify("workspace/didChangeWatchedFiles", changed(&config))
            .await?;
    }
    assert_eq!(refreshes(&mut receiver, &document).await, 1);

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A workspace folder whose configuration file is broken keeps its own project with the default
/// settings, and a file outside every workspace folder gets the defaults too. Neither gets the
/// settings of another folder, which could point at another database.
#[tokio::test]
async fn files_never_get_the_settings_of_another_workspace_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (folder, configuration) in [
        (
            "one",
            r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
        ),
        ("two", "{ this is not json"),
    ] {
        std::fs::create_dir_all(root.path().join(folder))?;
        std::fs::write(
            root.path().join(folder).join(ConfigName::pgls_jsonc()),
            configuration,
        )?;
    }
    let folder = |name: &str| WorkspaceFolder {
        uri: Uri::from_file_path(root.path().join(name)).unwrap(),
        name: name.to_string(),
    };

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_folders(folder("one").uri, Some(vec![folder("one"), folder("two")]))
        .await?;
    server.initialized().await?;

    let document = |path: &str| Uri::from_file_path(root.path().join(path)).unwrap();
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("one/a.sql")).await?,
        [lsp::DiagnosticSeverity::ERROR]
    );
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("two/a.sql")).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document("elsewhere/a.sql")).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Answers every request of the server and forwards the params of `client/registerCapability`.
async fn registration_capturing_client_handler<I, O>(
    mut stream: I,
    mut sink: O,
    mut registrations: Sender<Value>,
) where
    I: Stream<Item = jsonrpc::Request> + Unpin,
    O: Sink<Response> + Unpin,
{
    while let Some(req) = stream.next().await {
        if req.method() == "client/registerCapability"
            && let Some(params) = req.params()
        {
            let _ = registrations.send(params.clone()).await;
        }
        if let Some(id) = req.id() {
            sink.send(Response::from_ok(id.clone(), Value::Null))
                .await
                .ok();
        }
    }
}

/// The glob patterns of the next `workspace/didChangeWatchedFiles` registration, as strings or as
/// `<baseUri> <pattern>` for relative patterns.
async fn next_watched_files_registration(
    registrations: &mut Receiver<Value>,
) -> Result<Vec<String>> {
    loop {
        let registration = tokio::time::timeout(NOTIFICATION_TIMEOUT, registrations.next())
            .await
            .context("no client/registerCapability request")?
            .context("the server closed the connection")?;
        let watchers: Vec<Value> = registration["registrations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|registration| registration["method"] == "workspace/didChangeWatchedFiles")
            .flat_map(|registration| {
                registration["registerOptions"]["watchers"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        if watchers.is_empty() {
            continue;
        }
        return Ok(watchers
            .iter()
            .map(|watcher| match &watcher["globPattern"] {
                Value::String(glob) => glob.clone(),
                relative => format!(
                    "{} {}",
                    relative["baseUri"].as_str().unwrap_or_default(),
                    relative["pattern"].as_str().unwrap_or_default()
                ),
            })
            .collect());
    }
}

/// The server watches the configuration files below every workspace folder, also the ones added
/// later, with relative patterns if the client supports them.
#[tokio::test]
async fn the_configuration_files_of_every_workspace_folder_are_watched() -> Result<()> {
    let root = tempfile::tempdir()?;
    for folder in ["one", "two", "three"] {
        std::fs::create_dir_all(root.path().join(folder))?;
        std::fs::write(
            root.path().join(folder).join(ConfigName::pgls_jsonc()),
            "{}",
        )?;
    }
    let folder = |name: &str| WorkspaceFolder {
        uri: Uri::from_file_path(root.path().join(name)).unwrap(),
        name: name.to_string(),
    };
    let glob = |name: &str| {
        format!(
            "{}/**/{}",
            root.path()
                .join(name)
                .display()
                .to_string()
                .replace('\\', "/"),
            ConfigName::pgls_jsonc()
        )
    };

    for relative_patterns in [false, true] {
        let factory = ServerFactory::default();
        let (service, client) = factory
            .create_with_fs(
                None,
                DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
            )
            .into_inner();
        let (stream, sink) = client.split();
        let mut server = Server::new(service);
        let (sender, mut registrations) = channel(Client::CHANNEL_BUFFER_SIZE);
        let reader = tokio::spawn(registration_capturing_client_handler(stream, sink, sender));

        let capabilities = ClientCapabilities {
            workspace: Some(lsp::WorkspaceClientCapabilities {
                did_change_watched_files: Some(lsp::DidChangeWatchedFilesClientCapabilities {
                    dynamic_registration: Some(true),
                    relative_pattern_support: Some(relative_patterns),
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        // No root URI, only workspace folders.
        server
            .initialize_with_options(None, Some(vec![folder("one"), folder("two")]), capabilities)
            .await?;
        server.initialized().await?;

        let expected = |name: &str| {
            if relative_patterns {
                format!(
                    "{} **/{}",
                    folder(name).uri.as_str(),
                    ConfigName::pgls_jsonc()
                )
            } else {
                glob(name)
            }
        };
        let patterns = next_watched_files_registration(&mut registrations).await?;
        for name in ["one", "two"] {
            assert!(
                patterns.contains(&expected(name)),
                "folder `{name}` is not watched: {patterns:?}"
            );
        }

        server
            .notify(
                "workspace/didChangeWorkspaceFolders",
                lsp::DidChangeWorkspaceFoldersParams {
                    event: lsp::WorkspaceFoldersChangeEvent {
                        added: vec![folder("three")],
                        removed: vec![folder("one")],
                    },
                },
            )
            .await?;
        let patterns = next_watched_files_registration(&mut registrations).await?;
        assert!(
            patterns.contains(&expected("three")),
            "the added folder is not watched: {patterns:?}"
        );
        assert!(
            !patterns.contains(&expected("one")),
            "the removed folder is still watched: {patterns:?}"
        );

        server.shutdown().await?;
        reader.abort();
    }
    Ok(())
}

/// A change of a file that a configuration extends, here outside the workspace folder, reloads
/// the configuration.
#[tokio::test]
async fn a_change_of_an_extended_file_reloads_the_configuration() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    let shared = root.path().join("shared").join("base.jsonc");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(shared.parent().unwrap())?;
    std::fs::write(
        workspace.join(ConfigName::pgls_jsonc()),
        r#"{ "extends": ["../shared/base.jsonc"] }"#,
    )?;
    std::fs::write(&shared, "{}")?;

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(workspace.clone()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(&workspace).unwrap())
        .await?;
    server.initialized().await?;

    let document = Uri::from_file_path(workspace.join("a.sql")).unwrap();
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document.clone()).await?,
        [lsp::DiagnosticSeverity::WARNING]
    );

    std::fs::write(
        &shared,
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    )?;
    drain_notifications(&mut receiver);
    server
        .notify(
            "workspace/didChangeWatchedFiles",
            DidChangeWatchedFilesParams {
                changes: vec![FileEvent {
                    uri: Uri::from_file_path(&shared).unwrap(),
                    typ: FileChangeType::CHANGED,
                }],
            },
        )
        .await?;
    wait_for_severities(&mut receiver, &document, &[lsp::DiagnosticSeverity::ERROR]).await?;

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Writes the schema of `pool` to `path`, like `schema-export`.
async fn export_schema(pool: &PgPool, path: &Path) -> Result<()> {
    let snapshot = pgls_catalog::Snapshot::load(pool).await?;
    std::fs::write(path, serde_json::to_string(&snapshot)?)?;
    Ok(())
}

/// Without a database, the type checks use the catalog of `db.schemaFile`, and a change of the
/// file reloads it.
#[pgls_test_utils::db_test]
async fn a_change_of_the_schema_file_reloads_it(test_db: PgPool) -> Result<()> {
    test_db
        .execute("create table schema_file_items (id int)")
        .await?;
    let root = tempfile::tempdir()?;
    let schema_file = root.path().join("schema.json");
    export_schema(&test_db, &schema_file).await?;
    std::fs::write(
        root.path().join(ConfigName::pgls_jsonc()),
        r#"{ "db": { "disableConnection": true, "schemaFile": "schema.json" } }"#,
    )?;

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let document = Uri::from_file_path(root.path().join("a.sql")).unwrap();
    server
        .open_named_document(
            "select name from schema_file_items;",
            document.clone(),
            "sql",
        )
        .await?;
    let unknown_column =
        |diagnostics: &[lsp::Diagnostic]| diagnostics.iter().any(is_database_backed);
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        while !unknown_column(&wait_for_diagnostics_of(&mut receiver, &document).await?) {}
        anyhow::Ok(())
    })
    .await
    .context("the type checks didn't use the schema file")??;

    test_db
        .execute("alter table schema_file_items add column name text")
        .await?;
    export_schema(&test_db, &schema_file).await?;
    drain_notifications(&mut receiver);
    server
        .notify(
            "workspace/didChangeWatchedFiles",
            DidChangeWatchedFilesParams {
                changes: vec![FileEvent {
                    uri: Uri::from_file_path(&schema_file).unwrap(),
                    typ: FileChangeType::CHANGED,
                }],
            },
        )
        .await?;
    tokio::time::timeout(NOTIFICATION_TIMEOUT, async {
        while unknown_column(&wait_for_diagnostics_of(&mut receiver, &document).await?) {}
        anyhow::Ok(())
    })
    .await
    .context("the schema file wasn't reloaded")??;

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// The user configuration and the files a configuration extends are watched too.
#[tokio::test]
async fn the_user_configuration_and_extended_files_are_watched() -> Result<()> {
    let user_config_directory = if cfg!(windows) {
        PathBuf::from("z:\\config\\postgres-language-server")
    } else {
        PathBuf::from("/config/postgres-language-server")
    };
    let mut fs = MemoryFileSystem::default();
    fs.set_user_config_directories(vec![user_config_directory.clone()]);
    let workspace = Server::uri("").to_file_path().unwrap().into_owned();
    fs.insert(
        workspace.join(ConfigName::pgls_jsonc()),
        r#"{ "extends": ["../shared/base.jsonc"] }"#.to_string(),
    );
    let shared = workspace
        .parent()
        .unwrap()
        .join("shared")
        .join("base.jsonc");
    fs.insert(shared.clone(), "{}".to_string());

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(None, DynRef::Owned(Box::new(fs)))
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut registrations) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(registration_capturing_client_handler(stream, sink, sender));

    server.initialize().await?;
    server.initialized().await?;

    let patterns = next_watched_files_registration(&mut registrations).await?;
    let glob = |path: &Path| path.display().to_string().replace('\\', "/");
    for file in [shared, user_config_directory.join(ConfigName::pgls_jsonc())] {
        assert!(
            patterns.contains(&glob(&file)),
            "{} is not watched: {patterns:?}",
            file.display()
        );
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Relative paths of the root configuration, here `migrations.migrationsDir`, are relative to the
/// folder of the configuration file, like in a nested one, not to the working directory of the
/// server process (Neovim started elsewhere, the daemon, another workspace folder).
#[tokio::test]
async fn relative_paths_of_the_root_configuration_are_relative_to_its_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;
    let migrations = r#"{ "migrations": { "migrationsDir": "migrations", "after": 5 } }"#;
    for directory in [root.path().to_path_buf(), root.path().join("sub")] {
        std::fs::create_dir_all(&directory)?;
        std::fs::write(directory.join(ConfigName::pgls_jsonc()), migrations)?;
    }

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            // The server process runs somewhere else than the workspace.
            DynRef::Owned(Box::new(OsFileSystem::new(elsewhere.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let document = |path: &str| Uri::from_file_path(root.path().join(path)).unwrap();
    // `banDropColumn` only runs on migrations once `migrations` is configured, and migrations up
    // to `after` are ignored.
    for directory in ["sub/", ""] {
        assert_eq!(
            open_and_check(
                &mut server,
                &mut receiver,
                document(&format!("{directory}migrations/0001_init.sql"))
            )
            .await?,
            [],
            "{directory}migrations/0001_init.sql"
        );
        assert_eq!(
            open_and_check(
                &mut server,
                &mut receiver,
                document(&format!("{directory}migrations/0009_later.sql"))
            )
            .await?,
            [lsp::DiagnosticSeverity::WARNING],
            "{directory}migrations/0009_later.sql is not recognised as a migration"
        );
    }

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// Reloading the root configuration replaces its settings, so a section removed from the file
/// goes back to its defaults, like in a nested configuration.
#[tokio::test]
async fn a_section_removed_from_the_configuration_goes_back_to_its_defaults() -> Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join(ConfigName::pgls_jsonc());
    std::fs::write(
        &config,
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    )?;

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root.path().to_path_buf()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_root(Uri::from_file_path(root.path()).unwrap())
        .await?;
    server.initialized().await?;

    let document = Uri::from_file_path(root.path().join("a.sql")).unwrap();
    assert_eq!(
        open_and_check(&mut server, &mut receiver, document.clone()).await?,
        [lsp::DiagnosticSeverity::ERROR]
    );

    std::fs::write(&config, "{}")?;
    drain_notifications(&mut receiver);
    server
        .notify(
            "workspace/didChangeWatchedFiles",
            DidChangeWatchedFilesParams {
                changes: vec![FileEvent {
                    uri: Uri::from_file_path(&config).unwrap(),
                    typ: FileChangeType::CHANGED,
                }],
            },
        )
        .await?;
    wait_for_severities(
        &mut receiver,
        &document,
        &[lsp::DiagnosticSeverity::WARNING],
    )
    .await
    .context("the removed `linter` section still applies after the reload")?;

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A file opened by its real path belongs to the workspace folder that was opened through a
/// symlink, instead of getting the defaults of a file outside every folder.
#[cfg(unix)]
#[tokio::test]
async fn files_opened_by_their_real_path_belong_to_a_symlinked_folder() -> Result<()> {
    let root = tempfile::tempdir()?;
    // On macOS, the temporary directory is itself below a symlink (`/var` -> `/private/var`).
    let root_path = root.path().canonicalize()?;
    let real = root_path.join("real");
    std::fs::create_dir_all(&real)?;
    std::fs::write(
        real.join(ConfigName::pgls_jsonc()),
        r#"{ "linter": { "rules": { "banDropColumn": "error" } } }"#,
    )?;
    let link = root_path.join("link");
    std::os::unix::fs::symlink(&real, &link)?;
    let folder = WorkspaceFolder {
        uri: Uri::from_file_path(&link).unwrap(),
        name: "link".to_string(),
    };

    let factory = ServerFactory::default();
    let (service, client) = factory
        .create_with_fs(
            None,
            DynRef::Owned(Box::new(OsFileSystem::new(root_path.clone()))),
        )
        .into_inner();
    let (stream, sink) = client.split();
    let mut server = Server::new(service);
    let (sender, mut receiver) = channel(Client::CHANNEL_BUFFER_SIZE);
    let reader = tokio::spawn(Client::run(stream, sink, sender));

    server
        .initialize_with_folders(folder.uri.clone(), Some(vec![folder]))
        .await?;
    server.initialized().await?;

    assert_eq!(
        open_and_check(
            &mut server,
            &mut receiver,
            Uri::from_file_path(real.join("a.sql")).unwrap()
        )
        .await?,
        [lsp::DiagnosticSeverity::ERROR]
    );

    server.shutdown().await?;
    reader.abort();
    Ok(())
}

/// A migration runs outside of the editor. The next save notices it: the error about the missing table
/// goes away, and completions know its columns. The same for an edit, and nothing is published
/// again for a schema that didn't change.
#[pgls_test_utils::db_test]
async fn a_migration_elsewhere_is_noticed(test_db: PgPool) -> Result<()> {
    let (mut server, mut receiver, reader) = server_of_database(&test_db).await?;
    let text = "select id from public.users;\nselect id from public.posts;\n";
    server.open_document(text).await?;
    let before = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let shown = receive_diagnostics(&mut receiver, before.diagnostics_published).await?;
    let missing = |published: &PublishDiagnosticsParams| -> Vec<&'static str> {
        ["users", "posts"]
            .into_iter()
            .filter(|table| {
                let is_missing = |diagnostic: &lsp::Diagnostic| diagnostic.message.contains(table);
                published.diagnostics.iter().any(is_missing)
            })
            .collect()
    };
    assert_eq!(
        missing(shown.last().context("diagnostics")?),
        ["users", "posts"]
    );
    async fn save(server: &mut Server) -> Result<()> {
        let uri = Server::uri("document.sql");
        let text_document = TextDocumentIdentifier { uri };
        let params = serde_json::json!({ "textDocument": text_document });
        server.notify("textDocument/didSave", params).await
    }

    test_db
        .execute("create table users (id int, zebra int)")
        .await?;
    save(&mut server).await?;
    let saved = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let count = saved.diagnostics_published - before.diagnostics_published;
    let shown = receive_diagnostics(&mut receiver, count).await?;
    assert_eq!(missing(shown.last().context("diagnostics")?), ["posts"]);

    // Writes that don't change the schema.
    let mut same = saved;
    for attempt in 1.. {
        let write = "insert into users values (1, 1); truncate users; \
             create temp table if not exists t (id int);";
        test_db.execute(write).await?;
        save(&mut server).await?;
        let published = same.diagnostics_published;
        same = server.wait_until_idle(IDLE_TIMEOUT).await?;
        if same.diagnostics_published == published {
            break;
        }
        // Tests on other databases of the server changed its roles.
        receive_diagnostics(&mut receiver, same.diagnostics_published - published).await?;
        assert!(
            attempt < 10,
            "documents are checked again without a schema change"
        );
    }

    test_db.execute("create table posts (id int)").await?;
    server.replace_document(1, format!("{text}\n")).await?;
    let edited = server.wait_until_idle(IDLE_TIMEOUT).await?;
    let count = edited.diagnostics_published - same.diagnostics_published;
    let shown = receive_diagnostics(&mut receiver, count).await?;
    let shown = shown.last().context("diagnostics")?;
    assert_eq!((shown.version, missing(shown)), (Some(1), vec![]));

    server.shutdown().await?;
    reader.abort();
    Ok(())
}
