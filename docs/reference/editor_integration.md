# Editor Integration API

What an editor extension needs beyond the Language Server Protocol: how to start the server, the requests it adds, and the results of its commands.

## Starting the server

Run `postgres-language-server lsp-proxy` as the language server for SQL files. It speaks the Language Server Protocol over stdin and stdout and starts two processes: a daemon that does the work, and a proxy that forwards the editor's requests to it.

### One daemon per environment

Editors share a daemon if they would get the same answers from it. An editor gets a daemon of its own if one of these differs:

- the database variables: `DATABASE_URL`, `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`, `PGPASSFILE`, `PGHOSTADDR`, `PGOPTIONS`, `PGAPPNAME`, `PGSSLMODE`, `PGSSLROOTCERT`, `PGSSLCERT` and `PGSSLKEY`
- the home and configuration folders: `HOME`, `XDG_CONFIG_HOME`, and on Windows `USERPROFILE` and `APPDATA`
- the configuration path, from `--config-path` or `PGLS_CONFIG_PATH`
- the working directory, if the server reads it: the editor opens no folder, there is a configuration path (the packages that the file `extends` are looked up from there), or one of the variables has a relative path
- the version of the language server

So two projects with their own `DATABASE_URL`, for example from [direnv](https://direnv.net), each use their own database. Each daemon takes some 40 to 75 MB of memory, more with a large schema, and stops when its last editor closes. The proxy then ends too, as it does if the daemon stops for another reason, so an editor can start the server again. A daemon keeps the environment it started with: after you change a variable, restart the language server from an environment that has the new value.

The name of the daemon's socket contains a hash of these values, made with a random secret in the cache folder that only you can read. It doesn't reveal a password. If the file with the secret can't be used, `lsp-proxy` says why on stderr, and each editor gets a daemon of its own.

On Linux and macOS, the sockets are in the cache folder, or in a private folder in `/tmp` if their paths would be too long there.

### Using the daemon from the CLI

CLI commands can also run through a daemon. Start one with:

```shell
postgres-language-server start
```

Then pass `--use-server` to each command, with the same database variables and home folder. The configuration path and the working directory can differ, because the command sends its own configuration. A command never uses a daemon with another environment, but fails:

```shell
postgres-language-server check --use-server --stdin-file-path=dummy.sql
```

!!! warning
    If you start the daemon, you're also responsible for stopping it with the `stop` command, so that no processes are left behind. `stop` ends all your daemons of the same version, whatever their environment, also those that editors use.

Commands through the daemon are slower than the CLI on its own, so use it for single files.

### Daemon logs

The daemon saves logs in your file system. Logs are stored in a folder called `pgls-logs`. The path of this folder changes based on your operating system:

- Linux: `~/.cache/pgls`
- Windows: `C:\Users\<UserName>\AppData\Local\supabase-community\pgls\cache`
- macOS: `/Users/<UserName>/Library/Caches/dev.supabase-community.pgls`

For other operating systems, you can find the folder in the system’s temporary directory.

All daemons log to the same folder. You can change its location via the `PGLS_LOG_PATH` variable. A daemon keeps the log settings of the editor or command that started it.

## Configuration overrides

Clients can issue the LSP request `pgls/set_configuration_overrides` with parameters `{ "overrides": { ... } }` to apply runtime configuration, or `{ "overrides": null }` to clear it. The `overrides` value replaces the previous client override layer; it does not merge with the previous request. The layer is sticky across configuration file reloads. `workspace/didChangeConfiguration` also writes this same sticky layer.

Configuration precedence, from lowest to highest, is: built-in defaults, the configuration file on disk, environment configuration (`DATABASE_URL`, `PGHOST`, and related variables) of the editor, then the sticky client override. The client deliberately has higher precedence than the environment: it is an explicit live instruction from the editor for this session, while the environment describes the shell where the editor started. Environment configuration continues to override the file. Clearing the overrides restores the file-plus-environment baseline.

An editor extension can set the connection for a running language server session with the LSP request `pgls/set_configuration_overrides`, which takes any configuration and applies it on top of the configuration file:

```json
{
  "overrides": {
    "db": {
      "host": "localhost",
      "port": 5432,
      "username": "postgres",
      "password": "your_password",
      "database": "your_database_name",
      "searchPath": ["tenant", "public"]
    }
  }
}
```

The overrides stay in effect until they are replaced or cleared with `{ "overrides": null }`, which returns to whatever the configuration file and the environment define.

## Executing statements

The language server runs the statement with the LSP command `pgls.executeStatement`, shows a short summary with `window/showMessage`, and returns the result of `workspace/executeCommand`, so an editor extension can render the rows as a table:

```json
{
  "message": "2 rows",
  "columns": ["id", "name"],
  "rows": [
    ["1", "Alice"],
    ["2", null]
  ],
  "truncated": false
}
```

- `columns` and `rows` are filled for statements that return rows, such as `select`, `values`, `show`, `explain`, and statements with `returning`.
- Each value is a string in its Postgres text representation, as `psql` shows it, or `null` for SQL `NULL`.
- At most 100 rows and 1 MB of values are returned. `truncated` is `true` if the statement returned more. A `select` or `values` runs in a cursor that fetches 101 rows, so Postgres stops once it produced them. Any other statement runs to completion, and the rows after the first 100 are read and dropped: an `insert ... returning` inserts every row.
- A value longer than 10,000 bytes is cut and ends with `…`. `truncatedValues` is `true` then.
- `notices` lists the notices and warnings Postgres sent, e.g. for `raise notice`, as `"NOTICE: message"`. `message` ends with them as well.
- `rowsAffected` is set instead of `columns` and `rows` for statements that return no rows, such as `insert` without `returning` or `create table`. For example: `{ "message": "Successfully executed statement. Rows affected: 2", "columns": [], "rows": [], "truncated": false, "rowsAffected": 2 }`.
- Every statement runs on its own. Afterwards, the language server rolls back a transaction the statement left open and resets the session with `discard all`, so a `begin` or `set` does not carry over to the next executed statement. Executed statements never share a connection with the language server's own queries either.
- A statement runs for at most `db.statementTimeoutSecs` seconds, 60 by default, before Postgres cancels it with `canceling statement due to statement timeout`. `0` keeps the `statement_timeout` of the database. Cancelling the `workspace/executeCommand` request with `$/cancelRequest` cancels the statement in the database too.
- After a statement that may change the schema, i.e. anything but a query, `insert`, `update`, `delete`, `merge`, `truncate`, `refresh materialized view`, `copy`, `show`, `set`, `reset` or an `explain` of one of these, the language server reloads the schema, so diagnostics, completions and hover see the change.
- `COPY ... FROM STDIN` and `COPY ... TO STDOUT` are not executed. Use `\copy` in `psql`, or a file on the database server.
- If the statement is not executed, for example because statement execution is disabled, only `message` is meaningful: `columns` and `rows` are empty and `rowsAffected` is not set.
- If Postgres rejects the statement, `error` holds the Postgres error: its `message`, the SQLSTATE `code`, and `detail` and `hint` if Postgres sent them. `position` is the LSP position of the error in the document, if Postgres reported one. For example: `{ "message": "Statement failed: column \"nme\" does not exist", "columns": [], "rows": [], "truncated": false, "error": { "message": "column \"nme\" does not exist", "code": "42703", "position": { "line": 3, "character": 7 } } }`. Only a failed connection makes the command fail with a JSON-RPC error.

Which databases statements may run against is set by `db.allowStatementExecutionsAgainst`, see [Statement Execution Control](../guides/configure_database.md#statement-execution-control).
