//! The sizes of tables and schemas that hover shows, looked up one object at a time when hover
//! shows it, see [`pgls_hover::RelationSizes`]. The snapshot doesn't have them: computing
//! `pg_total_relation_size` for every relation made it several times slower to load.

use std::time::Duration;

use parking_lot::Mutex;
use pgls_catalog::{Schema, Table};
use rustc_hash::FxHashMap;

use super::connection_key::ConnectionKey;
use super::{DatabasePools, WorkspaceServer};
use crate::WorkspaceError;
use crate::diagnostics::is_connection_failure;
use crate::settings::DatabaseSettings;

/// How long a lookup waits in all, with the wait for a connection of the pool. Hover waits for
/// it, once per object and [`RELATION_SIZE_TTL`]. The size of a table is a few `stat` calls; the
/// size of a schema one per relation, at most
/// [`pgls_catalog::sizes::SCHEMA_SIZE_RELATIONS_MAX`], about 0.3 s.
const RELATION_SIZE_WAIT_MAX: Duration = Duration::from_millis(500);

/// How long a size, or that there is none, is reused. Sizes change all the time; hover shows them
/// as an estimate.
const RELATION_SIZE_TTL: Duration = Duration::from_secs(60);

/// The most sizes that the cache keeps, of all connections. Beyond that the oldest is dropped.
const RELATION_SIZES_MAX: usize = 1024;

/// Which object a size is of: a table or a schema by its oid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Of {
    Table(i64),
    Schema(i64),
}

#[derive(Clone, Debug)]
enum Size {
    Bytes(i64),
    Pretty(String),
}

/// The sizes looked up recently, by connection and object, with when they were looked up. A
/// lookup that timed out or found no such object is kept too, so that hovering the object again
/// doesn't wait again. At most [`RELATION_SIZES_MAX`].
#[derive(Default)]
pub(super) struct RelationSizeCache {
    sizes: Mutex<FxHashMap<SizeKey, LookedUp>>,
}

/// The connection and the object of a size.
type SizeKey = (ConnectionKey, Of);

/// When a size was looked up, and what the lookup found.
type LookedUp = (Duration, Option<Size>);

impl RelationSizeCache {
    /// The size of `of` looked up less than [`RELATION_SIZE_TTL`] before `now`. `None` if there
    /// is none, `Some(None)` if the lookup found none.
    fn get(&self, key: &SizeKey, now: Duration) -> Option<Option<Size>> {
        let sizes = self.sizes.lock();
        let (at, size) = sizes.get(key)?;
        (now.saturating_sub(*at) < RELATION_SIZE_TTL).then(|| size.clone())
    }

    /// Keeps `size`, looked up at `now`, after dropping the expired sizes and, at
    /// [`RELATION_SIZES_MAX`], the oldest. O(sizes) when full.
    fn insert(&self, key: SizeKey, now: Duration, size: Option<Size>) {
        let mut sizes = self.sizes.lock();
        if sizes.len() >= RELATION_SIZES_MAX && !sizes.contains_key(&key) {
            sizes.retain(|_, (at, _)| now.saturating_sub(*at) < RELATION_SIZE_TTL);
            if sizes.len() >= RELATION_SIZES_MAX {
                tracing::debug!("keeping at most {RELATION_SIZES_MAX} relation sizes");
                let oldest = sizes
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    sizes.remove(&oldest);
                }
            }
        }
        sizes.insert(key, (now, size));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.sizes.lock().len()
    }
}

/// The sizes of the database of `settings`, for a hover that came in at `now`.
pub(super) struct DatabaseSizes<'a> {
    pub(super) workspace: &'a WorkspaceServer,
    pub(super) settings: &'a DatabaseSettings,
    pub(super) now: Duration,
}

impl DatabaseSizes<'_> {
    /// The size of `of`, from the cache or else from the database. `None` without a connection
    /// (disabled, or during a backoff), after a failure, a timeout, or if the database has no
    /// such object.
    fn size(&self, of: Of, table: Option<&Table>, schema: Option<&Schema>) -> Option<Size> {
        // An object that only the file creates has a placeholder id, and no size.
        let (Of::Table(id) | Of::Schema(id)) = of;
        if id <= 0 {
            return None;
        }
        let key = (ConnectionKey::from(self.settings), of);
        let cache = &self.workspace.relation_sizes;
        if let Some(size) = cache.get(&key, self.now) {
            return size;
        }
        let looked_up = self.workspace.with_pools(self.settings, self.now, |pools| {
            let DatabasePools { pool, address, .. } = pools.clone();
            let (table, schema) = (table.cloned(), schema.cloned());
            let lookup = async move {
                if let Some(table) = table {
                    pgls_catalog::sizes::table_bytes(&pool, &table)
                        .await
                        .map(|bytes| bytes.map(Size::Bytes))
                } else if let Some(schema) = schema {
                    pgls_catalog::sizes::schema_size(&pool, &schema)
                        .await
                        .map(|size| size.map(Size::Pretty))
                } else {
                    Ok(None)
                }
            };
            let waited = self.workspace.database.runtime.run(async move {
                tokio::time::timeout(RELATION_SIZE_WAIT_MAX, address.unless_refused(lookup)).await
            })?;
            match waited {
                Err(_elapsed) => {
                    tracing::debug!(
                        "The size of {of:?} took longer than {RELATION_SIZE_WAIT_MAX:?}"
                    );
                    Ok(None)
                }
                // A connection failure starts a backoff, as for any other request, and isn't
                // kept: the size is looked up again once the database is back.
                Ok(Err(error)) if is_connection_failure(&error) => Err(WorkspaceError::from(error)),
                Ok(Err(error)) => {
                    tracing::debug!("Failed to look up the size of {of:?}: {error}");
                    Ok(None)
                }
                Ok(Ok(size)) => Ok(size),
            }
        });
        match looked_up {
            None => None,
            Some(Ok(size)) => {
                cache.insert(key, self.now, size.clone());
                size
            }
            Some(Err(error)) => {
                tracing::debug!("Failed to look up the size of {of:?}: {error}");
                None
            }
        }
    }
}

impl pgls_hover::RelationSizes for DatabaseSizes<'_> {
    fn table_bytes(&self, table: &Table) -> Option<i64> {
        match self.size(Of::Table(table.id), Some(table), None)? {
            Size::Bytes(bytes) => Some(bytes),
            Size::Pretty(_) => None,
        }
    }

    fn schema_size(&self, schema: &Schema) -> Option<String> {
        match self.size(Of::Schema(schema.id), None, Some(schema))? {
            Size::Pretty(size) => Some(size),
            Size::Bytes(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: i64) -> SizeKey {
        let settings = DatabaseSettings::default();
        (ConnectionKey::from(&settings), Of::Table(id))
    }

    #[test]
    fn sizes_expire() {
        let cache = RelationSizeCache::default();
        cache.insert(key(1), Duration::ZERO, Some(Size::Bytes(8192)));
        assert!(matches!(
            cache.get(&key(1), RELATION_SIZE_TTL - Duration::from_millis(1)),
            Some(Some(Size::Bytes(8192)))
        ));
        assert!(cache.get(&key(1), RELATION_SIZE_TTL).is_none());
        // That there is no size is kept as well.
        cache.insert(key(2), Duration::ZERO, None);
        assert!(matches!(cache.get(&key(2), Duration::ZERO), Some(None)));
    }

    #[test]
    fn the_cache_is_bounded() {
        let cache = RelationSizeCache::default();
        let max = i64::try_from(RELATION_SIZES_MAX).unwrap();
        for id in 0..=max {
            cache.insert(key(id), Duration::from_millis(id as u64), None);
        }
        assert_eq!(cache.len(), RELATION_SIZES_MAX);
        // The oldest was dropped.
        assert!(cache.get(&key(0), Duration::ZERO).is_none());
        assert!(cache.get(&key(max), Duration::ZERO).is_some());
    }
}
