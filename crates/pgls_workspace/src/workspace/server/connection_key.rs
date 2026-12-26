use std::hash::{DefaultHasher, Hash, Hasher};

use crate::settings::DatabaseSettings;

/// A unique identifier for database connection settings
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ConnectionKey {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub database: String,
}

impl ConnectionKey {
    /// Tells the database of `settings` apart from others, `None` if they use none.
    pub(crate) fn id(settings: &DatabaseSettings) -> Option<u64> {
        settings.enable_connection.then(|| {
            let mut hasher = DefaultHasher::new();
            Self::from(settings).hash(&mut hasher);
            hasher.finish()
        })
    }

    /// Fingerprints the connection parameters of `settings` that the key does not cover, so that
    /// a change to one of them replaces the pools and ends the backoffs of the connection instead
    /// of being silently ignored. Hashing keeps the credentials out of the state, and therefore
    /// out of anything that prints it.
    pub(crate) fn fingerprint(settings: &DatabaseSettings) -> u64 {
        let mut hasher = DefaultHasher::new();
        settings.connection_string.hash(&mut hasher);
        settings.password.hash(&mut hasher);
        settings.conn_timeout_secs.hash(&mut hasher);
        hasher.finish()
    }
}

impl From<&DatabaseSettings> for ConnectionKey {
    fn from(settings: &DatabaseSettings) -> Self {
        Self {
            host: settings.host.clone(),
            port: settings.port,
            username: settings.username.clone(),
            database: settings.database.clone(),
        }
    }
}
