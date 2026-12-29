use std::hash::{DefaultHasher, Hash, Hasher};

use crate::{settings::DatabaseSettings, workspace::maintenance::DatabaseId};

/// Identifies a connection by all of its settings. Its pools, health, catalog and sizes belong to
/// exactly these: with others, e.g. another `hostaddr` in the connection string, they can be those
/// of another server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ConnectionKey {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub database: String,
    /// The hash of the settings that the fields above don't show. Hashing keeps the credentials
    /// out of the state, and therefore out of anything that prints it.
    settings: u64,
}

impl ConnectionKey {
    /// Whether both connections may be to the same database, as far as their names tell: a schema
    /// change over one of them can be one for the other.
    pub(crate) fn may_share_database(&self, other: &Self) -> bool {
        self.host == other.host && self.port == other.port && self.database == other.database
    }
}

impl From<&ConnectionKey> for DatabaseId {
    fn from(key: &ConnectionKey) -> Self {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        Self(hasher.finish())
    }
}

impl From<&DatabaseSettings> for ConnectionKey {
    fn from(settings: &DatabaseSettings) -> Self {
        let mut hasher = DefaultHasher::new();
        settings.connection_string.hash(&mut hasher);
        settings.password.hash(&mut hasher);
        settings.conn_timeout_secs.hash(&mut hasher);
        Self {
            host: settings.host.clone(),
            port: settings.port,
            username: settings.username.clone(),
            database: settings.database.clone(),
            settings: hasher.finish(),
        }
    }
}
