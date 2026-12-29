use crate::StringSet;
use bpaf::Bpaf;
use pgls_configuration_macros::{Merge, Partial};
use serde::{Deserialize, Serialize};

/// The configuration of the database connection.
#[derive(Clone, Deserialize, Eq, Partial, PartialEq, Serialize)]
#[partial(derive(Bpaf, Clone, Eq, PartialEq, Merge))]
#[partial(skip_derive(Debug))]
#[partial(cfg_attr(feature = "schema", derive(schemars::JsonSchema)))]
#[partial(serde(rename_all = "camelCase", default, deny_unknown_fields))]
pub struct DatabaseConfiguration {
    /// A connection string that encodes the full connection setup.
    /// When provided, it takes precedence over the individual fields.
    /// Can also be set via the `DATABASE_URL` environment variable.
    #[partial(bpaf(long("connection-string")))]
    pub connection_string: Option<String>,

    /// The host of the database.
    /// Required if you want database-related features.
    /// All else falls back to sensible defaults.
    /// Can also be set via the `PGHOST` environment variable.
    #[partial(bpaf(long("host")))]
    pub host: String,

    /// The port of the database.
    /// Can also be set via the `PGPORT` environment variable.
    #[partial(bpaf(long("port")))]
    pub port: u16,

    /// The username to connect to the database.
    /// Can also be set via the `PGUSER` environment variable.
    #[partial(bpaf(long("username")))]
    pub username: String,

    /// The password to connect to the database.
    /// Can also be set via the `PGPASSWORD` environment variable.
    #[partial(bpaf(long("password")))]
    pub password: String,

    /// The name of the database.
    /// Can also be set via the `PGDATABASE` environment variable.
    #[partial(bpaf(long("database")))]
    pub database: String,

    /// The schemas that unqualified names are looked up in, like the `search_path` of Postgres.
    /// Schema names or glob patterns like `["public", "app_*"]`. Default: `["public"]`.
    #[partial(bpaf(long("search-path")))]
    pub search_path: StringSet,

    /// Glob patterns of the databases that code actions may execute statements against, matched
    /// against `host:port/database`. A pattern without a port, e.g. `localhost/*`, is matched
    /// against `host/database` and allows every port.
    #[partial(bpaf(long("allow-statement-executions-against")))]
    pub allow_statement_executions_against: StringSet,

    /// The connection timeout in seconds.
    #[partial(bpaf(
        long("conn-timeout-secs"),
        fallback(Some(10)),
        format_fallback(format_seconds)
    ))]
    pub conn_timeout_secs: u16,

    /// How long a statement executed from the editor may run, in seconds, before Postgres cancels
    /// it. `0` keeps the `statement_timeout` of the database. Default: `60`.
    #[partial(bpaf(hide))]
    pub statement_timeout_secs: u16,

    /// A schema file that `postgres-language-server schema-export` wrote, relative to the
    /// configuration file, or to the working directory as an argument. Type checks, completions
    /// and hover use it when no database is connected, or when the connection fails. A connected
    /// database takes precedence.
    #[partial(bpaf(long("schema-file"), argument("PATH")))]
    pub schema_file: Option<String>,

    /// Actively disable all database-related features.
    #[partial(bpaf(long("disable-db"), req_flag(true)))]
    #[partial(cfg_attr(feature = "schema", schemars(skip)))]
    pub disable_connection: bool,
}

impl std::fmt::Debug for DatabaseConfiguration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseConfiguration")
            .field(
                "connection_string",
                &self.connection_string.as_ref().map(|_| "[redacted]"),
            )
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .field("database", &self.database)
            .field("search_path", &self.search_path)
            .field(
                "allow_statement_executions_against",
                &self.allow_statement_executions_against,
            )
            .field("conn_timeout_secs", &self.conn_timeout_secs)
            .field("statement_timeout_secs", &self.statement_timeout_secs)
            .field("schema_file", &self.schema_file)
            .field("disable_connection", &self.disable_connection)
            .finish()
    }
}

impl std::fmt::Debug for PartialDatabaseConfiguration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PartialDatabaseConfiguration")
            .field(
                "connection_string",
                &self.connection_string.as_ref().map(|_| "[redacted]"),
            )
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("database", &self.database)
            .field("search_path", &self.search_path)
            .field(
                "allow_statement_executions_against",
                &self.allow_statement_executions_against,
            )
            .field("conn_timeout_secs", &self.conn_timeout_secs)
            .field("statement_timeout_secs", &self.statement_timeout_secs)
            .field("schema_file", &self.schema_file)
            .field("disable_connection", &self.disable_connection)
            .finish()
    }
}

/// The default of `--conn-timeout-secs` in the help.
#[allow(
    clippy::ref_option,
    reason = "bpaf passes the parsed value by reference"
)]
fn format_seconds(seconds: &Option<u16>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    seconds.map_or(Ok(()), |seconds| write!(f, "{seconds}"))
}

impl Default for DatabaseConfiguration {
    fn default() -> Self {
        Self {
            connection_string: None,
            disable_connection: false,
            host: "127.0.0.1".to_string(),
            port: 5432,
            username: "postgres".to_string(),
            password: "postgres".to_string(),
            database: "postgres".to_string(),
            search_path: ["public".to_string()].into_iter().collect(),
            allow_statement_executions_against: Default::default(),
            conn_timeout_secs: 10,
            statement_timeout_secs: 60,
            schema_file: None,
        }
    }
}

impl PartialDatabaseConfiguration {
    /// Creates a partial configuration from standard Postgres environment variables.
    ///
    /// Reads `DATABASE_URL`, `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, and `PGDATABASE`.
    /// Returns `None` if no relevant env vars are set.
    pub fn from_env() -> Option<Self> {
        let database_url = pgls_env::DATABASE_URL.value();
        let pghost = pgls_env::PGHOST.value();
        let pgport = pgls_env::PGPORT.value().and_then(|p| p.parse().ok());
        let pguser = pgls_env::PGUSER.value();
        let pgpassword = pgls_env::PGPASSWORD.value();
        let pgdatabase = pgls_env::PGDATABASE.value();

        let has_any = database_url.is_some()
            || pghost.is_some()
            || pgport.is_some()
            || pguser.is_some()
            || pgpassword.is_some()
            || pgdatabase.is_some();

        if !has_any {
            return None;
        }

        Some(Self {
            connection_string: database_url,
            host: pghost,
            port: pgport,
            username: pguser,
            password: pgpassword,
            database: pgdatabase,
            ..Default::default()
        })
    }

    /// Whether it sets an option of the connection: the connection string, the host, port,
    /// username, password or database.
    pub fn sets_connection(&self) -> bool {
        self.connection_string.is_some()
            || self.host.is_some()
            || self.port.is_some()
            || self.username.is_some()
            || self.password.is_some()
            || self.database.is_some()
    }

    /// The part of this environment layer (see [Self::from_env]) that applies to a nested
    /// configuration file whose own `db` section is `own`, without what it extends: the options
    /// that the file doesn't set itself, and `DATABASE_URL` only if the file sets no connection
    /// option, because the connection string takes precedence over the others.
    pub fn for_nested_configuration(&self, own: Option<&Self>) -> Option<Self> {
        let Some(own) = own.filter(|own| own.sets_connection()) else {
            return Some(self.clone());
        };
        let layer = Self {
            connection_string: None,
            host: self.host.clone().filter(|_| own.host.is_none()),
            port: self.port.filter(|_| own.port.is_none()),
            username: self.username.clone().filter(|_| own.username.is_none()),
            password: self.password.clone().filter(|_| own.password.is_none()),
            database: self.database.clone().filter(|_| own.database.is_none()),
            ..Default::default()
        };
        layer.sets_connection().then_some(layer)
    }
}

#[cfg(test)]
mod tests {
    use super::PartialDatabaseConfiguration;

    #[test]
    fn the_environment_only_fills_in_what_a_nested_configuration_does_not_set() {
        let environment = PartialDatabaseConfiguration {
            connection_string: Some("postgres://ci:5432/postgres".to_string()),
            host: Some("ci".to_string()),
            database: Some("postgres".to_string()),
            ..Default::default()
        };

        // Without own connection options, the whole environment applies.
        assert_eq!(
            environment.for_nested_configuration(None),
            Some(environment.clone())
        );
        let timeout_only = PartialDatabaseConfiguration {
            conn_timeout_secs: Some(2),
            ..Default::default()
        };
        assert_eq!(
            environment.for_nested_configuration(Some(&timeout_only)),
            Some(environment.clone())
        );

        // With some, the connection string doesn't, nor do the options the file sets.
        let own_database = PartialDatabaseConfiguration {
            database: Some("db1".to_string()),
            ..Default::default()
        };
        assert_eq!(
            environment.for_nested_configuration(Some(&own_database)),
            Some(PartialDatabaseConfiguration {
                host: Some("ci".to_string()),
                ..Default::default()
            })
        );
        let own_connection = PartialDatabaseConfiguration {
            host: Some("localhost".to_string()),
            database: Some("db1".to_string()),
            ..Default::default()
        };
        assert_eq!(
            environment.for_nested_configuration(Some(&own_connection)),
            None
        );
    }

    #[test]
    fn partial_configuration_debug_redacts_database_secrets() {
        let cfg = pgls_configuration::PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                host: Some("localhost".to_string()),
                password: Some("super-secret".to_string()),
                connection_string: Some("postgres://user:hunter2@localhost:5432/db".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let debug = format!("{cfg:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("hunter2"));
        assert!(debug.contains("localhost"));
    }

    #[test]
    fn partial_configuration_debug_does_not_redact_unset_database_password() {
        let cfg = pgls_configuration::PartialConfiguration {
            db: Some(PartialDatabaseConfiguration {
                host: Some("localhost".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(!format!("{cfg:?}").contains("[redacted]"));
    }
}
