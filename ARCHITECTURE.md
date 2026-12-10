## Architecture

This document describes the high-level architecture of postgres_lsp. If you want to familiarize yourself with the code base, you are just in the right place!

> Since the project still evolves rapidly, this document may not be up-to-date. If you find any inconsistency, please let us know by creating an issue.

### Bird's Eye View

On the highest level, the postgres language server is a thing which accepts input source code, cuts it into individual sql statements and parses and analyses each. In addition, it connects to a postgres database and loads a snapshot of its schema with all required type information such as tables, columns and functions. The result of the parsing is used alongside the catalog (the snapshot plus the DDL of the file) to answer queries about a statement.

The client can submit a delta of input data (typically, a change to a single file), and the server will update the affected statements and their analysis accordingly. The underlying engine makes sure that we only re-parse and re-analyse what is necessary.

### Entry Points

There are two main entry points, both thin frontends over the shared `pgls_workspace` API:

- `crates/pgls_lsp` — the language server. It spawns the server and listens for incoming LSP messages.
- `crates/pgls_cli` — the command-line interface, exposing commands like `check`. The published binary is `postgres-language-server` (legacy name `postgrestools`).

### Layering

Crates depend only on crates in a layer below them. This is the layering we're moving to; [CONTRIBUTING.md](./CONTRIBUTING.md#api-conventions) has the conventions that go with it.

```
apps        pgls_cli ─► pgls_lsp ─┐                     pgls_wasm
                                  │                         │
                    pgls_lsp_converters (ls-types) ◄────────┤
                                  ▼                         ▼
service     pgls_workspace  (wire types, settings from configuration, documents, one database registry)
                 │
features    pgls_completions  pgls_hover  pgls_inlay_hints  pgls_semantic_tokens
                 │            (from the resolver's references; tree-sitter only for completions and unparsable hover)
checks      pgls_analyser (+ rules) ─► pgls_walk ─► pgls_resolve ─► pgls_catalog
            pgls_suppressions ─► pgls_analyse
            pgls_typecheck, pgls_plpgsql_check, pgls_splinter, pgls_pglinter ─► pgls_analyse, pgls_catalog
config      pgls_configuration ─► pgls_analyse (framework, generated rule table, rule options), pgls_format_options,
                                  pgls_migrations, pgls_matcher, pgls_diagnostics (bpaf behind a feature)
syntax      pgls_query_ext (statement source: bodies, offsets, tokens) ─► pgls_query (generated nodes, AST methods)
            pgls_statement_splitter ─► pgls_lexer (tokenizer folded in; keywords and identifier rules; no diagnostics)
format      pgls_pretty_print ─► pgls_query, pgls_lexer, pgls_format_options
foundation  pgls_text_size  pgls_line_index  pgls_text_edit  pgls_console/pgls_markup  pgls_diagnostics  pgls_fs  pgls_env
```

Where the code still differs:

- `pgls_configuration` depends on `pgls_analyser` and `pgls_pretty_print`, and `pgls_suppressions` and `pgls_splinter` depend on configuration or the analyser. So the frontends, the xtasks and the checks build the whole analysis stack and libpg_query. The rule table and rule options move to `pgls_analyse`, and the formatter options to a new leaf crate, `pgls_format_options`.
- `pgls_lsp` and `pgls_wasm` depend on feature and analysis crates directly, and each converts LSP types on its own. The conversions move to a new `pgls_lsp_converters` crate on `ls-types`, which wasm can use too.
- `pgls_lexer` and `pgls_query_ext` depend on `pgls_diagnostics` for one diagnostic each, and `pgls_treesitter` depends on `pgls_catalog`.
- `pgls_tokenizer`, `pgls_query_macros`, `pgls_lexer_codegen`, `pgls_pretty_print_codegen` and `pgls_workspace_macros` are still separate crates. The first is folded into `pgls_lexer`, the codegen crates become `xtask` generators with checked-in output, and the workspace macro goes.

### Code Map

This section talks briefly about various important crates and data structures. All crates are prefixed with `pgls_`.

#### Core infrastructure

##### `crates/pgls_workspace`

The main API for consumers of the IDE (both the LSP and the CLI). It stores the internal state of the workspace — the database snapshots, the parsed documents and their per-feature analysis — and orchestrates the feature crates. Its `_macros` companion (`pgls_workspace_macros`) generates repetitive glue code.

##### `crates/pgls_fs`

Virtual file system abstraction used to read and watch source files.

##### `crates/pgls_configuration`

Configuration model and loading. `pgls_configuration_macros` generates the merge/partial boilerplate.

##### `crates/pgls_env`

Environment variables and runtime configuration constants.

#### Parser and language processing

##### `crates/pgls_query`

Wraps `libpg_query` to parse an SQL statement into a Postgres AST (`NodeEnum`). Also provides deparsing, normalization, fingerprinting, statement splitting hints, plpgsql parsing, and mutable/immutable node iterators, methods on the AST's types (`ast_impl/`), and names: identifiers as written (`Identifier`) and qualified names (`QualifiedName`). Much of the repetitive node code is generated by `pgls_query_macros` from the protobuf definitions shipped with `libpg_query`.

##### `crates/pgls_query_ext`

The statements in the body of a function (`function_body`), with the offsets that map them back to the source, and the parser's syntax diagnostics (`SyntaxDiagnostic`).

##### `crates/pgls_lexer` / `crates/pgls_tokenizer`

Tokenize the input source code. `pgls_tokenizer` is the low-level scanner; `pgls_lexer` enriches it with whitespace tokens. `pgls_lexer_codegen` generates the token definitions.

##### `crates/pgls_statement_splitter`

Cuts the input source code into individual SQL statements, and a PL/pgSQL body into its declarations, statements and the SQL in them (`plpgsql::PlpgsqlSplit`), also while it doesn't compile.

##### `crates/pgls_treesitter`

Tree-sitter integration used by features (e.g. completions and hover) that need positional/CST context. `pgls_treesitter_grammar` holds the grammar.

##### `crates/pgls_catalog`

The database catalog. `Snapshot` is the schema of the connected database (tables, columns, functions, types, ...), loaded by introspection queries or from JSON. `Catalog` applies the DDL of the current file on top of it without touching the database. The columns of a view or `CREATE TABLE AS` come from the caller, which takes them from the statement's resolution. Lookups answer found, missing, or unknown, so the typecheck rules only report what is certainly wrong.

`typing/` ports Postgres' type rules (coercion, common types, polymorphic types, and function and operator overload resolution) from the latest supported Postgres, and links the Postgres function each port follows. The resolver infers the type of every expression with them.

Like `pgls_pretty_print`, the per-statement code has one module per parse node: `catalog/ddl/<node>.rs` (`apply_<node>`) for the effects of DDL, with a single dispatcher in its `mod.rs`.

##### `crates/pgls_resolve`

The name resolver: it checks a statement against the catalog and returns its findings, the output columns of its query, and, on request, what names resolve to with certainty (functions, columns, relations, types, SQL function parameters, and string literals coerced to enums), for features like inlay hints and semantic tokens. It has one module per parse node, `nodes/<node>.rs` (`resolve_<node>`), with a single dispatcher in `nodes/mod.rs`. The walk (`pgls_walk`) resolves each statement once and shares the resolution with lint, the editor features and the catalog.

#### Formatting

##### `crates/pgls_pretty_print`

SQL pretty-printer / formatter: normalizes the AST and renders it back to formatted SQL with a safety re-parse check. `pgls_pretty_print_codegen` generates the per-node emitters.

#### Analysis and linting

##### `crates/pgls_analyse` / `crates/pgls_analyser`

The linting framework. `pgls_analyse` provides the rule registry, categories, filters, and metadata; `pgls_analyser` hosts the concrete lint rules and the linter runtime.

##### `crates/pgls_walk`

The walk over the statements of a file, like the database runs them: the catalog and the session follow each statement, migration sections run on their own, and statements that don't parse or use placeholder names taint the catalog. Lint and the workspace's editor features share it, so that they see the same catalog and session at each statement.

##### `crates/pgls_pglinter`

Integration with the `pglinter` Postgres extension for database-level linting.

##### `crates/pgls_splinter`

Runs Splinter rules against a live database connection to surface schema/security advisories.

##### `crates/pgls_templating`

SQL files that a host fills in before Postgres sees them: Go's `fmt.Sprintf` and Rust's `format!` templates, and goose's `ENVSUB`. The analysis reads `Preprocessed`, the text with each substitution replaced by a placeholder of the same length.

##### `crates/pgls_typecheck`

The fallback type check against the database: it `PREPARE`s a statement on a connection, after setting the search path, and turns Postgres' error into a diagnostic. It runs for statements that only reference objects that exist unchanged in the database. The static checks are the `typecheck` rules, built on `pgls_catalog` and `pgls_resolve`.

##### `crates/pgls_suppressions`

Handles `-- pgls-ignore` style rule suppression comments.

##### `crates/pgls_migrations`

What the language server knows about migration tools (Supabase, dbmate, goose, and plain SQL files). Every tool implements every method of one `MigrationTool` trait, and calls shared helpers for what it does like other tools: which files are migrations and their versions, how a file splits into up and down sections with their transaction mode, the diagnostics for misplaced markers, and how `init` finds the tool's projects. The workspace keeps what the tool of a file's settings says about its text, and the analyser runs each section on its own.

#### Feature crates

##### `crates/pgls_completions`, `crates/pgls_hover`

Autocompletion and hover providers. They operate on the catalog as of the statement at the cursor plus that statement and its parse results, and are intentionally free of any language-server flavour so they can be reused from the CLI. Hover shows the function overload, column, or relation that the name resolver resolves the hovered name to, and falls back to looking objects up by name when there is no unique reference.

##### `crates/pgls_inlay_hints`, `crates/pgls_semantic_tokens`

Inlay hints and semantic tokens of a single statement, built from the references of the name resolver. The workspace walks the file with `pgls_walk`, like lint, so that each statement sees the objects created earlier in the file.

#### Diagnostics and utilities

- `crates/pgls_diagnostics`, `pgls_diagnostics_categories`, `pgls_diagnostics_macros` — error and warning reporting model, the registry of diagnostic categories, and the derive macros.
- `crates/pgls_console` / `pgls_markup` — terminal output and markup.
- `crates/pgls_text_edit`, `pgls_text_size` — text manipulation and byte/char range types.
- `crates/pgls_line_index` — converts offsets to line/column positions in UTF-8, UTF-16 or UTF-32 and back, for the language server and the WASM bindings, and the character positions that Postgres reports to offsets. Positions are converted with it, not by hand.
- `crates/pgls_matcher` — Unix shell style pattern matching (glob).
- `crates/pgls_test_utils`, `pgls_test_macros` — shared test helpers and the `db_test` attribute.
- `crates/pgls_postgres_regress` — Postgres' own regression SQL for every supported major version, with Postgres' verdict per statement, the output column types and the objects after each file. Recorded by `just record-regress`; the analyser, the printer and the splitter test against it.
- `crates/pgls_wasm` — WASM bindings for browser/editor integrations.

### TypeScript packages

Editor integrations and distribution live under `packages/`:

- `@postgres-language-server/backend-jsonrpc` — JSON-RPC bridge to the workspace (legacy: `@postgrestools/backend-jsonrpc`).
- `@postgres-language-server/cli` — the npm package of the CLI (legacy: `@postgrestools/postgrestools`).
- `@postgres-language-server/wasm` — the WASM build for browsers and editors.
