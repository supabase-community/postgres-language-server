# Getting Started

The Postgres Language Server can be installed as a development dependency of your project, a standalone executable, or as an extension of your favorite editor.

Install via your package manager if you use one:

```sh
pnpm add -D -E @postgres-language-server/cli
```

Alternatively, most [editor integrations](guides/ide_setup.md) will manage the installation for you, or you can install it as a [standalone executable](manual_installation.md).

## Configuration

We recommend creating a `postgres-language-server.jsonc` configuration file for each project. This eliminates repetitive CLI options and ensures a consistent configuration in your editor. Some options are only available from a configuration file. This step is optional though: if you are happy with the defaults, you don’t need a configuration file. To create the `postgres-language-server.jsonc` file, run the `init` command in the root folder of your project:

```sh
postgres-language-server init
```

You’ll now have a `postgres-language-server.jsonc` file in your directory:

[//]: # "BEGIN DEFAULT_CONFIGURATION"

```json
{
  "$schema": "https://pg-language-server.com/latest/schema.json",
  "extends": [],
  "vcs": {
    "enabled": false,
    "clientKind": "git",
    "useIgnoreFile": false
  },
  "files": {
    "ignore": []
  },
  "linter": {
    "enabled": true,
    "rules": {
      "recommended": true
    }
  },
  "splinter": {
    "enabled": true
  },
  "format": {
    "enabled": false
  },
  "pglinter": {
    "enabled": false
  },
  "typecheck": {
    "enabled": true
  },
  "plpgsqlCheck": {
    "enabled": true
  },
  "db": {
    "host": "127.0.0.1",
    "port": 5432,
    "username": "postgres",
    "password": "postgres",
    "database": "postgres",
    "connTimeoutSecs": 10,
    "disableConnection": false
  }
}
```

[//]: # "END DEFAULT_CONFIGURATION"

Make sure to edit the database connection settings to connect to your local development database. In a Supabase project, `init` detects `supabase/config.toml` and sets the connection to the local Supabase database (see [Supabase projects](guides/configure_database.md#supabase-projects)). To see all options, run `postgres-language-server --help`.

You can use your current `postgres-language-server` version instead of "latest" in the `$schema` URL, e.g. `https://pg-language-server.com/0.28.2/schema.json`. The versions are listed in the version selector of this site.

## Usage

Let's get a quick overview of how to use the Postgres Language Server in your project.

### Command-line interface

The CLI exposes a `check` command that will run all checks on the given files or paths.

```sh
# check a specific file
postgres-language-server check myfile.sql

# check a directory
postgres-language-server check supabase/migrations
```

Run `postgres-language-server --help` for all options. The CLI options take precedence over what is loaded from `postgres-language-server.jsonc`.

### Editor Integrations

The language server has extensions for VS Code, Cursor, Neovim, Emacs, Helix, Zed and Sublime Text. See [Use in your IDE](guides/ide_setup.md) to set one up.

### Continuous Integration

Run `postgres-language-server check` in your CI pipeline to lint your schema changes and enforce code quality across your team. We provide a [GitHub Action](https://github.com/supabase-community/postgres-language-server-cli-action) to setup the Postgres Language Server in your runner.

See the [Continuous Integration](guides/continuous_integration.md) guide for an example.


