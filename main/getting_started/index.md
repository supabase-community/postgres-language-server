# Quick Start

Install the CLI first, see [Installation](<https://pg-language-server.com/main/installation/index.md>). Editor extensions install it for you, see [Use in your IDE](<https://pg-language-server.com/main/guides/ide_setup/index.md>).

## Configuration

We recommend creating a `postgres-language-server.jsonc` configuration file for each project. This eliminates repetitive CLI options and ensures a consistent configuration in your editor. Some options are only available from a configuration file. This step is optional though: if you are happy with the defaults, you don’t need a configuration file. To create the `postgres-language-server.jsonc` file, run the `init` command in the root folder of your project:

```
postgres-language-server init
```

You’ll now have a `postgres-language-server.jsonc` file in your directory:

```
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

Make sure to edit the database connection settings to connect to your local development database. Without a database, `db.schemaFile` can point at a schema file that `postgres-language-server schema-export` wrote, for the type checks, completions and hover (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>)). In a Supabase project, `init` detects `supabase/config.toml` and sets the connection to the local Supabase database (see [Supabase projects](<https://pg-language-server.com/main/guides/configure_database/#supabase-projects>)). To see all options, run `postgres-language-server --help`.

You can use your current `postgres-language-server` version instead of "latest" in the `$schema` URL, e.g. `https://pg-language-server.com/0.28.2/schema.json`. The versions are listed in the version selector of this site.

## Usage

Let's get a quick overview of how to use the Postgres Language Server in your project.

### Command-line interface

The CLI exposes a `check` command that will run all checks on the given files or paths.

```
# check a specific file
postgres-language-server check myfile.sql

# check a directory
postgres-language-server check supabase/migrations
```

Run `postgres-language-server --help` for all options. The CLI options take precedence over what is loaded from `postgres-language-server.jsonc`.

### Editor Integrations

The language server has extensions for VS Code, Cursor, Neovim, Emacs, Helix, Zed and Sublime Text. See [Use in your IDE](<https://pg-language-server.com/main/guides/ide_setup/index.md>) to set one up.

### Coding Agents

A coding agent can set the Postgres Language Server up for you and check the SQL it writes. See [Use with Coding Agents](<https://pg-language-server.com/main/guides/coding_agents/index.md>) for a prompt to paste.

### Continuous Integration

Run `postgres-language-server check` in your CI pipeline to lint your schema changes and enforce code quality across your team. We provide a [GitHub Action](<https://github.com/supabase-community/postgres-language-server-cli-action>) to setup the Postgres Language Server in your runner.

To check without database credentials, commit the schema file of `schema-export` and run `postgres-language-server check --disable-db --schema-file schema.json`. See the [Continuous Integration](<https://pg-language-server.com/main/guides/continuous_integration/index.md>) guide for an example.
