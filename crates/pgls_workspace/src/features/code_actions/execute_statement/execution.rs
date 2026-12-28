use std::{
    future::Future,
    io,
    time::{Duration, Instant},
};

use futures::{
    FutureExt, TryStreamExt,
    channel::oneshot,
    future::{self, BoxFuture},
};
use pgls_line_index::offset_of_char_position;
use pgls_query::{NodeEnum, protobuf::AlterTableCmd};
use sqlx::{
    Column, Either, Executor, PgConnection, Row, SqlSafeStr, Statement, ValueRef,
    postgres::{PgColumn, PgDatabaseError, PgErrorPosition, PgRow},
};
use tracing::instrument::WithSubscriber;

use super::{
    EXECUTE_STATEMENT_MAX_RESULT_SIZE, EXECUTE_STATEMENT_MAX_ROWS,
    EXECUTE_STATEMENT_MAX_VALUE_SIZE, ExecuteStatementError, ExecuteStatementResult, notices,
};
use crate::diagnostics::is_connection_failure;
use crate::workspace::server::DatabasePools;

/// The cursor that a query runs in, so that Postgres stops once it produced the rows the result
/// holds.
const CURSOR: &str = "pgls_statement";

/// How long a cancelled statement may keep running before it is cancelled again.
const CANCEL_RETRY_PERIOD: Duration = Duration::from_millis(100);

/// The most cancels sent for one execution. Each takes a connection of the pool, and a
/// statement that ignores this many doesn't react to cancels.
const CANCEL_ATTEMPTS_MAX: usize = 50;

/// How long an execution waits for an answer of the database that takes a round trip, and how much
/// longer than its `statement_timeout` for one of the statement: when that ends, Postgres cancels
/// the statement and says so. A cancelled statement has this long to end, whatever its timeout.
///
/// Without it, a connection that died without a word, e.g. because the computer slept or a VPN
/// dropped, holds the statement, a thread and a place in the pool until the operating system gives
/// up, after about two hours. A distant database takes a fraction of a second.
const ANSWER_WAIT_MAX: Duration = Duration::from_secs(10);

/// The SQLSTATE `transaction_resolution_unknown`, for a statement that may have been committed.
pub(crate) const OUTCOME_UNKNOWN: &str = "08007";

/// How to execute a statement.
pub(crate) struct ExecuteOptions {
    /// Whether the statement is a query that a cursor can run: a `select` or `values` without
    /// `into` and without a data-modifying `with`.
    pub(crate) is_query: bool,
    /// How long the statement may run, or `None` to keep the session's `statement_timeout`.
    pub(crate) timeout: Option<Duration>,
}

/// Whether a cursor can run `ast`: `declare` takes a `select` or `values` without `into` and
/// without a data-modifying `with`.
pub(crate) fn is_query(ast: &NodeEnum) -> bool {
    let NodeEnum::SelectStmt(select) = ast else {
        return false;
    };
    select.into_clause_of_query().is_none()
        && select.with_clause.as_ref().is_none_or(|with| {
            with.ctes.iter().all(|cte| match &cte.node {
                Some(NodeEnum::CommonTableExpr(cte)) => matches!(
                    cte.ctequery
                        .as_deref()
                        .and_then(|query| query.node.as_ref()),
                    Some(NodeEnum::SelectStmt(_))
                ),
                _ => false,
            })
        })
}

/// Why `ast` isn't executed, if it isn't: `COPY ... FROM STDIN` and `COPY ... TO STDOUT` exchange
/// data with the client, but the language server has no data to send, and nowhere to put the data
/// it receives.
pub(crate) fn refusal(ast: &NodeEnum) -> Option<String> {
    let NodeEnum::CopyStmt(copy) = ast else {
        return None;
    };
    if !copy.filename.is_empty() || copy.is_program {
        return None;
    }
    let copy = if copy.is_from {
        "COPY ... FROM STDIN"
    } else {
        "COPY ... TO STDOUT"
    };
    Some(format!(
        "`{copy}` can't be executed from the editor. Use `\\copy` in psql, or a file on the database server."
    ))
}

/// Whether executing `ast` may change the schema, i.e. it does more than reading or writing rows.
///
/// `vacuum` and `analyze` count as such, because the snapshot holds the row estimates they refresh.
///
/// An `explain` counts as the statement it explains, whether or not its options run it.
pub(crate) fn may_change_schema(ast: &NodeEnum) -> bool {
    let statement = match ast {
        // An `explain` can't explain another one, so there is only one to unwrap.
        NodeEnum::ExplainStmt(explain) => {
            match explain
                .query
                .as_deref()
                .and_then(|query| query.node.as_ref())
            {
                Some(statement) => statement,
                None => return true,
            }
        }
        _ => ast,
    };
    match statement {
        NodeEnum::SelectStmt(select) => select.into_clause_of_query().is_some(),
        NodeEnum::InsertStmt(_)
        | NodeEnum::UpdateStmt(_)
        | NodeEnum::DeleteStmt(_)
        | NodeEnum::MergeStmt(_)
        | NodeEnum::TruncateStmt(_)
        | NodeEnum::RefreshMatViewStmt(_)
        | NodeEnum::CopyStmt(_)
        | NodeEnum::VariableShowStmt(_)
        // A setting only lasts until the session is reset after the statement.
        | NodeEnum::VariableSetStmt(_) => false,
        _ => true,
    }
}

/// Whether executing `ast` can commit a part of its schema changes and then fail, also because it
/// timed out or was cancelled. Any other statement that fails changed nothing: it runs as a
/// transaction of its own.
///
/// A plain `reindex` or `cluster` commits per table or partition too, but only replaces files,
/// which the snapshot doesn't hold.
pub(crate) fn can_commit_partway(ast: &NodeEnum) -> bool {
    match ast {
        // The body can `commit`.
        NodeEnum::CallStmt(_) | NodeEnum::DoStmt(_) => true,
        // Commits per table, and the snapshot holds the row estimates.
        NodeEnum::VacuumStmt(_) => true,
        // Leaves an invalid index.
        NodeEnum::IndexStmt(index) => index.concurrent,
        NodeEnum::ReindexStmt(reindex) => reindex.is_concurrent(),
        // Marks the index as invalid, or the partition as being detached, before it waits.
        NodeEnum::DropStmt(drop) => drop.concurrent,
        NodeEnum::AlterTableStmt(alter) => {
            alter.commands().any(AlterTableCmd::detaches_concurrently)
        }
        _ => false,
    }
}

/// Executes `sql` and collects the rows it returns, if any.
///
/// The statement runs over the simple query protocol, so Postgres sends every value in its text
/// representation and no type needs decoding. An error that Postgres raises for the statement is
/// part of the result, with its position relative to `sql`. Only a failed connection is an error.
///
/// Each statement runs on its own: afterwards, the session is reset, so a `begin` or `set` does
/// not carry over to the next statement on the connection.
///
/// When `cancel` fires, Postgres cancels the statement.
///
/// If the database stops answering, the statement ends with [`OUTCOME_UNKNOWN`], see
/// [`ANSWER_WAIT_MAX`]. Without a `timeout` it waits as long as the connection lasts.
pub(crate) async fn execute_statement(
    pools: &DatabasePools,
    sql: &str,
    options: ExecuteOptions,
    cancel: oneshot::Receiver<()>,
) -> Result<ExecuteStatementResult, sqlx::Error> {
    let notices = notices::NoticeCollector::default();
    let result = execute_on_own_connection(pools, sql, options, cancel)
        .with_subscriber(notices.dispatch())
        .await;

    result.map(|mut result| {
        result.notices = notices.take();
        for notice in &result.notices {
            result.message.push('\n');
            result.message.push_str(notice);
        }
        result
    })
}

async fn execute_on_own_connection(
    pools: &DatabasePools,
    sql: &str,
    options: ExecuteOptions,
    cancel: oneshot::Receiver<()>,
) -> Result<ExecuteStatementResult, sqlx::Error> {
    let acquired = pools
        .address
        .unless_refused(pools.statement_pool.acquire())
        .await;
    let mut pool_conn = match acquired {
        Ok(conn) => conn,
        Err(err) => return refused_by_pgbouncer(&err).ok_or(err),
    };
    // sqlx pings a connection that is dropped before it's reused, without a limit. A dead one would
    // keep its place in the pool, so it's detached, which closes the socket.
    let backend_pid = match answer(
        Some(ANSWER_WAIT_MAX),
        prepare_session(&mut pool_conn, options.timeout),
    )
    .await
    {
        Ok(backend_pid) => backend_pid,
        Err(err) => {
            drop(pool_conn.detach());
            return Err(err);
        }
    };
    let silence_max = options
        .timeout
        .map(|timeout| timeout.saturating_add(ANSWER_WAIT_MAX));

    // Boxing the future pins down the lifetime of the borrowed connection, which the `Send`
    // check of `WorkspaceRuntime::run` can't infer otherwise.
    let run = run(&mut pool_conn, sql, options.is_query, silence_max).boxed();
    let result = match future::select(run, cancel).await {
        future::Either::Left((result, _)) => result,
        future::Either::Right((Ok(()), run)) => cancel_statement(pools, backend_pid, run).await,
        // Nothing can cancel it any more.
        future::Either::Right((Err(_), run)) => run.await,
    };
    let result = match result {
        Err(sqlx::Error::Io(err)) if err.kind() == io::ErrorKind::TimedOut => {
            tracing::warn!("Closing the connection of an executed statement: {err}");
            drop(pool_conn.detach());
            return Ok(outcome_unknown());
        }
        result => result,
    };

    match answer(Some(ANSWER_WAIT_MAX), reset_session(&mut pool_conn)).await {
        // The cursor of a query has a transaction of its own, which a failed query leaves open.
        Ok(rolled_back) if rolled_back && !options.is_query => result.map(|mut result| {
            if !result.message.ends_with('.') {
                result.message.push('.');
            }
            result.message.push_str(
                " The open transaction was rolled back, as executed statements don't share a session.",
            );
            result
        }),
        Ok(_) => result,
        Err(err) => {
            tracing::warn!("Closing the connection, as its session could not be reset: {err}");
            drop(pool_conn.detach());
            result
        }
    }
}

/// Waits for `answer` of the database for at most `limit`, and then fails with
/// [`io::ErrorKind::TimedOut`], as the operating system does when it finds the connection dead.
async fn answer<T>(
    limit: Option<Duration>,
    answer: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, sqlx::Error> {
    let Some(limit) = limit else {
        return answer.await;
    };
    tokio::time::timeout(limit, answer)
        .await
        .unwrap_or_else(|_elapsed| {
            Err(sqlx::Error::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the database didn't answer for {limit:?}"),
            )))
        })
}

/// Cancels the statement that `run` executes in the backend `backend_pid`, and waits for it to end,
/// for [`ANSWER_WAIT_MAX`] in all.
async fn cancel_statement(
    pools: &DatabasePools,
    backend_pid: i32,
    mut run: BoxFuture<'_, Result<ExecuteStatementResult, sqlx::Error>>,
) -> Result<ExecuteStatementResult, sqlx::Error> {
    let deadline = Instant::now() + ANSWER_WAIT_MAX;
    // Postgres ignores a cancel that reaches the backend before it read the statement, e.g. when
    // the statement was cancelled while it waited for a connection, so repeat the cancel until the
    // statement ends.
    for _ in 0..CANCEL_ATTEMPTS_MAX {
        // A connection can't cancel its own statement while it waits for the result.
        if let Err(err) = send_cancel(pools, backend_pid, deadline).await {
            tracing::warn!("Could not cancel the executed statement: {err}");
            break;
        }
        let retry = Box::pin(tokio::time::sleep(CANCEL_RETRY_PERIOD));
        match future::select(run, retry).await {
            future::Either::Left((result, _)) => return result,
            future::Either::Right((_, pending)) => run = pending,
        }
    }
    tracing::warn!("The cancelled statement still runs, waiting for it to end.");
    answer(
        Some(deadline.saturating_duration_since(Instant::now())),
        run,
    )
    .await
}

/// Sends one cancel over a connection of the pool, until `deadline`.
async fn send_cancel(
    pools: &DatabasePools,
    backend_pid: i32,
    deadline: Instant,
) -> Result<(), sqlx::Error> {
    // Outlives the query, to close it if it's dead, like the one of the statement.
    let mut acquired = None;
    let query = async {
        let conn = acquired.insert(pools.pool.acquire().await?);
        sqlx::query("select pg_cancel_backend($1)")
            .bind(backend_pid)
            .execute(&mut **conn)
            .await
    };
    let limit = deadline.saturating_duration_since(Instant::now());
    let sent = answer(Some(limit), query).await;
    if let Err(err) = &sent
        && is_connection_failure(err)
        && let Some(conn) = acquired
    {
        drop(conn.detach());
    }
    sent.map(drop)
}

/// The result of a statement whose connection stopped answering while it ran.
fn outcome_unknown() -> ExecuteStatementResult {
    let message = "The database stopped answering while the statement ran, so whether it took effect is unknown. It may still be running.";
    ExecuteStatementResult {
        message: message.into(),
        error: Some(ExecuteStatementError {
            message: message.into(),
            code: OUTCOME_UNKNOWN.into(),
            detail: None,
            hint: None,
            position: None,
        }),
        ..Default::default()
    }
}

/// The result if `err` is PgBouncer's refusal of the `extra_float_digits` that only the logins of
/// the statement pool send. It isn't a failed connection: the language server's own queries work
/// through the same PgBouncer, so it must not start their backoff.
///
/// <https://github.com/pgbouncer/pgbouncer/blob/pgbouncer_1_26_1/src/client.c#L1059>
fn refused_by_pgbouncer(err: &sqlx::Error) -> Option<ExecuteStatementResult> {
    let err = err
        .as_database_error()?
        .try_downcast_ref::<PgDatabaseError>()?;
    if err.code() != "08P01" || err.message() != "unsupported startup parameter: extra_float_digits"
    {
        return None;
    }
    let mut result = rejected(err, "", 0);
    result.message = "Executing a statement needs a direct connection to Postgres, but `db` connects through a connection pooler such as PgBouncer.".into();
    Some(result)
}

/// Applies the statement timeout and returns the process ID of the connection's backend, which
/// `pg_cancel_backend` takes.
async fn prepare_session(
    conn: &mut PgConnection,
    timeout: Option<Duration>,
) -> Result<i32, sqlx::Error> {
    let query = match timeout {
        Some(timeout) => format!(
            "select pg_backend_pid(), set_config('statement_timeout', '{}', false)",
            timeout.as_millis()
        ),
        None => "select pg_backend_pid()".to_string(),
    };
    conn.fetch_one(sqlx::raw_sql(sqlx::AssertSqlSafe(query)))
        .await?
        .try_get(0)
}

/// Rolls back the transaction that a statement left open and resets the session, like
/// `pgbouncer`'s `server_reset_query`. Returns whether a transaction was open.
async fn reset_session(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    match conn.execute(sqlx::raw_sql("discard all")).await {
        Ok(_) => Ok(false),
        // `discard all` can't run inside a transaction block (25001), and a failed transaction
        // only accepts a rollback (25P02).
        Err(sqlx::Error::Database(err))
            if matches!(err.code().as_deref(), Some("25001" | "25P02")) =>
        {
            conn.execute(sqlx::raw_sql("rollback")).await?;
            conn.execute(sqlx::raw_sql("discard all")).await?;
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Runs `sql`, a query in a cursor that fetches one row more than the result holds. Fails if the
/// database sends nothing for `silence_max`: a large result may take longer than that to arrive.
async fn run(
    conn: &mut PgConnection,
    sql: &str,
    is_query: bool,
    silence_max: Option<Duration>,
) -> Result<ExecuteStatementResult, sqlx::Error> {
    let prefix = format!("begin; declare {CURSOR} no scroll cursor for\n");
    let query = if is_query {
        let statement = sql.trim_end();
        let statement = statement.strip_suffix(';').unwrap_or(statement);
        // The newline ends a trailing line comment.
        format!(
            "{prefix}{statement}\n; fetch {} from {CURSOR}; commit",
            EXECUTE_STATEMENT_MAX_ROWS + 1
        )
    } else {
        sql.to_string()
    };

    match collect_result(conn, &query, sql, silence_max).await {
        // The login is over, so an error of class 28 is one that the statement raised, e.g. a
        // function that checks a password.
        Err(err)
            if !is_connection_failure(&err)
                || err
                    .as_database_error()
                    .and_then(|err| err.code())
                    .is_some_and(|code| code.starts_with("28")) =>
        {
            match err
                .as_database_error()
                .and_then(|err| err.try_downcast_ref::<PgDatabaseError>())
            {
                Some(err) => {
                    let offset = if is_query { prefix.len() } else { 0 };
                    Ok(rejected(err, sql, offset))
                }
                None => Err(err),
            }
        }
        result => result,
    }
}

/// Runs `query` and collects its rows. `sql` is the statement as written, to describe it.
async fn collect_result(
    conn: &mut PgConnection,
    query: &str,
    sql: &str,
    silence_max: Option<Duration>,
) -> Result<ExecuteStatementResult, sqlx::Error> {
    let mut columns = None;
    let mut rows = Vec::new();
    let mut size = 0;
    let mut rows_affected = 0;
    let mut truncated = false;
    let mut truncated_values = false;

    // Read the whole result even when it is truncated, so that the statement runs to completion
    // before the session is reset. A query in a cursor stops early instead.
    let mut results = sqlx::raw_sql(sqlx::AssertSqlSafe(query)).fetch_many(&mut *conn);
    while let Some(result) = answer(silence_max, results.try_next()).await? {
        match result {
            Either::Left(result) => rows_affected += result.rows_affected(),
            Either::Right(row) => {
                columns.get_or_insert_with(|| column_names(row.columns()));
                if truncated {
                    continue;
                }
                let values = row_values(&row, &mut truncated_values);
                let row_size = values.iter().flatten().map(String::len).sum::<usize>();
                if rows.len() == EXECUTE_STATEMENT_MAX_ROWS
                    || size + row_size > EXECUTE_STATEMENT_MAX_RESULT_SIZE
                {
                    truncated = true;
                    continue;
                }
                size += row_size;
                rows.push(values);
            }
        }
    }
    drop(results);

    // Postgres sends no columns along with zero rows, so a query without rows looks like a command.
    // Describing the statement tells them apart, unless it affected rows and is thus a command.
    if columns.is_none() && rows_affected == 0 {
        let statement = conn.prepare(sqlx::AssertSqlSafe(sql).into_sql_str());
        columns = answer(Some(ANSWER_WAIT_MAX), statement)
            .await
            .ok()
            .map(|statement| column_names(statement.columns()))
            .filter(|columns| !columns.is_empty());
    }

    Ok(match columns {
        Some(columns) => ExecuteStatementResult {
            message: if truncated {
                format!("Showing the first {} rows (truncated).", rows.len())
            } else if rows.len() == 1 {
                "1 row".to_string()
            } else {
                format!("{} rows", rows.len())
            },
            columns,
            rows,
            truncated,
            truncated_values,
            ..Default::default()
        },
        None => ExecuteStatementResult {
            message: format!("Successfully executed statement. Rows affected: {rows_affected}"),
            rows_affected: Some(rows_affected),
            ..Default::default()
        },
    })
}

/// The result for an error that Postgres raised. Its position counts the characters of the query,
/// which has `offset` bytes of ASCII before `sql`.
fn rejected(err: &PgDatabaseError, sql: &str, offset: usize) -> ExecuteStatementResult {
    let position = match err.position() {
        Some(PgErrorPosition::Original(position)) => position
            .checked_sub(offset)
            .and_then(|position| offset_of_char_position(sql, position)),
        _ => None,
    };

    ExecuteStatementResult {
        message: format!("Statement failed: {}", err.message()),
        error: Some(ExecuteStatementError {
            message: err.message().to_string(),
            code: err.code().to_string(),
            detail: err.detail().map(str::to_string),
            hint: err.hint().map(str::to_string),
            position,
        }),
        ..Default::default()
    }
}

fn column_names(columns: &[PgColumn]) -> Vec<String> {
    columns
        .iter()
        .map(|column| column.name().to_string())
        .collect()
}

/// The values of `row`, each cut to [`EXECUTE_STATEMENT_MAX_VALUE_SIZE`] bytes.
fn row_values(row: &PgRow, truncated_values: &mut bool) -> Vec<Option<String>> {
    (0..row.len())
        .map(|index| {
            let value = row.try_get_raw(index).ok()?;
            if value.is_null() {
                return None;
            }
            let bytes = value.as_bytes().unwrap_or_default();
            if bytes.len() <= EXECUTE_STATEMENT_MAX_VALUE_SIZE {
                return Some(String::from_utf8_lossy(bytes).into_owned());
            }

            *truncated_values = true;
            // Cut before a UTF-8 continuation byte, so that no character is split.
            let mut end = EXECUTE_STATEMENT_MAX_VALUE_SIZE;
            while end > 0
                && bytes
                    .get(end)
                    .is_some_and(|byte| byte & 0b1100_0000 == 0b1000_0000)
            {
                end -= 1;
            }
            let mut value =
                String::from_utf8_lossy(bytes.get(..end).unwrap_or_default()).into_owned();
            value.push('…');
            Some(value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use pgls_query::NodeEnum;

    use super::{can_commit_partway, is_query, may_change_schema};

    #[test]
    fn select_into_of_a_set_operation_creates_a_table() {
        // Postgres takes the `INTO` from the left-most select of the set operation.
        let ast = pgls_query::parse("select 1 as a into t union select 2")
            .unwrap()
            .into_root()
            .unwrap();
        assert!(!is_query(&ast));
        assert!(may_change_schema(&ast));
    }

    #[test]
    fn statements_that_may_change_the_schema() {
        let cases = [
            ("select 1", false),
            ("insert into t values (1)", false),
            ("truncate t", false),
            ("truncate t, u restart identity cascade", false),
            ("refresh materialized view m", false),
            ("refresh materialized view concurrently m", false),
            ("refresh materialized view m with no data", false),
            ("copy t to '/tmp/t'", false),
            ("copy t from '/tmp/t'", false),
            ("copy t from program 'echo 1'", false),
            ("copy (select 1) to '/tmp/t'", false),
            ("show search_path", false),
            ("set work_mem = '1MB'", false),
            ("set local work_mem = '1MB'", false),
            ("set role postgres", false),
            ("set search_path = app", false),
            ("set session authorization postgres", false),
            ("reset search_path", false),
            ("reset all", false),
            ("explain select 1", false),
            ("explain analyze select 1", false),
            ("explain (analyze off, analyze) select 1", false),
            ("explain (format json) select 1 union select 2", false),
            ("explain analyze insert into t values (1)", false),
            ("select 1 as a into t", true),
            ("create table t (id int)", true),
            ("explain create table t as select 1", true),
            ("explain analyze create table t as select 1", true),
            ("explain (analyze off) create table t as select 1", true),
            ("explain analyze select 1 as a into t", true),
            ("explain analyze select 1 as a into t union select 2", true),
            (
                "explain analyze create materialized view m as select 1",
                true,
            ),
            ("explain analyze refresh materialized view m", false),
            ("explain analyze execute p", true),
            ("explain analyze declare c cursor for select 1", true),
            ("vacuum t", true),
            ("vacuum (analyze) t", true),
            ("analyze t", true),
            ("commit prepared 'x'", true),
            ("alter system set work_mem = '1MB'", true),
            ("alter role postgres set work_mem = '1MB'", true),
            ("alter database postgres set work_mem = '1MB'", true),
            ("do $$ begin end $$", true),
            ("call p()", true),
            ("prepare p as select 1", true),
            ("execute p", true),
        ];
        for (sql, expected) in cases {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
            assert_eq!(may_change_schema(&ast), expected, "{sql}");
        }
    }

    #[test]
    fn statements_that_can_commit_partway() {
        let cases = [
            ("call p()", true),
            ("do $$ begin end $$", true),
            ("vacuum", true),
            ("analyze t, u", true),
            ("create index concurrently i on t (id)", true),
            ("create index i on t (id)", false),
            ("reindex table concurrently t", true),
            ("reindex (verbose, concurrently) table t", true),
            ("reindex (verbose) table t", false),
            ("drop index concurrently i", true),
            ("drop index i", false),
            ("alter table t detach partition p concurrently", true),
            ("alter table t detach partition p finalize", false),
            ("alter table t detach partition p", false),
            ("alter table t add column c int", false),
            ("create table t (id int)", false),
            ("select 1", false),
        ];
        for (sql, expected) in cases {
            let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
            assert_eq!(can_commit_partway(&ast), expected, "{sql}");
            assert!(!expected || may_change_schema(&ast), "{sql}");
        }
    }

    #[test]
    fn an_explain_without_a_statement_may_change_the_schema() {
        let explain = pgls_query::protobuf::ExplainStmt::default();
        assert!(may_change_schema(&NodeEnum::ExplainStmt(explain.into())));
    }

    #[test]
    fn explain_does_not_nest() {
        assert!(pgls_query::parse("explain explain select 1").is_err());
    }
}
