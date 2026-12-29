# Database Connection

The language server requires a database connection for schema-dependent features, to Postgres 14 or later. Type checking, completions and hover can use a schema file instead, see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>).

## Features requiring database connection

- Type checking
- Autocompletion for tables, columns, functions, and schemas
- Hover information for database objects
- Code actions for executing statements under the cursor
- Schema-aware validation and object resolution

## Configuration

Configure database connection details in your `postgres-language-server.jsonc` file:

```
{
  "db": {
    // Database host address (default: "127.0.0.1")
    "host": "localhost",
    // Database port (default: 5432)
    "port": 5432,
    // Database username (default: "postgres")
    "username": "postgres",
    // Database password (default: `PGPASSWORD`, then the password file, then "postgres")
    "password": "your_password",
    // Database name to connect to (default: "postgres")
    "database": "your_database_name",
    // Connection timeout in seconds (default: 10). A refused connection, e.g. because the
    // database isn't running, fails without waiting
    "connTimeoutSecs": 10,
    // Glob patterns matched against `host:port/database`; code actions may execute
    // statements only when one of them matches (default: [], never)
    "allowStatementExecutionsAgainst": ["localhost:5432/*", "127.0.0.1:5432/*"],
    // Completely disable database features (default: false)
    "disableConnection": false
  }
}
```

To pass more Postgres settings, such as `sslmode`, `options` or `application_name`, use a connection string instead of the individual fields. It takes precedence over them:

```
{
  "db": {
    "connectionString": "postgres://postgres:postgres@localhost:5432/postgres?sslmode=disable"
  }
}
```

## Connection poolers

The language server and the CLI work through [PgBouncer](<https://www.pgbouncer.org>) with its default settings:

- Session mode (`pool_mode = session`) works.
- Transaction mode needs support for prepared statements: `max_prepared_statements` above 0, which is the default since PgBouncer 1.24. PgBouncer 1.21 to 1.23 support it, but it is off by default there.
- Executing statements needs a direct connection to Postgres, in either mode. PgBouncer refuses the connection for it by default, and the editor shows a message that says so.
- PgBouncer refuses most settings in the `options` of a connection string by default.

Don't execute statements through a pooler in transaction mode that accepts or ignores the startup parameter `extra_float_digits`, e.g. a PgBouncer with `ignore_startup_parameters = extra_float_digits`. The language server can't tell that it is connected to one. The statement timeout, the statement and the session reset can then run on different server connections, so the queries of other clients can get the timeout or be cancelled.

## Supabase projects

When you run `postgres-language-server init` in a directory that contains a `supabase/config.toml`, the generated configuration connects to the local Supabase database started by `supabase start`: host `127.0.0.1`, the port from `[db] port` in `supabase/config.toml` (default: `54322`), and `postgres` as username, password, and database. If the port cannot be read from `supabase/config.toml`, `init` uses `54322` and prints a warning. It also sets `migrations.migrationsDir` to `supabase/migrations` and `migrations.tool` to `"supabase"`, so that the [migration rules](<https://pg-language-server.com/main/guides/checking_migrations/index.md>) apply to your migrations. Executing statements stays disabled; allow it with `db.allowStatementExecutionsAgainst` if you want to.

In a monorepo, run `init` at the root: if the root has no `supabase/config.toml`, `init` looks for one in the folders one or two levels below it, such as `apps/web/supabase/config.toml`, and uses it if there is exactly one. With several, or with a [dbmate project](<https://pg-language-server.com/main/guides/checking_migrations/#up-and-down-migrations-in-one-file>) next to it, it leaves the connection alone and lists them, so run `init` in the folder of the project you want instead.

Run inside the `supabase/` folder itself (a folder named `supabase` with a `config.toml` that has a `[db]` section), `init` writes the configuration into the project folder above it, next to `supabase/`, so that it applies to the whole project and the editor finds it when it opens the project.

## Password file

When neither the configuration, the connection string, nor `PGPASSWORD` provides a password, the password is looked up in the [password file](<https://www.postgresql.org/docs/current/libpq-pgpass.html>), the same way `psql` and other libpq clients do:

- The file is `PGPASSFILE` if set, else `~/.pgpass` (`%APPDATA%\postgresql\pgpass.conf` on Windows).
- Each line is `hostname:port:database:username:password`. `*` matches any value, and `:` and `\` in a field are escaped with `\`. The first line that matches the host, port, database, and username of the connection wins.
- The host is compared literally: an entry for `localhost` does not match `"host": "127.0.0.1"`.
- On Unix-like systems such as Linux and macOS, the file is ignored if its group or others can access it. Restrict it with `chmod 0600 ~/.pgpass`.

If no entry matches, the connection uses the default password `postgres`, except with a connection string, which then connects without a password.

## Connection failures

When a database is configured (`host` or `connectionString`, or `PGHOST` or `DATABASE_URL` in the environment), `postgres-language-server check` treats a failed connection or login as an error: it reports a `database/connection` diagnostic, still runs the checks that do not need the database, and exits with a non-zero code. This way a CI run cannot pass with the database-backed checks of a file silently skipped.

`check` only connects to the databases that the checked files use. If every checked file is in a folder whose [nested configuration file](<https://pg-language-server.com/main/configuration/#nested-configurations-monorepos>) sets another database, the database of the root configuration isn't tested, and `check` succeeds even if it is unreachable or its `connectionString` is invalid. With `--stdin-file-path`, the path decides which database is used. Folders with the same connection settings share one test.

If there is no SQL file to check, `check` tests the databases of the root configuration and of every nested configuration file that applies to its paths. With `--staged` or `--changed` and no paths, it doesn't connect at all then.

To check without a database, disable the connection with `--disable-db` or `"disableConnection": true` (see [Disabling Database Features](<#disabling-database-features>)).

The language server keeps working without the database when the connection fails, and retries it in the background. If the database refuses the connection, e.g. because it isn't started yet, it is tried again every 2 seconds while a file that uses it is open. After other failures it is tried again after 5 seconds, then less often, up to once a minute, and after about five minutes only when you edit or save a file. A query that fails, such as an executed statement that divides by zero, does not count as a failed connection.

If the server rejects the login, e.g. because the password is wrong, the editor shows the reason once and the language server waits 10 minutes before it tries again. Hosted databases block your address after a few failed logins, and then refuse the corrected password too. A changed connection setting is used at once. After you corrected the password file, or something on the server such as the role or a firewall rule, run the `pgls.invalidateSnapshot` command to try again without waiting.

An invalid `connectionString` (or `DATABASE_URL`), such as one with a non-numeric port, disables the database connection instead of stopping the language server, which shows a warning. `postgres-language-server check` reports it as a `database/connection` error, like a failed connection.

## Setting the connection from the editor

An editor extension can set the connection for a running session with the `pgls/set_configuration_overrides` request, see [Configuration overrides](<https://pg-language-server.com/main/reference/editor_integration/#configuration-overrides>).

## Security Considerations

### Read-Only Access

The language server primarily needs read access to your database schema. Consider creating a dedicated user with limited permissions:

```
CREATE USER postgres_language_server WITH PASSWORD 'secure_password';
GRANT CONNECT ON DATABASE your_database TO postgres_language_server;
GRANT USAGE ON SCHEMA public TO postgres_language_server;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO postgres_language_server;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO postgres_language_server;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO postgres_language_server;
```

### Statement Execution Control

Code actions that execute the statement under the cursor are disabled by default. To enable them, list glob patterns in `allowStatementExecutionsAgainst`. Each pattern is matched against `host:port/database` of the connection (taken from the connection string when one is set; `hostaddr`, `PGHOSTADDR` or a socket directory takes the place of the host), and statements can only be executed when one of them matches:

```
{
  "db": {
    // any database of the local Postgres on port 5432, and of a local Supabase project
    "allowStatementExecutionsAgainst": ["127.0.0.1:5432/*", "127.0.0.1:54322/*"]
  }
}
```

Name the port. A port forward, an SSH tunnel, `cloud-sql-proxy` or `fly proxy` makes a remote database reachable on `localhost` too, on another port. A pattern without a port, such as `localhost/*`, is matched against `host/database` and allows every port, including those.

The patterns do not refer to schemas. To allow a single database only, name it, e.g. `"localhost:5432/my_dev_db"`. A pattern can't name the port of an IPv6 address: `::1/*` matches every port of `::1`.

When no pattern matches, the code action is disabled and its reason names the setting. An invalid pattern is ignored with a warning in the log, and the reason lists it.

### Statement Execution Results

The result format of `pgls.executeStatement`, for editor extensions that show the rows, is in [Executing statements](<https://pg-language-server.com/main/reference/editor_integration/#executing-statements>).

## Disabling Database Features

If you prefer to work without a database connection, you can disable all database-related features:

```
{
  "db": {
    "disableConnection": true
  }
}
```

Or use the command line flag:

```
postgres-language-server check sql/ --disable-db
```

When disabled, you'll still get:

- Syntax diagnostics
- Linting rules that don't require schema information
- Type checking, completions and hover, if `db.schemaFile` points at a schema file (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>))
