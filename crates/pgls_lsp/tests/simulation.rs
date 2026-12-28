//! Random editor sessions against the language server, see [`pgls_lsp::testing::simulation`].

#![allow(
    clippy::unwrap_used,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use pgls_lsp::testing::simulation::{Simulation, TestDatabase};
use sqlx::{Executor, PgPool};

/// The number of sessions without a database, without `PROPTEST_CASES`.
const SESSIONS_DEFAULT: u32 = 64;

/// The number of sessions with a database, without `PROPTEST_CASES`. Each loads the snapshot a
/// few times, so they take longer.
const DATABASE_SESSIONS_DEFAULT: u32 = 16;

/// The number of sessions with a burst, without `BURST_SESSIONS`.
const BURST_SESSIONS_DEFAULT: u64 = 48;

/// Hundreds of edits and requests that arrive at once: every request sees the edits before it, and
/// the server has the text of the client at the end.
#[test]
fn simulated_bursts() {
    Simulation::run_bursts(BURST_SESSIONS_DEFAULT);
}

#[test]
fn simulated_sessions() {
    Simulation::run_random(None, SESSIONS_DEFAULT);
}

#[pgls_test_utils::db_test]
async fn simulated_sessions_with_database(test_db: PgPool) {
    // Lets the snapshot fail for `test_login`, see `DatabaseFault::PermissionDenied`. Superusers,
    // like the user of the other faults, still read `pg_proc`.
    test_db
        .execute("revoke select on pg_catalog.pg_proc from public")
        .await
        .unwrap();
    let database = TestDatabase::new(&test_db, &pgls_test_utils::db::database_url().unwrap());
    // A session runs on a runtime of its own.
    tokio::task::spawn_blocking(move || {
        Simulation::run_random(Some(database), DATABASE_SESSIONS_DEFAULT);
    })
    .await
    .unwrap();
}
