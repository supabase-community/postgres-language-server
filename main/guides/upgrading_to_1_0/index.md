# Upgrading to 1.0

Version 1.0 removes every name that earlier releases kept working with a deprecation warning: the names from before the rename from PostgresTools, the rule names from before 0.27, and the settings of the `plpgsql_check` integration. It also removes the `EXPLAIN`-based type check. A removed name is never ignored silently: using one fails with an error that names its replacement.

## Migrate your project

1. Install 1.0 under its package name. The `@postgrestools/postgrestools` package and the `postgrestools` binary are not released anymore:

   ```
   pnpm remove @postgrestools/postgrestools
   pnpm add -D -E @postgres-language-server/cli
   ```

   See [Installation](<https://pg-language-server.com/main/installation/index.md>) for the other ways to install it.
2. In the folder of your configuration file, run `migrate` to see what it changes:

   ```
   postgres-language-server migrate
   ```

   It prints a diff of each file it would change, and fails while there are changes left. It finds the configuration files like the other commands do, including the ones in subfolders, the files in their `extends` and the user configuration, and the suppression comments in the SQL files that the configuration doesn't ignore. Pass paths to only migrate those.
3. Write the changes:

   ```
   postgres-language-server migrate --write
   ```

   It renames `postgrestools.jsonc` to `postgres-language-server.jsonc`, rewrites the removed settings, and rewrites the suppression comments. Comments and formatting of the configuration files stay. Running it again changes nothing.
4. Change what `migrate` reports but doesn't rewrite: configuration files outside the project or in `node_modules`, like a shared configuration that `extends` names or the user configuration (it prints their rewrite), `plpgsql_check` suppressions, `PGT_*` environment variables set where you ran it, a folder with both `postgrestools.jsonc` and `postgres-language-server.jsonc`, and the removed flags. `migrate` doesn't edit scripts, CI workflows or editor settings, so look for the binary name, the flags and the environment variables of the [table below](<#removed-names>) there.

## Removed names

The last column says whether `migrate` rewrites the name.

### Packages and binaries

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| The `postgrestools` binary | `postgres-language-server` | No |
| Release assets `postgrestools_<target>` | `postgres-language-server_<target>` | No |
| npm `@postgrestools/postgrestools` | `@postgres-language-server/cli` | No |
| npm `@postgrestools/backend-jsonrpc` | `@postgres-language-server/backend-jsonrpc` | No |

The published versions of the `@postgrestools/*` packages stay, but they get no 1.0.

### Configuration

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| `postgrestools.jsonc` | `postgres-language-server.jsonc` | Yes. With both in one folder, only the new one applies, and `migrate` reports the old one. |
| `$schema` `./node_modules/@postgrestools/postgrestools/schema.json` | `./node_modules/@postgres-language-server/cli/schema.json` | Yes, and `https://pgtools.dev/...` becomes `https://pg-language-server.com/...` |
| `linter.rules.safety.<rule>` | `linter.rules.<rule>` | Yes. A rule that `linter.rules` sets as well keeps that setting, which took precedence before too. |
| `linter.rules.safety.recommended`, `linter.rules.safety.all` | `linter.rules.recommended`, `linter.rules.all`, or `linter.groups.<group>` | Yes |
| `linter.rules.safety.preferBigintOverInt`, `linter.rules.safety.preferBigintOverSmallint` | `linter.rules.preferBigInt` with the options `checkInt` and `checkSmallint` | Yes |
| `linter.rules.safety.concurrentRefreshMatviewLock` | `linter.rules.requireConcurrentRefreshMatview` | Yes |
| `typecheck.searchPath` | `db.searchPath` | Yes |
| `migrations.sectionMarkers` | `migrations.tool` | Yes. If `migrations.tool` is set too, it applied before and stays. |
| `plpgsqlCheck` | The [PL/pgSQL rules](<https://pg-language-server.com/main/features/plpgsql/index.md>). To keep plpgsql\_check's other default warnings, turn on `noShadowedParameters`, `noShadowedVariables`, `noReservedKeywordNames`, `noQueryInExpression`, `noAutomaticVariableAssignment`, `noUnusedFormatArguments`, `noUnusedExecuteParameters`, `noUnreadParameters` and `volatilityMismatch`. | Deletes it and prints the rules |

A configuration with a removed setting fails to load, with an error at the setting that names its replacement.

### Suppression comments

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| `-- pgt-ignore`, `-- pgt-ignore-all`, `-- pgt-ignore-start`, `-- pgt-ignore-end` | `-- pgls-ignore`, `-- pgls-ignore-all`, `-- pgls-ignore-start`, `-- pgls-ignore-end` | Yes |
| `lint/<group>/<rule>`, e.g. `lint/safety/banDropColumn` | `<rule>`, e.g. `banDropColumn` | Yes |
| `lint/<group>`, e.g. `lint/destructive` | `<group>`, e.g. `destructive` | Yes |
| `lint/safety`, which meant every lint rule | `lint` | Yes |
| `preferBigintOverInt`, `preferBigintOverSmallint` | `preferBigInt` | Yes |
| `concurrentRefreshMatviewLock` | `requireConcurrentRefreshMatview` | Yes |
| `plpgsql_check` | The rule that reports the finding, e.g. `-- pgls-ignore noUnusedVariables` | Reports it |

A suppression comment with a removed name is an error at the comment and suppresses nothing. `migrate` also rewrites the comments in function bodies. `safety` alone stays the `safety` group.

### Command line

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| `--only` / `--skip` with `<group>/<rule>` or `lint/<group>/<rule>` | `<rule>` | No |
| `--only` / `--skip` with `lint/<group>` | `<group>` | No |
| `--only` / `--skip` with `safety` or `lint/safety`, which meant every lint rule | `lint` | No |
| `--search_path` | `--search-path` | Lists it |
| `--conn_timeout_secs` | `--conn-timeout-secs` | Lists it |
| `--allow_statement_executions_against` | `--allow-statement-executions-against` | Lists it |
| `--section-markers` | `--migration-tool` | Lists it |

The CLI rejects a removed flag or selector before it runs, with an error that names the replacement. `--only=safety` is an error rather than the `safety` group, which would silently check fewer rules.

### Environment variables

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| `PGT_LOG_PATH`, `PGT_LOG_LEVEL`, `PGT_LOG_KIND`, `PGT_LOG_PREFIX_NAME`, `PGT_CONFIG_PATH` | `PGLS_LOG_PATH`, `PGLS_LOG_LEVEL`, `PGLS_LOG_KIND`, `PGLS_LOG_PREFIX_NAME`, `PGLS_CONFIG_PATH` | Reports the ones set where it runs |
| `PGT_VERSION`, when building from source | `PGLS_VERSION` | No |

Every command, including `lsp-proxy`, stops at startup while a removed variable is set. `migrate` reports them instead. See [Environment Variables](<https://pg-language-server.com/main/reference/env_variables/index.md>).

### Editor and API

| Removed | Replacement | `migrate` |
| --- | --- | --- |
| LSP command `pgls.invalidateSchemaCache` | `pgls.invalidateSnapshot` | No |
| Workspace method `pgls/invalidate_schema_cache` | `pgls/invalidate_snapshot` | No |
| WASM type `SchemaCache`, `schema-cache.d.ts` | `Snapshot`, `snapshot.d.ts` | No |
| `wasm/pgls.js` and `wasm/pgls.wasm` in the npm package `@postgres-language-server/wasm`, read by path, e.g. in a copy step or a CDN URL | `dist/pgls.js` and `dist/pgls.wasm`, the same files | No |
| A schema JSON without `typing_metadata`, exported before 0.27 | Export it again with `postgres-language-server schema-export` | No |
| `security_qualification` and `with_check` of a policy, in the schema JSON and the WASM type `Policy` | Nothing: read `qual` and `with_check` of `pg_catalog.pg_policies` from the database. An older schema JSON with them still loads. | No |
| `body` of a function, in the schema JSON and the WASM type `Function` | `definition`, the whole `CREATE FUNCTION` statement, which contains the same code. `body` was already empty for a function with a `BEGIN ATOMIC` body. An older schema JSON with it still loads. | No |
| `identity_argument_types` of a function, in the schema JSON and the WASM type `Function` | Nothing: call `pg_get_function_identity_arguments(oid)` in the database, with the function's `id` as the `oid`. An older schema JSON with it still loads. | No |
| `total_size` of a schema and `bytes` and `size` of a table, in the schema JSON and the WASM types `Schema` and `Table` | Nothing: call `pg_total_relation_size(oid)` in the database, with the table's `id` as the `oid`. Hover still shows sizes. An older schema JSON with them still loads. | No |
| The methods about a file, like `openFile`, of `@postgres-language-server/backend-jsonrpc` without a `project_key` | Pass the key that `registerProjectFolder` returned | No |
| `PullFileDiagnosticsParams.databaseChecks` and `DatabaseChecks` | Nothing: the database checks are gone, see below | No |
| Diagnostic category `plpgsql_check` | The categories of the PL/pgSQL rules | No |

## The `EXPLAIN`-based type check

Before the [`typecheck` rules](<https://pg-language-server.com/main/features/type_checking/index.md>), the language server checked statements by running `EXPLAIN` on them against the database. 1.0 removes this check. The `typecheck` rules, like `unknownColumn` and `invalidCast`, report what Postgres certainly rejects, from the database schema and the statements of the file. Without a database, they check against a schema file that `schema-export` wrote, in `db.schemaFile` or `check --schema-file` (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>)).

- There are no more diagnostics with the category `typecheck` from `EXPLAIN`.
- The language server connects to the database only to load its schema, not to check a file. Saving a file no longer runs anything.
- `typecheck.enabled` and `linter.groups.typecheck` stay, and only govern the `typecheck` rules. `-- pgls-ignore typecheck` still suppresses them.

## `requireConcurrentIndexCreation` is recommended

[`requireConcurrentIndexCreation`](<https://pg-language-server.com/main/reference/rules/require-concurrent-index-creation/index.md>) is in the recommended preset in 1.0: it flags `CREATE INDEX` without `CONCURRENTLY`, unless the table was created earlier in the same transaction. `--fix` only adds `CONCURRENTLY` where the statement surely runs outside a transaction block, see the rule's page. Turn it off with `"requireConcurrentIndexCreation": "off"` in `linter.rules`.

## The formatter is on by default

The [formatter](<https://pg-language-server.com/main/features/formatting/index.md>) is no longer a preview in 1.0, and it is on by default: the editor formats SQL files even if the configuration has no `format` section. `check` doesn't format. To turn the formatter off, set `"format": { "enabled": false }`. `init` wrote that into the configuration files it created before 1.0, so remove it to turn the formatter on there.

## CI and editors

- **GitHub Actions**: [`supabase-community/postgres-language-server-cli-action`](<https://github.com/supabase-community/postgres-language-server-cli-action>) installs 1.0 with `version: latest`. A pinned `version` needs `1.0.0` or later, and a workflow that runs `postgrestools` has to run `postgres-language-server`. See [Continuous Integration](<https://pg-language-server.com/main/guides/continuous_integration/index.md>).
- **VS Code and Cursor**: update the extension (its ID is still `Supabase.postgrestools`) to its latest version.
- **Other editors**: run `postgres-language-server lsp-proxy`. Rename `PGT_*` variables in the editor's settings. See [Use in your IDE](<https://pg-language-server.com/main/guides/ide_setup/index.md>).
