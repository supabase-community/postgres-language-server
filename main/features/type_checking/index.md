# Type Checking

The Postgres Language Server checks your SQL against your database schema without running it. As you type, it reports what Postgres would reject: tables and columns that don't exist, ambiguous column references, operators and functions that don't match their argument types, invalid casts, and values that can't be assigned to a column.

## How it Works

When the language server connects to your database, it loads a snapshot of its schema: tables, columns, types, functions, operators, and casts. Without a database, it reads the snapshot from a [schema file](<#without-a-database>). It then applies the statements of the current file on top of that snapshot, so a table created earlier in a migration is known to the statements after it. Nothing is executed against the database.

Each statement is checked against this catalog by the rules of the `typecheck` group. The type checks follow Postgres' own algorithms for coercion, overload resolution, and common types, so they agree with what Postgres does at runtime.

The rules only report what Postgres would certainly reject. Whenever the language server can't be sure, for example after a `DO` block or a `CREATE EXTENSION` whose effects it can't see, it stays silent. They are tested against Postgres' own regression suite for versions 15 to 18.

## What Gets Checked

| Rule | Reports |
| --- | --- |
| [`unknownRelation`](<https://pg-language-server.com/main/reference/rules/unknown-relation/index.md>) | `SELECT * FROM user` when the table is named `users` |
| [`unknownColumn`](<https://pg-language-server.com/main/reference/rules/unknown-column/index.md>) | `SELECT user_naem FROM users` |
| [`unknownSchema`](<https://pg-language-server.com/main/reference/rules/unknown-schema/index.md>), [`unknownFunction`](<https://pg-language-server.com/main/reference/rules/unknown-function/index.md>), [`unknownType`](<https://pg-language-server.com/main/reference/rules/unknown-type/index.md>) | references to schemas, functions, and types that don't exist |
| [`ambiguousColumn`](<https://pg-language-server.com/main/reference/rules/ambiguous-column/index.md>) | a column that exists in several joined tables |
| [`missingFromClauseEntry`](<https://pg-language-server.com/main/reference/rules/missing-from-clause-entry/index.md>) | `t.col` without `t` in the `FROM` clause |
| [`insertColumnMismatch`](<https://pg-language-server.com/main/reference/rules/insert-column-mismatch/index.md>) | more values than target columns, or the other way round |
| [`operatorTypeMismatch`](<https://pg-language-server.com/main/reference/rules/operator-type-mismatch/index.md>) | `1 + now()` |
| [`functionArgumentMismatch`](<https://pg-language-server.com/main/reference/rules/function-argument-mismatch/index.md>) | `length(1)`, or a call that matches several overloads |
| [`invalidCast`](<https://pg-language-server.com/main/reference/rules/invalid-cast/index.md>) | `now()::int` |
| [`assignmentTypeMismatch`](<https://pg-language-server.com/main/reference/rules/assignment-type-mismatch/index.md>) | `INSERT INTO t (qty) VALUES (now())` |
| [`functionReturnTypeMismatch`](<https://pg-language-server.com/main/reference/rules/function-return-type-mismatch/index.md>) | a `LANGUAGE sql` function whose final statement doesn't return what the function declares |

## Configuration

The `typecheck` rules are configured like any other linter rule or group:

```
{
  "linter": {
    "rules": { "invalidCast": "warn" },
    "groups": { "typecheck": "error" }
  }
}
```

`typecheck.enabled: false` turns type checking off entirely.

You can configure the schemas included in the search path with `db.searchPath`:

```
{
  "db": {
    "searchPath": ["public", "app_*", "auth"]
  }
}
```

It was `typecheck.searchPath` before 1.0. `db.searchPath` supports:

- Exact schema names (e.g., `"public"`)
- Glob patterns (e.g., `"app_*"` to match `app_users`, `app_products`, etc.)
- The order matters - schemas are searched in the order specified

Even if not specified, the LSP will always search `"public"` in last position. A `SET search_path` in the file takes effect for the statements after it.

## Without a database

Type checking needs the schema of your database: from a connection, or from a schema file that `schema-export` wrote. Without either, the `typecheck` rules are skipped. The rules never send your statements to the database.

To check without database credentials, for example in CI or in a coding agent's sandbox, export the schema once and commit the file:

```
postgres-language-server schema-export \
  --connection-string postgres://postgres:postgres@localhost:5432/postgres \
  --output schema.json
```

Then point `db.schemaFile` at it, relative to the configuration file:

```
{
  "db": {
    "schemaFile": "schema.json"
  }
}
```

or pass it to `check`:

```
postgres-language-server check --disable-db --schema-file schema.json sql/
```

`--schema-file` is relative to the working directory. The schema file serves everything that reads the schema: the `typecheck` rules, the other rules that look at the schema, completions, hover, and inlay hints, in the CLI and in the editor. The editor reloads it when it changes.

A connected database takes precedence over the schema file: the file is used when no connection is configured, when it is disabled with `disableConnection` or `--disable-db`, and while the database can't be reached. For results that don't depend on a database, as in CI, pass `--disable-db`. `check` still reports a database that is configured for a checked file but can't be reached as a `database/connection` error, and checks against the schema file meanwhile.

Export the file again after a migration changes the schema. A schema file that can't be read, or that was exported before 0.27, is a configuration error: `check` fails, and the editor reports the configuration error. Database linting (`dblint`) and executing statements need a database connection; the schema file doesn't serve them.
