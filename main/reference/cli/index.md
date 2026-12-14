# CLI Reference

## postgres-language-server

Postgres Language Server official CLI. Use it to check the health of your project or run it to check single files.

**Usage**: **`postgres-language-server`** (*`COMMAND ...`* | **`--clean`**)

**Available options:**

- **`--clean`** — Cleans the logs emitted by the daemon.
- **`-h`**, **`--help`** — Prints help information
- **`-V`**, **`--version`** — Prints version information

**Available commands:**

- **`version`** — Shows the version information and quit.
- **`dblint`** — Lints your database schema.
- **`check`** — Runs everything to the requested files.
- **`format`** — Formats the requested files.
- **`migrate`** — Migrates the configuration and suppression comments to 1.0. Without `--write`, shows the diff.
- **`start`** — Starts the daemon server process.
- **`stop`** — Stops the daemon server process.
- **`init`** — Bootstraps a new project. Creates a configuration file with some defaults.
- **`lsp-proxy`** — Acts as a server for the Language Server Protocol over stdin/stdout.
- **`parse`** — Parses a SQL file (or standard input) and writes the parse tree as a protobuf `ParseResult` message.
- **`schema-export`** — Exports the database schema to JSON, for `db.schemaFile` and the WASM bindings.

## postgres-language-server version

Shows the version information and quit.

**Usage**: **`postgres-language-server`** **`version`**

Takes the [global options](<#global-options>).

**Available options:**

- **`-h`**, **`--help`** — Prints help information

## postgres-language-server dblint

Lints your database schema.

**Usage**: **`postgres-language-server`** **`dblint`**

Takes the [configuration options](<#configuration-options>) and the [global options](<#global-options>).

**Available options:**

- **`-h`**, **`--help`** — Prints help information

## postgres-language-server check

Runs everything to the requested files.

**Usage**: **`postgres-language-server`** **`check`** \[**`--staged`**\] \[**`--changed`**\] \[**`--since`**=*`REF`*\] \[**`--fix`**\] \[**`--unsafe`**\] \[**`--only`**=*`<GROUP|RULE>`*\]... \[**`--skip`**=*`<GROUP|RULE>`*\]... \[*`PATH`*\]...

Takes the [configuration options](<#configuration-options>) and the [global options](<#global-options>).

**Available positional items:**

- *`PATH`* — Single file, single path or list of paths

**Available options:**

- **`--stdin-file-path`**=*`PATH`* — Use this option when you want to check code piped from `stdin`. The code is printed to `stdout`, with the fixes applied if `--fix` is set, and the diagnostics to `stderr`.

The file doesn't need to exist on disk. Its path is used to apply the configuration and to label the diagnostics.

Example: `echo 'drop table users;' | postgres-language-server check --stdin-file-path=test.sql` - **`--staged`** — When set to true, only the files that have been staged (the ones prepared to be committed) will be linted. This option should be used when working locally. - **`--changed`** — When set to true, only the files that have been changed compared to your `defaultBranch` configuration will be linted. This option should be used in CI environments. - **`--since`**=*`REF`* — Use this to specify the base branch to compare against when you're using the --changed flag and the `defaultBranch` is not set in your `postgres-language-server.jsonc` - **`--fix`** — Apply the safe fixes of the lint rules and write the files. - **`--unsafe`** — Also apply the unsafe fixes, which may change what a statement does. Implies `--fix`. - **`--only`**=*`<GROUP|RULE>`* — Only run the given lint rule or group, e.g. `--only=requireConcurrentIndexCreation` or `--only=style`, or every lint rule with `--only=lint`, also if the configuration disables it. Can be repeated. With `--fix`, only its fixes are applied. - **`--skip`**=*`<GROUP|RULE>`* — Skip the given lint rule or group, e.g. `--skip=preferRobustStmts`. Can be repeated. - **`-h`**, **`--help`** — Prints help information

## postgres-language-server format

Formats the requested files.

**Usage**: **`postgres-language-server`** **`format`** \[**`--write`**\] \[**`--staged`**\] \[**`--changed`**\] \[**`--since`**=*`REF`*\] \[*`PATH`*\]...

Takes the [configuration options](<#configuration-options>) and the [global options](<#global-options>).

**Available positional items:**

- *`PATH`* — Single file, single path or list of paths

**Available options:**

- **`--write`** — Write formatted output back to files
- **`--stdin-file-path`**=*`PATH`* — Use this option when you want to format code piped from `stdin`, and print the output to `stdout`.

The file doesn't need to exist on disk. The path is used to resolve the configuration (e.g. ignored files) and to label diagnostics, which are printed to `stderr`.

Example: `echo 'select 1' | postgres-language-server format --stdin-file-path=test.sql` - **`--staged`** — When set to true, only the files that have been staged (the ones prepared to be committed) will be formatted. This option should be used when working locally. - **`--changed`** — When set to true, only the files that have been changed compared to your `defaultBranch` configuration will be formatted. This option should be used in CI environments. - **`--since`**=*`REF`* — Use this to specify the base branch to compare against when you're using the --changed flag and the `defaultBranch` is not set in your `postgres-language-server.jsonc` - **`-h`**, **`--help`** — Prints help information

## postgres-language-server migrate

Migrates the configuration and suppression comments to 1.0. Without `--write`, shows the diff.

**Usage**: **`postgres-language-server`** **`migrate`** \[**`--write`**\] \[*`PATH`*\]...

Takes the [global options](<#global-options>).

**Available positional items:**

- *`PATH`* — Single file, single path or list of paths

**Available options:**

- **`--write`** — Write the changes to the files.
- **`-h`**, **`--help`** — Prints help information

## postgres-language-server start

Starts the daemon server process.

**Usage**: **`postgres-language-server`** **`start`** \[**`--config-path`**=*`PATH`*\]

**Available options:**

- **`--log-prefix-name`**=*`STRING`* — Allows to change the prefix applied to the file name of the logs.

Uses environment variable **`PGLS_LOG_PREFIX_NAME`** Default: `server.log`. - **`--log-path`**=*`PATH`* — Allows to change the folder where logs are stored.

Uses environment variable **`PGLS_LOG_PATH`** - **`--config-path`**=*`PATH`* — Allows to set a custom file path to the configuration file, or a custom directory path to find `postgres-language-server.jsonc`

Uses environment variable **`PGLS_CONFIG_PATH`** - **`-h`**, **`--help`** — Prints help information

## postgres-language-server stop

Stops the daemon server process.

**Usage**: **`postgres-language-server`** **`stop`**

**Available options:**

- **`-h`**, **`--help`** — Prints help information

## postgres-language-server init

Bootstraps a new project. Creates a configuration file with some defaults.

**Usage**: **`postgres-language-server`** **`init`**

**Available options:**

- **`-h`**, **`--help`** — Prints help information

## postgres-language-server lsp-proxy

Acts as a server for the Language Server Protocol over stdin/stdout.

**Usage**: **`postgres-language-server`** **`lsp-proxy`** \[**`--config-path`**=*`PATH`*\]

**Available options:**

- **`--log-prefix-name`**=*`STRING`* — Allows to change the prefix applied to the file name of the logs.

Uses environment variable **`PGLS_LOG_PREFIX_NAME`** Default: `server.log`. - **`--log-path`**=*`PATH`* — Allows to change the folder where logs are stored.

Uses environment variable **`PGLS_LOG_PATH`** - **`--config-path`**=*`PATH`* — Allows to set a custom file path to the configuration file, or a custom directory path to find `postgres-language-server.jsonc`

Uses environment variable **`PGLS_CONFIG_PATH`** - **`-h`**, **`--help`** — Prints help information

## postgres-language-server parse

Parses a SQL file (or standard input) and writes the parse tree as a protobuf `ParseResult` message.

**Usage**: **`postgres-language-server`** **`parse`** \[**`--config-path`**=*`PATH`*\] \[**`--file`**=*`PATH`*\]

**The configuration of SQL files that are format strings of a host language.**

- **`--template-syntax`**=*`<go-printf|rust-fmt|none>`* — The format strings that the files are: "go-printf" for Go's `fmt.Sprintf` (`%s`, `%d`, `%[1]v`, `%%`), "rust-fmt" for Rust's `format!` (`{}`, `{0}`, `{name}`, `{{`), or "none". The analysis reads the SQL around the placeholders. Default: "none".

**Available options:**

- **`--config-path`**=*`PATH`* — Set the file path to the configuration file, or the directory path to find `postgres-language-server.jsonc`. By default, the configuration of the folder of the file applies, or of the working directory for standard input.
- **`--file`**=*`PATH`* — Path to the SQL file to parse. When omitted, the SQL is read from standard input.
- **`--stdin-file-path`**=*`PATH`* — Alias of --file, mirroring the format command.
- **`-h`**, **`--help`** — Prints help information

## postgres-language-server schema-export

Exports the database schema to JSON, for `db.schemaFile` and the WASM bindings. Writes to stdout by default, or to a file if --output is specified.

**Usage**: **`postgres-language-server`** **`schema-export`** \[**`-c`**=*`URL`*\] \[**`-o`**=*`PATH`*\]

**Available options:**

- **`-c`**, **`--connection-string`**=*`URL`* — PostgreSQL connection string (e.g., postgres://user:pass@host/db). Can also be set via the `DATABASE_URL` environment variable.
- **`-o`**, **`--output`**=*`PATH`* — Output file path for the JSON schema (defaults to stdout if not specified)
- **`-h`**, **`--help`** — Prints help information

## Global options

- **`--colors`**=*`<off|force>`* — Set the formatting mode for markup: "off" prints everything as plain text, "force" forces the formatting of markup using ANSI even if the console output is determined to be incompatible
- **`--use-server`** — Connect to a running instance of the daemon server.
- **`--verbose`** — Print additional diagnostics, and some diagnostics show more information. Also, print out what files were processed and which ones were modified.
- **`--config-path`**=*`PATH`* — Set the file path to the configuration file, or the directory path to find `postgres-language-server.jsonc`. If used, it disables the default configuration file resolution.
- **`--max-diagnostics`**=*`<none|<NUMBER>>`* — Cap the amount of diagnostics displayed, including the diffs of `format`. When `none` is provided, the limit is lifted. Default: `20`.
- **`--skip-errors`** — Skip over files containing syntax errors instead of emitting an error diagnostic.
- **`--no-errors-on-unmatched`** — Silence errors that would be emitted in case no files were processed during the execution of the command.
- **`--error-on-warnings`** — Tell Postgres Language Server to exit with an error code if some diagnostics emit warnings.
- **`--reporter`**=*`<json|json-pretty|github|junit|summary|gitlab>`* — Allows to change how diagnostics and summary are reported.
- **`--log-level`**=*`<none|trace|debug|info|warn|error>`* — The level of logging. In order, from the most verbose to the least verbose: trace, debug, info, warn, error.

The value `none` won't show any logging.

Uses environment variable **`PGLS_LOG_LEVEL`** Default: `none`. - **`--log-kind`**=*`<pretty|compact|json>`* — How the log should look like. Default: `pretty`. - **`--diagnostic-level`**=*`<info|warn|error>`* — The level of diagnostics to show. In order, from the lowest to the most important: info, warn, error. Passing `--diagnostic-level=error` will cause Postgres Language Server to print only diagnostics that contain only errors. Default: `info`.

## Configuration options

- **`--vcs-enabled`**=*`<true|false>`* — Whether we should integrate itself with the VCS client
- **`--vcs-client-kind`**=*`<git>`* — The kind of client.
- **`--vcs-use-ignore-file`**=*`<true|false>`* — Whether we should use the VCS ignore file. When \[true\], we will ignore the files specified in the ignore file.
- **`--vcs-root`**=*`PATH`* — The folder where we should check for VCS files. By default, we will use the same folder where `postgres-language-server.jsonc` was found.

If we can't find the configuration, it will attempt to use the current working directory. If no current working directory can't be found, we won't use the VCS integration, and a diagnostic will be emitted - **`--vcs-default-branch`**=*`BRANCH`* — The main branch of the project - **`--files-max-size`**=*`NUMBER`* — The maximum allowed size for source code files in bytes. Files above this limit are not checked for performance reasons, and get a warning that says so. Defaults to 10 MiB - **`--migrations-dir`**=*`ARG`* — The directory where the migration files are stored - **`--after`**=*`VERSION`* — Ignore the migrations up to this version, in the version format of the migration tool: a number like `20250301120000`, or a string like `"0042"`. The version of a migration is the number its file name starts with. - **`--migration-tool`**=*`ARG`* — The migration tool that runs the migration files: "supabase", "dbmate", "goose" or "none". The marker comments of the tool split a migration file into up and down sections, which are analysed as migrations of their own: `-- migrate:up` and `-- migrate:down` of dbmate, `-- +goose Up` and `-- +goose Down` of goose. The Supabase CLI runs every file as one migration. Default: "none", every file is one migration. - **`--lint-down`**=*`<true|false>`* — If `false`, the down sections of migration files are not linted. Default: `true`. - **`--template-syntax`**=*`<go-printf|rust-fmt|none>`* — The format strings that the files are: "go-printf" for Go's `fmt.Sprintf` (`%s`, `%d`, `%[1]v`, `%%`), "rust-fmt" for Rust's `format!` (`{}`, `{0}`, `{name}`, `{{`), or "none". The analysis reads the SQL around the placeholders. Default: "none". - **`--line-width`**=*`NUMBER`* — Maximum line width before breaking. Default: 100. - **`--indent-size`**=*`NUMBER`* — Number of spaces (or tab width) for indentation. Default: 2. - **`--indent-style`**=*`<spaces|tabs>`* — Indentation style: "spaces" or "tabs". Default: "spaces". - **`--keyword-case`**=*`<upper|lower>`* — Keyword casing: "upper" or "lower". Default: "lower". - **`--constant-case`**=*`<upper|lower>`* — Constant casing (NULL, TRUE, FALSE): "upper" or "lower". Default: "lower". - **`--type-case`**=*`<upper|lower>`* — Data type casing (text, varchar, int): "upper" or "lower". Default: "lower". - **`--comma-style`**=*`<trailing|leading>`* — Where a comma sits when a list breaks: "trailing" or "leading". Default: "trailing". - **`--logical-operator-placement`**=*`<trailing|leading>`* — Where a boolean operator sits when a condition breaks: "trailing" or "leading". Default: "trailing". - **`--layout`**=*`<fit|expanded>`* — How a statement is laid out: "fit" breaks only when a line would exceed the line width, "expanded" always breaks between clauses, between the items of a select list, before every AND/OR of a condition and before every CASE branch. Default: "fit". - **`--values-row-layout`**=*`<fit|expanded>`* — How VALUES rows are laid out: "fit" breaks only past the line width, "expanded" puts each row on its own indented line. Default: "fit". - **`--cast-style`**=*`<cast|operator>`* — How an explicit cast is spelled: "cast" for `CAST(x AS t)`, "operator" for `x::t`. Default: "cast". - **`--clause-body-style`**=*`<break|compact>`* — Where the body of a clause starts: "break" for a new line, "compact" to keep the first element on the keyword line. Compact also keeps a select list of a single item on the select line. Default: "break". - **`--isolate-semicolon`**=*`<true|false>`* — If `true`, the terminating semicolon goes on its own line when the statement spans several lines. Default: `false`. - **`--skip-fn-bodies`**=*`<true|false>`* — If `true`, skip formatting of SQL and PL/pgSQL function and `DO` bodies (keep them verbatim). Default: `false`. - **`--connection-string`**=*`ARG`* — A connection string that encodes the full connection setup. When provided, it takes precedence over the individual fields. Can also be set via the `DATABASE_URL` environment variable. - **`--host`**=*`ARG`* — The host of the database. Required if you want database-related features. All else falls back to sensible defaults. Can also be set via the `PGHOST` environment variable. - **`--port`**=*`ARG`* — The port of the database. Can also be set via the `PGPORT` environment variable. - **`--username`**=*`ARG`* — The username to connect to the database. Can also be set via the `PGUSER` environment variable. - **`--password`**=*`ARG`* — The password to connect to the database. Can also be set via the `PGPASSWORD` environment variable. - **`--database`**=*`ARG`* — The name of the database. Can also be set via the `PGDATABASE` environment variable. - **`--search-path`**=*`ARG`* — The schemas that unqualified names are looked up in, like the `search_path` of Postgres. Schema names or glob patterns like `["public", "app_*"]`. Default: `["public"]`. - **`--allow-statement-executions-against`**=*`ARG`* — Glob patterns of the databases that code actions may execute statements against, matched against `host:port/database`. A pattern without a port, e.g. `localhost/*`, is matched against `host/database` and allows every port. - **`--conn-timeout-secs`**=*`ARG`* — The connection timeout in seconds. Default: `10`. - **`--schema-file`**=*`PATH`* — A schema file that `postgres-language-server schema-export` wrote, relative to the configuration file, or to the working directory as an argument. Type checks, completions and hover use it when no database is connected, or when the connection fails. A connected database takes precedence. - **`--disable-db`** — Actively disable all database-related features.
