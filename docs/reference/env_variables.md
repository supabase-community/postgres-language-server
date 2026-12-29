# Environment Variables

[//]: # (BEGIN ENV_VARS)

| Variable | Description |
| --- | --- |
| `PGLS_LOG_PATH` | The directory where the Daemon logs will be saved. |
| `PGLS_LOG_LEVEL` | Allows to change the log level: `none`, `trace`, `debug`, `info`, `warn` or `error`. Default is debug for the language server and none for the other commands. This will only affect "pgls*" crates. All others are logged with info level. |
| `PGLS_LOG_KIND` | The format of the logs of the language server: `hierarchical` or `bunyan`. Default: `hierarchical`. |
| `PGLS_LOG_PREFIX_NAME` | A prefix that's added to the name of the log. Default: `server.log.` |
| `PGLS_CONFIG_PATH` | A path to the configuration file, or to a folder with one, for the language server (`lsp-proxy`, `start`). `check` and `format` take `--config-path` instead. |
| `DATABASE_URL` | A connection string that encodes the full database connection setup. |
| `PGHOST` | The host of the database server. |
| `PGPORT` | The port of the database server. |
| `PGUSER` | The username to connect to the database. |
| `PGPASSWORD` | The password to connect to the database. |
| `PGPASSFILE` | The password file to look up the password in when none is configured. Default: `~/.pgpass`. |
| `PGDATABASE` | The name of the database to connect to. |

## Removed

1.0 removed the names from before the rename to Postgres Language Server. If one of them is set, the CLI and the language server stop with an error that names the `PGLS_*` name to set instead.

| Removed | Use instead |
| --- | --- |
| `PGT_LOG_PATH` | `PGLS_LOG_PATH` |
| `PGT_LOG_LEVEL` | `PGLS_LOG_LEVEL` |
| `PGT_LOG_KIND` | `PGLS_LOG_KIND` |
| `PGT_LOG_PREFIX_NAME` | `PGLS_LOG_PREFIX_NAME` |
| `PGT_CONFIG_PATH` | `PGLS_CONFIG_PATH` |


[//]: # (END ENV_VARS)
