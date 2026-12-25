//! Schema export command.
//!
//! This command connects to a PostgreSQL database and exports the database snapshot as JSON,
//! which `db.schemaFile`, `check --schema-file` and the WASM bindings load.

use pgls_catalog::Snapshot;
use pgls_console::{ConsoleExt, EnvConsole, markup};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::CliDiagnostic;

/// How long to try to connect, sqlx's default. sqlx retries a refused connection for as long, so
/// that a database that is starting up is reached.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a query of [`Snapshot::load`] may wait for the connection. The load starts all its
/// queries at once and they share one connection, so the last one waits for all the others, which
/// takes more than sqlx's default of 30 seconds if a round trip takes 600 ms. Five minutes are
/// ample for that and still end an export that is stuck.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Export the database schema to JSON.
///
/// # Arguments
/// * `connection_string` - PostgreSQL connection string
/// * `output_path` - Optional path to write the JSON output (stdout if None)
pub(crate) async fn run_schema_export(
    connection_string: &str,
    output_path: Option<&Path>,
) -> Result<(), CliDiagnostic> {
    let mut console = EnvConsole::default();

    // Only print progress to stderr if we're writing to stdout,
    // so the JSON output is clean and can be piped
    let write_to_stdout = output_path.is_none();

    if !write_to_stdout {
        console.log(markup! {
            "Connecting to database..."
        });
    }

    // Connect to the database
    let pool = connect(connection_string, CONNECT_TIMEOUT).await?;

    if !write_to_stdout {
        console.log(markup! {
            "Loading the database schema..."
        });
    }

    // Load the database snapshot
    let snapshot = Snapshot::load(&pool).await.map_err(|e| {
        CliDiagnostic::io_error(std::io::Error::other(format!(
            "Failed to load the database schema: {e}"
        )))
    })?;

    if !write_to_stdout {
        console.log(markup! {
            "Serializing schema..."
        });
    }

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&snapshot).map_err(|e| {
        CliDiagnostic::io_error(std::io::Error::other(format!(
            "Failed to serialize schema: {e}"
        )))
    })?;

    // Write output
    if let Some(path) = output_path {
        std::fs::write(path, &json).map_err(|e| {
            CliDiagnostic::io_error(std::io::Error::other(format!(
                "Failed to write output file: {e}"
            )))
        })?;

        console.log(markup! {
            "Schema exported to "<Emphasis>{path.display().to_string()}</Emphasis>
        });

        // Print summary
        console.log(markup! {
            "\nSchema summary:"
        });
        console.log(markup! {
            "  Schemas: "{snapshot.schemas.len().to_string()}
        });
        console.log(markup! {
            "  Tables: "{snapshot.tables.len().to_string()}
        });
        console.log(markup! {
            "  Functions: "{snapshot.functions.len().to_string()}
        });
        console.log(markup! {
            "  Types: "{snapshot.types.len().to_string()}
        });
    } else {
        // Write to stdout
        std::io::stdout().write_all(json.as_bytes()).map_err(|e| {
            CliDiagnostic::io_error(std::io::Error::other(format!(
                "Failed to write to stdout: {e}"
            )))
        })?;
        std::io::stdout().write_all(b"\n").map_err(|e| {
            CliDiagnostic::io_error(std::io::Error::other(format!(
                "Failed to write to stdout: {e}"
            )))
        })?;
    }

    Ok(())
}

/// Opens the pool of the export. It has a single connection, so that a role with a low connection
/// limit can export.
async fn connect(
    connection_string: &str,
    connect_timeout: Duration,
) -> Result<PgPool, CliDiagnostic> {
    let connecting = async {
        // PgBouncer refuses a login with this parameter of sqlx by default.
        let options = connection_string
            .parse::<PgConnectOptions>()?
            .extra_float_digits(None);
        PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            // The queries follow each other directly, so testing the connection before each only adds
            // a round trip.
            .test_before_acquire(false)
            .connect_with(options)
            .await
    };

    // The pool would try to connect for as long as `ACQUIRE_TIMEOUT`.
    let reason = match tokio::time::timeout(connect_timeout, connecting).await {
        Ok(Ok(pool)) => return Ok(pool),
        Ok(Err(e)) => e.to_string(),
        Err(_) => format!("no connection within {} seconds", connect_timeout.as_secs()),
    };
    Err(CliDiagnostic::io_error(std::io::Error::other(format!(
        "Failed to connect to database: {reason}"
    ))))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sqlx::PgPool;

    use super::{CONNECT_TIMEOUT, connect};

    /// The queries of the snapshot share one connection, so on a slow one the last of them waits
    /// for longer than sqlx's default of 30 seconds.
    #[pgls_test_utils::db_test]
    async fn a_query_waits_minutes_for_the_connection(test_db: PgPool) {
        let options = test_db.connect_options();
        let url = format!(
            "postgres://postgres:postgres@{}:{}/{}",
            options.get_host(),
            options.get_port(),
            options.get_database().unwrap()
        );
        let pool = connect(&url, CONNECT_TIMEOUT).await.unwrap();
        let held = pool.acquire().await.unwrap();
        let mut waiting = std::pin::pin!(pool.acquire());

        // While the clock is paused, tokio skips to the next timer, so this takes no time.
        tokio::time::pause();
        let waited = tokio::time::timeout(Duration::from_secs(4 * 60), &mut waiting).await;
        tokio::time::resume();
        assert!(waited.is_err(), "the pool gave up: {waited:?}");

        drop(held);
        waiting.await.unwrap();
    }

    /// A PgBouncer with default settings refuses startup parameters that it doesn't know.
    #[pgls_test_utils::db_test]
    async fn connects_through_pgbouncer(test_db: PgPool) {
        let options = test_db.connect_options();
        let port =
            pgls_test_utils::pgbouncer::spawn(options.get_host(), options.get_port()).unwrap();
        let url = format!(
            "postgres://postgres:postgres@127.0.0.1:{port}/{}",
            options.get_database().unwrap()
        );
        let pool = connect(&url, CONNECT_TIMEOUT).await.unwrap();
        pgls_catalog::Snapshot::load(&pool).await.unwrap();
    }

    /// The timeout for the queries doesn't apply to an unreachable host.
    #[tokio::test]
    async fn an_unanswered_connect_fails_at_its_own_timeout() {
        // The system accepts the connection, but nothing answers on it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let error = connect(
            &format!("postgres://postgres@127.0.0.1:{port}/postgres"),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();

        assert!(
            format!("{error:?}").contains("no connection within 1 seconds"),
            "{error:?}"
        );
    }
}
