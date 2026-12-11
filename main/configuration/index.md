# Configuration

The Postgres Language Server reads its settings from CLI options or a configuration file named `postgres-language-server.jsonc`. Create one per project so that everyone on the team gets the same results in the CLI and in their editor. Many options of the configuration file are also CLI options.

## Configuration sources

Settings apply from lowest to highest precedence: the built-in defaults, the configuration file, the environment (`DATABASE_URL`, `PGHOST` and the related variables), then the overrides of the editor (see [Configuration overrides](<https://pg-language-server.com/main/reference/editor_integration/#configuration-overrides>)) or the options of the CLI.

The options of the CLI, such as `--search-path` or `--host`, take the place of the client override for a run of the CLI, with the same precedence and the same rules: a list replaces the list of the configuration file instead of being appended to it, so `--search-path app` searches `app` only, and a connection option (`--host`, `--port`, `--username`, `--password`, `--database`) replaces its part of a `db.connectionString` of the configuration file or the environment and keeps the rest, so `--database app_test` connects to the same server with the same credentials, unless `--connection-string` is passed too.

## Configuration file structure

A configuration file is usually placed in your project’s root folder. It is organized around the tools that are provided. All tools except the formatter and pglinter are enabled by default, and some require additional setup like a database connection.

```
{
  "$schema": "https://pg-language-server.com/latest/schema.json",
  "linter": {
    "enabled": true,
    "rules": {
      "recommended": true,
      "banDropColumn": "off",
      "preferBigInt": { "level": "warn", "options": { "checkSmallint": false } }
    },
    "groups": {
      "safety": "warn",
      "style": "off"
    }
  },
  "typecheck": {
    "enabled": true
  },
  "format": {
    "enabled": true,
    "keywordCase": "lower"
  }
}
```

### Linter rules

Rule names are flat and unique across all groups. Configure each rule directly under `linter.rules`:

```
"linter": {
  "rules": {
    "banDropColumn": "off",                // simple level: "off" | "info" | "warn" | "error"
    "preferBigInt": {                        // or with options
      "level": "warn",
      "options": { "checkInt": true, "checkSmallint": false }
    }
  }
}
```

The `preferBigInt` rule accepts the options `checkInt` (default `true`) and `checkSmallint` (default `true`).

### Linter groups

Groups let you set a level for all rules in the group at once:

```
"linter": {
  "groups": {
    "style": "off",
    "destructive": "error"
  }
}
```

Available groups: `correctness`, `safety`, `destructive`, `style`, `typecheck`, `nursery`.

### Presets

`linter.rules.recommended` (default `true`) enables all rules marked as recommended. `linter.rules.all` enables every rule. Nursery rules are never enabled by presets.

### Typecheck group

The rules in the `typecheck` group need the schema of a database, from a connection or from a schema file in `db.schemaFile` (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>)). Two settings affect them:

- `typecheck.enabled: false` turns the `typecheck` rules off.
- `linter.groups.typecheck` sets the level of the `typecheck` rules, like any other group.

### Precedence

From highest to lowest:

1. `linter.rules.<rule>` — explicit rule setting
2. `linter.rules.safety.<rule>` — deprecated per-rule setting (see below)
3. `linter.groups.<group>` — group level
4. `linter.rules.recommended` / `linter.rules.all` preset (nursery never enabled)

### Removed `linter.rules.safety` form

The nested form `linter.rules.safety.<rule>` from before 0.27 is an error since 1.0. `postgres-language-server migrate` rewrites it, see [Upgrading to 1.0](<https://pg-language-server.com/main/guides/upgrading_to_1_0/index.md>).

## Where the configuration is loaded from

The configuration is resolved in this order, and the first match wins:

1. The path passed with `--config-path`, or the configuration path set in your editor. The language server (`lsp-proxy`, `start`) also reads it from `PGLS_CONFIG_PATH`; `check` and `format` only take `--config-path`. Not finding a configuration file there is an error.
2. A `postgres-language-server.jsonc` in the project directory or any of its parent directories. A `postgrestools.jsonc`, the name from before 1.0, is an error. The project directory is the working directory of the CLI, or the workspace folder in an editor.
3. The user configuration, a `postgres-language-server.jsonc` in your configuration directory:

| Platform | Location |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/postgres-language-server/`, or `~/.config/postgres-language-server/` if `XDG_CONFIG_HOME` is not set |
| macOS | `$XDG_CONFIG_HOME/postgres-language-server/` or `~/.config/postgres-language-server/`, then `~/Library/Application Support/postgres-language-server/` |
| Windows | `%APPDATA%\postgres-language-server\` |

1. The built-in defaults.

The user configuration is only a fallback for projects without a configuration file. It is never merged into a project configuration. To share settings between projects and the user configuration, extend it explicitly from the project configuration (see below).

The user configuration applies to the project as if it were placed in the project directory: globs in `files` and the VCS settings are resolved against the project. Relative paths in its `extends` are resolved against its own directory.

When the user configuration applies, the CLI prints `Using the user configuration at <path>` to stderr, and the language server writes it to its log.

The language server reloads the configuration when any of these files is created, changed, or deleted: the configuration files below each workspace folder, the configuration file above a workspace folder that applies to it, the configuration file set in your editor, the user configuration, and the files that a loaded configuration file `extends`.

## Sharing settings with `extends`

`extends` lists configuration files to inherit from, for example to share the linter setup between several projects of a monorepo. They are applied from left to right, so a later file overrides an earlier one, and the settings of the file that declares `extends` take precedence over all of them.

```
{
  "$schema": "https://pg-language-server.com/latest/schema.json",
  "extends": ["../postgres-language-server.base.jsonc"],
  "db": {
    "database": "billing"
  }
}
```

The entries can point at files in different places:

```
{
  "extends": [
    // relative to this file
    "./shared/base.jsonc",
    // relative to your home directory
    "~/.config/postgres-language-server/postgres-language-server.jsonc",
    // a package in node_modules
    "@acme/pgls-config"
  ]
}
```

- Entries starting with `~/` (or `~\` on Windows) are resolved against your home directory. This works on every platform, so a project can extend your user configuration with the same path on macOS and Linux. Only your own home directory is supported: `~user/` is not expanded.
- Entries starting with `.` or ending in `.jsonc` are resolved relative to the directory of the configuration file that declares them. Absolute paths are used as they are.
- Any other entry is resolved as a package, like `require` would in Node.js.
- An extended file can itself use `extends`; its entries are resolved relative to that file, packages from its folder, and applied before it. Files that extend each other in a cycle, or more than 10 levels deep, are an error.

## Configuring a database connection

The `db` section sets the connection that type checking, completions, hover, PL/pgSQL checks and database linting use. See [Configure database connection](<https://pg-language-server.com/main/guides/configure_database/index.md>). Instead of a connection, `db.schemaFile` can point at a schema file that `schema-export` wrote, for everything but database linting and executing statements (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>)). A nested configuration file has its own `db.schemaFile`, relative to its folder.

## Nested configurations / monorepos

A repository can hold more than one configuration file. Each file uses the nearest `postgres-language-server.jsonc` in its own folder or above it, so different folders can point at different databases or use different linter and formatter settings:

```
my-repo/
├── postgres-language-server.jsonc      # applies to everything else
└── src/
    ├── db1/
    │   ├── postgres-language-server.jsonc  # applies to src/db1/**
    │   └── migrations/0001_init.sql
    └── db2/
        ├── postgres-language-server.jsonc  # applies to src/db2/**
        └── schema.sql
```

The language server finds the configuration files below each workspace folder when it starts, and reloads them when one is created, changed, or deleted, or when a workspace folder is added or removed. Each workspace folder is a project of its own, so a file belongs to the deepest workspace folder that contains it. The `check` and `format` commands use the configuration files below the working directory: the ones in the folders between the working directory and each path they check, and the ones below the folders they check.

A nested configuration file inherits nothing from the configuration files above it: settings it does not set have their defaults. To share settings, [extend](<#sharing-settings-with-extends>) the parent configuration explicitly; the nested file's own settings take precedence:

```
{
  "extends": ["../../postgres-language-server.jsonc"],
  "db": {
    "database": "db1"
  }
}
```

Paths in a nested configuration file, such as `migrations.migrationsDir`, are relative to its folder.

The [user configuration](<#where-the-configuration-is-loaded-from>) is a fallback for the workspace root only. When there is no configuration file at or above the root, it applies to the files that no nested configuration file covers. It is never merged into a nested configuration file. To use it there, extend it explicitly, for example with `"extends": ["~/.config/postgres-language-server/postgres-language-server.jsonc"]`.

The database environment variables (`DATABASE_URL`, `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`) override the connection of the root configuration, as without nested configurations. In a nested configuration file, they only fill in the connection options that the file doesn't set itself, so that each folder keeps its own database even when, for example, `DATABASE_URL` is set in your shell or CI:

- An environment variable is used for an option (`host`, `port`, `username`, `password`, `database`) that the nested file doesn't set itself. An option that the file only gets through `extends` is overridden like in the root configuration.
- `DATABASE_URL` is only used when the nested file sets none of `connectionString`, `host`, `port`, `username`, `password`, and `database` itself, because a connection string takes precedence over the other options.
- The database options passed to the CLI, such as `--connection-string`, and the editor's client overrides apply to every configuration file.

Each workspace folder uses its own settings. When the configuration file of a workspace folder can't be loaded, the error is reported and the folder keeps the settings it had, or the defaults if it is new, until the file is fixed; its nested configuration files are not loaded meanwhile. Files outside every workspace folder use the default settings. A nested configuration file that can't be loaded gives its folder the default settings, and `check` reports it as an error but still checks the other files.

Things to keep in mind:

- Configuration files in hidden folders, `node_modules`, `target`, folders ignored by `.ignore` files, folders that the configuration above them ignores through `files.ignore` or `files.include`, and the user configuration directory are not loaded as nested configurations. Folders ignored by `.gitignore` are skipped too when the root configuration uses it (`vcs.enabled` and `vcs.useIgnoreFile`). Ignoring the large folders that hold no SQL files also makes the search faster.
- A nested configuration file inside the migrations folder of the configuration above it replaces its settings there too, including `migrations`: without its own `migrations.migrationsDir`, the files there are not migrations. Set `migrations` in that file, or extend the configuration above it.
- Paths are compared as they are spelled, without `.` and `..`. A file opened by its real path belongs to a workspace folder opened through a symlink, but not the other way round, and on case-insensitive file systems a path has to use the same case as the workspace folder.
- When the workspace folder (or the working directory of the CLI) is your home directory or a filesystem root, nested configuration files are not looked up, because those folders hold unrelated projects.
- The search stops after 100,000 files and folders, or 12 levels of folders below the workspace folder, and logs a warning. Configuration files beyond that are not used.
- The database connection of a project is only opened when a file of that project needs it. Projects that point at the same database share its connection and schema cache.
- When a configuration file is passed explicitly with `--config-path`, it applies to all files and nested configuration files are not looked up.
- `dblint` uses the configuration of the working directory.

## SQL templates of Go and Rust programs

SQL files that a Go or Rust program fills in with `fmt.Sprintf` or `format!` can be read as templates, see [SQL Templates in Go and Rust](<https://pg-language-server.com/main/guides/sql_templates/index.md>).

## Specifying files to process

Which files are processed is set on the command line, with `files.include` and `files.ignore`, or by your VCS, see [Files and VCS](<https://pg-language-server.com/main/guides/vcs_integration/index.md>).
