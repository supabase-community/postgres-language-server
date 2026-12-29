use std::sync::Arc;
#[cfg(feature = "db")]
use std::{collections::HashMap, time::Duration};

#[cfg(feature = "db")]
use pgls_catalog::CatalogMark;
use pgls_catalog::Snapshot;

#[cfg(feature = "db")]
use super::{
    backoff::{Backoff, BackoffDurations},
    connection_key::ConnectionKey,
    state::Effect,
};
#[cfg(feature = "db")]
use crate::diagnostics::DatabaseConnectionError;
use crate::workspace::SnapshotScope;

/// How long the catalog of a connection may stay unused before it is dropped. A catalog of a
/// large database takes megabytes (see the snapshot memory test), and one that nobody looks at
/// for that long can be loaded again, which takes well under a second for a local database.
#[cfg(feature = "db")]
const CATALOG_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How long the pools of a connection, and each of their connections, may stay unused before
/// they are closed. An open connection holds a backend process on the server, and a project that
/// isn't edited for a while shouldn't keep one. Reconnecting takes a few milliseconds on the next
/// use.
#[cfg(feature = "db")]
pub(super) const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How many times as long as a look, and the load after it, the pause before the next one is. So they
/// take at most about a tenth of a connection's time, however large the schema is.
#[cfg(feature = "db")]
const LOOK_PAUSE_FACTOR: u32 = 10;

/// The longest pause between two looks. The pause doubles with each one in a row that found a change or
/// failed, for databases whose schema changes all the time, or whose pooler spreads the connections
/// over servers that differ.
#[cfg(feature = "db")]
const LOOK_PAUSE_MAX: Duration = Duration::from_secs(5 * 60);

/// How often in a row a schema that a request had to do without is loaded again without another
/// request that needs it. The backoffs start at 5 seconds and double up to a minute, so the retries of
/// a database that doesn't answer cover about five minutes. One that refuses the connection is retried
/// for as long as a client uses it: that costs little, and it is usually about to start. After a rejected login the workspace waits 10
/// minutes each time. A database that stays down longer is tried again on the next request.
#[cfg(feature = "db")]
pub(super) const RETRIES_MAX: u32 = 8;

/// The catalogs of the database connections and their health, part of the core, see
/// [`super::state::WorkspaceState::step`]. Plain data: the shell loads the catalogs and holds the
/// pools, and steps what it learns back in.
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct Catalogs {
    /// The connections that a request used and that some settings use, by database.
    #[cfg(feature = "db")]
    connections: HashMap<ConnectionKey, Connection>,

    /// What the clients know of the schemas of the connections that some settings use. Kept while the
    /// connection is idle, so that they notice a change then too.
    #[cfg(feature = "db")]
    schemas: HashMap<ConnectionKey, Schema>,

    /// The version of the next change of a schema, unique across all of them.
    #[cfg(feature = "db")]
    next_version: u64,

    /// How long a connection or a catalog that failed isn't tried again.
    #[cfg(feature = "db")]
    backoff: BackoffDurations,

    /// The id of the next catalog load.
    #[cfg(feature = "db")]
    next_load: u64,

    /// The catalog that the WASM build sets from JSON. The database builds keep it, but read
    /// the catalogs of their connections.
    json: Option<Arc<Snapshot>>,
}

/// A load of a catalog, to match its result with the load that is in flight.
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LoadId(u64);

/// Whether requests had to do without a catalog since it was last available.
#[cfg(feature = "db")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Missed {
    #[default]
    No,
    /// One did. The catalog is loaded again, and then has a new version.
    Yes,
    /// One also got an early answer. Its client waits for the end of the load that it caused, also if
    /// that fails, see [`Catalogs::answer_early`].
    AnsweredEarly,
}

/// See [`Catalogs::schemas`].
#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
struct Schema {
    /// See [`crate::workspace::maintenance::SchemaVersion`].
    version: u64,
    /// Its first version.
    first: u64,
    missed: Missed,
    /// The retries since the last request that missed it, at most [`RETRIES_MAX`].
    retries: u32,
    /// Whether a retry is in flight.
    retrying: bool,
    /// Whether the last load failed.
    failed: bool,
    /// Whether the catalog was dropped as nobody used it. The database may have changed since, so the
    /// next one has a new version.
    expired: bool,
    /// Whether a client asked for a look whether the schema changed.
    look_wanted: bool,
    /// Whether a look is in flight.
    looking: bool,
    /// When the next look may start.
    next_look_at: Duration,
    /// The looks in a row that found a change or failed.
    looks_in_vain: u32,
}

/// A catalog with the state of the database that it is from.
#[cfg(feature = "db")]
#[derive(Clone, Debug)]
pub(super) struct LoadedCatalog {
    pub(super) snapshot: Arc<Snapshot>,
    /// `None` if the server doesn't tell it, or no client looks for changes.
    pub(super) mark: Option<CatalogMark>,
}

/// What a look at a database found, see [`Catalogs::end_look`].
#[cfg(feature = "db")]
pub(super) enum Looked {
    /// The schema is the same, with the mark for it now.
    Unchanged(CatalogMark),
    /// The schema may have changed, so it was loaded again.
    Reloaded {
        mark: Option<CatalogMark>,
        /// `None` if the schema turned out to be the same.
        replacement: Option<Arc<Snapshot>>,
    },
    Failed,
}

#[cfg(feature = "db")]
impl Looked {
    /// `reloaded` was loaded after a look that may have found a change of `previous`. O(n log n) in the
    /// objects, so not for under the lock.
    pub(super) fn reloaded(previous: &Snapshot, reloaded: LoadedCatalog) -> Self {
        let LoadedCatalog { snapshot, mark } = reloaded;
        let replacement = (!previous.has_same_schema(&snapshot)).then_some(snapshot);
        Self::Reloaded { mark, replacement }
    }
}

/// Why a catalog didn't load.
#[cfg(feature = "db")]
#[derive(Debug)]
pub(super) enum CatalogError {
    /// A query failed on a working connection, e.g. because a catalog table may not be read.
    /// Unlike a connection failure, it would fail the same way on the next request, so the
    /// catalog isn't loaded again with the same settings until its backoff ends.
    Query(DatabaseConnectionError),
    /// The connection failed, which [`super::state::Event::ConnectionResult`] backs off, or the
    /// load didn't run, e.g. because the runtime didn't start. The next request loads it again.
    Unavailable,
}

/// The catalog of a connection as a request sees it.
#[cfg(feature = "db")]
#[derive(Debug)]
pub(super) enum CatalogStatus {
    /// The connection failed recently and is backed off.
    Unavailable(DatabaseConnectionError),
    Loaded(Arc<Snapshot>),
    /// A request loads it, or none did yet.
    Loading,
    /// Its queries failed recently and are backed off.
    Failed(DatabaseConnectionError),
}

#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
struct Connection {
    health: Health,
    catalog: Catalog,
    /// When a request last used the connection, while the shell may hold its pools. They are
    /// dropped [`POOL_IDLE_TIMEOUT`] after it.
    used_at: Option<Duration>,
}

/// The connection failed, so that requests don't wait for its timeout again until the backoff
/// ends.
#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
enum Health {
    #[default]
    Healthy,
    Failing(Failure),
}

#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
enum Catalog {
    #[default]
    Absent,
    /// One request loads it; the others wait for it. `invalidated` if the schema may have
    /// changed since the load started: it then doesn't install what it loaded. `failed` is the
    /// failure before it, whose backoff a failure of this load continues.
    Loading {
        load: LoadId,
        invalidated: bool,
        failed: Option<Failure>,
    },
    Loaded {
        catalog: LoadedCatalog,
        used_at: Duration,
    },
    /// Its queries failed, see [`CatalogError::Query`].
    Failed(Failure),
}

#[cfg(feature = "db")]
#[cfg_attr(test, derive(Clone))]
struct Failure {
    error: DatabaseConnectionError,
    backoff: Backoff,
}

#[cfg(feature = "db")]
impl Failure {
    /// The backoff after another failure at `now`, following `previous` if it failed before.
    fn next_backoff(
        previous: Option<&Failure>,
        durations: BackoffDurations,
        now: Duration,
    ) -> Backoff {
        Backoff::after_failure(previous.map(|failure| &failure.backoff), durations, now)
    }
}

#[cfg(feature = "db")]
impl Schema {
    /// Makes every result with the schema so far outdated. Their requests ask again, so nothing is
    /// missed any more.
    fn change(&mut self, next_version: &mut u64) {
        *next_version += 1;
        self.version = *next_version;
        self.missed = Missed::No;
        self.expired = false;
        self.retries = 0;
    }
}

#[cfg(feature = "db")]
impl Connection {
    /// Whether it holds nothing worth keeping.
    fn is_empty(&self) -> bool {
        matches!(self.health, Health::Healthy)
            && matches!(self.catalog, Catalog::Absent)
            && self.used_at.is_none()
    }

    /// Whether `load` is the load of its catalog in flight.
    fn is_loading(&self, load: LoadId) -> bool {
        matches!(self.catalog, Catalog::Loading { load: in_flight, .. } if in_flight == load)
    }

    /// Drops the catalog. A load in flight doesn't install what it loads.
    fn invalidate(&mut self) {
        match &mut self.catalog {
            Catalog::Loading { invalidated, .. } => *invalidated = true,
            catalog => *catalog = Catalog::Absent,
        }
    }

    /// The earliest time at which [`Catalogs::expire`] drops something of it.
    fn next_deadline(&self) -> Option<Duration> {
        let catalog = match &self.catalog {
            Catalog::Loaded { used_at, .. } => Some(used_at.saturating_add(CATALOG_IDLE_TIMEOUT)),
            _ => None,
        };
        let pools = self
            .used_at
            .map(|used_at| used_at.saturating_add(POOL_IDLE_TIMEOUT));
        catalog.into_iter().chain(pools).min()
    }
}

impl Catalogs {
    #[cfg(feature = "db")]
    pub(super) fn new(backoff: BackoffDurations) -> Self {
        Self {
            backoff,
            ..Self::default()
        }
    }

    /// The catalog set from JSON.
    pub(super) fn json(&self) -> Option<Arc<Snapshot>> {
        self.json.clone()
    }

    pub(super) fn set_json(&mut self, json: Option<Arc<Snapshot>>) {
        self.json = json;
    }

    /// Drops the catalogs of `scope`. A load in flight finishes, but doesn't install what it
    /// loaded. The user asked for it, so it also ends the backoffs: the next request connects.
    pub(super) fn invalidate(&mut self, scope: SnapshotScope) {
        // DB completions take precedence when a connection is available, so clearing the JSON
        // schema with the others keeps the behavior consistent. Without a database there are no
        // others to clear.
        if scope == SnapshotScope::All || cfg!(not(feature = "db")) {
            self.json = None;
        }
        #[cfg(feature = "db")]
        for schema in self.schemas.values_mut() {
            schema.change(&mut self.next_version);
            schema.failed = false;
        }
        #[cfg(feature = "db")]
        for connection in self.connections.values_mut() {
            connection.health = Health::Healthy;
            connection.invalidate();
        }
        #[cfg(feature = "db")]
        self.connections
            .retain(|_, connection| !connection.is_empty());
    }

    /// A request at `now` uses the connection of `key`, and its catalog if `catalog`. Unless the connection is backed off, that's a use that keeps its
    /// pools, and a catalog that isn't loaded and isn't backed off starts loading:
    /// [`Effect::LoadCatalog`]. A catalog that loads already isn't loaded again; the request
    /// waits for that load.
    #[cfg(feature = "db")]
    pub(super) fn connect(
        &mut self,
        now: Duration,
        key: ConnectionKey,
        catalog: bool,
        effects: &mut Vec<Effect>,
    ) {
        let connection = self.connections.entry(key.clone()).or_default();
        if let Health::Failing(failure) = &connection.health
            && failure.backoff.is_active(now)
        {
            tracing::debug!(
                "Skipping database connection retry during backoff until {:?} after the start: {}",
                failure.backoff.next_retry_at(),
                failure.error.message
            );
            return;
        }
        connection.used_at = Some(connection.used_at.map_or(now, |used_at| used_at.max(now)));
        if !catalog {
            return;
        }

        let failed = match std::mem::take(&mut connection.catalog) {
            Catalog::Loaded { catalog, used_at } => {
                // A request that came in earlier may use it after a later one.
                connection.catalog = Catalog::Loaded {
                    catalog,
                    used_at: used_at.max(now),
                };
                return;
            }
            loading @ Catalog::Loading { .. } => {
                connection.catalog = loading;
                return;
            }
            Catalog::Failed(failure) if failure.backoff.is_active(now) => {
                tracing::debug!(
                    "Skipping the schema snapshot during backoff until {:?} after the start: {}",
                    failure.backoff.next_retry_at(),
                    failure.error.message
                );
                connection.catalog = Catalog::Failed(failure);
                return;
            }
            Catalog::Failed(failure) => Some(failure),
            Catalog::Absent => None,
        };

        let load = LoadId(self.next_load);
        self.next_load += 1;
        connection.catalog = Catalog::Loading {
            load,
            invalidated: false,
            failed,
        };
        effects.push(Effect::LoadCatalog { key, load });
    }

    /// The catalog load `load` of `key` returned `result` at `now`. Only the load in flight
    /// installs its result, and only if the schema didn't change since it started: a load of a
    /// connection that was dropped meanwhile, or that a [`Self::schema_may_have_changed`] or
    /// [`Self::invalidate`] overtook, leaves the catalog absent, so that the next request loads it
    /// again. Their queries may have read the catalog from before the change.
    #[cfg(feature = "db")]
    pub(super) fn loaded(
        &mut self,
        now: Duration,
        key: &ConnectionKey,
        load: LoadId,
        result: Result<LoadedCatalog, CatalogError>,
    ) {
        let Some(connection) = self
            .connections
            .get_mut(key)
            .filter(|connection| connection.is_loading(load))
        else {
            return;
        };
        let Catalog::Loading {
            invalidated,
            failed,
            ..
        } = std::mem::take(&mut connection.catalog)
        else {
            return;
        };

        let is_installed = !invalidated && result.is_ok();
        connection.catalog = match result {
            _ if invalidated => Catalog::Absent,
            Ok(catalog) => Catalog::Loaded {
                catalog,
                used_at: now,
            },
            Err(CatalogError::Query(error)) => {
                let backoff = Failure::next_backoff(failed.as_ref(), self.backoff, now);
                tracing::warn!(
                    "Failed to load the schema snapshot. Retrying after {:?}: {}",
                    backoff.delay(),
                    error.message
                );
                Catalog::Failed(Failure { error, backoff })
            }
            // The previous failure stays, so that a failure after it continues its backoff.
            Err(CatalogError::Unavailable) => match failed {
                Some(failure) => Catalog::Failed(failure),
                None => Catalog::Absent,
            },
        };
        if connection.is_empty() {
            self.connections.remove(key);
        }
        if invalidated {
            return;
        }
        if is_installed {
            // The first request may be one that knows no version, like a completion.
            self.schema_version(key);
        }
        if let Some(schema) = self.schemas.get_mut(key) {
            let is_outdated = match schema.missed {
                Missed::No => is_installed && schema.expired,
                Missed::Yes => is_installed,
                // An early answer left out what a complete one has also without the database.
                Missed::AnsweredEarly => true,
            };
            if is_outdated {
                schema.change(&mut self.next_version);
            }
            schema.failed = !is_installed;
        }
    }

    /// A client asks for the catalog of `key` and doesn't wait for it. Whether it answers without: the
    /// catalog is then loaded at once, as a retry that is due, and the schema has a new version when
    /// that ends. Not after a load that failed. Otherwise each failure could cause the next load.
    #[cfg(feature = "db")]
    pub(super) fn answer_early(&mut self, key: &ConnectionKey) -> bool {
        self.schema_version(key);
        let Some(schema) = self.schemas.get_mut(key).filter(|schema| !schema.failed) else {
            return false;
        };
        schema.missed = Missed::AnsweredEarly;
        schema.retries = 0;
        true
    }

    /// The load that an early answer asked for didn't bring the catalog of `key`: the clients ask
    /// again, and then get complete answers without it.
    #[cfg(feature = "db")]
    pub(super) fn end_early_answer(&mut self, key: &ConnectionKey) {
        if self.is_answered_early(key)
            && let Some(schema) = self.schemas.get_mut(key)
        {
            schema.change(&mut self.next_version);
            schema.failed = true;
        }
    }

    /// Whether a client got an early answer without the catalog of `key`.
    #[cfg(feature = "db")]
    pub(super) fn is_answered_early(&self, key: &ConnectionKey) -> bool {
        self.schemas
            .get(key)
            .is_some_and(|schema| schema.missed == Missed::AnsweredEarly)
    }

    /// The version of the schema of `key`, which gets one if it has none.
    #[cfg(feature = "db")]
    pub(super) fn schema_version(&mut self, key: &ConnectionKey) -> u64 {
        if let Some(schema) = self.schemas.get(key) {
            return schema.version;
        }
        let mut schema = Schema::default();
        schema.change(&mut self.next_version);
        schema.first = schema.version;
        let version = schema.version;
        self.schemas.insert(key.clone(), schema);
        version
    }

    /// Whether the schema of `key` still has its first version.
    #[cfg(feature = "db")]
    pub(super) fn is_first_version(&self, key: &ConnectionKey) -> bool {
        self.schemas
            .get(key)
            .is_none_or(|schema| schema.version == schema.first)
    }

    /// Whether the last load of the catalog of `key` failed.
    #[cfg(feature = "db")]
    pub(super) fn is_failed(&self, key: &ConnectionKey) -> bool {
        self.schemas.get(key).is_some_and(|schema| schema.failed)
    }

    /// A request answered without the catalog of `key`. If it was loaded since the request asked for
    /// it, the answer is outdated already.
    #[cfg(feature = "db")]
    pub(super) fn missed(&mut self, key: &ConnectionKey) {
        self.schema_version(key);
        let is_loaded = self.loaded_catalog(key).is_some();
        if let Some(schema) = self.schemas.get_mut(key) {
            if schema.missed == Missed::No {
                schema.missed = Missed::Yes;
            }
            schema.retries = 0;
            if is_loaded {
                schema.change(&mut self.next_version);
            }
        }
    }

    /// Lets the catalog of `key` be retried again if a request missed it, and asks for a look whether
    /// it changed. Returns whether that wasn't asked for already, so that a client has to poll.
    #[cfg(feature = "db")]
    pub(super) fn recheck(&mut self, key: &ConnectionKey) -> bool {
        let Some(schema) = self.schemas.get_mut(key) else {
            return false;
        };
        let has_retried = std::mem::take(&mut schema.retries) > 0;
        // Without a mark there is nothing to compare with until the catalog is dropped.
        let has_no_mark = self.connections.get(key).is_some_and(|connection| {
            matches!(&connection.catalog, Catalog::Loaded { catalog, .. } if catalog.mark.is_none())
        });
        if has_no_mark {
            schema.look_wanted = false;
            return has_retried;
        }
        !std::mem::replace(&mut schema.look_wanted, true) || has_retried
    }

    /// When the next look at the database of `key` starts, `now` if at once. Not while its connection is
    /// backed off. `None` if no client asked for one, one is in flight, or there is nothing to compare
    /// with.
    #[cfg(feature = "db")]
    pub(super) fn next_look(&self, key: &ConnectionKey, now: Duration) -> Option<Duration> {
        let schema = self.schemas.get(key)?;
        let Catalog::Loaded { catalog, .. } = &self.connections.get(key)?.catalog else {
            return None;
        };
        let is_due = schema.look_wanted && !schema.looking && catalog.mark.is_some();
        let backed_off_until = self.retry_at(key, now).unwrap_or(now);
        is_due.then(|| schema.next_look_at.max(backed_off_until))
    }

    /// A look at the database of `key` starts. Returns the loaded catalog and the state it is from.
    #[cfg(feature = "db")]
    pub(super) fn start_look(
        &mut self,
        key: &ConnectionKey,
    ) -> Option<(Arc<Snapshot>, CatalogMark)> {
        let schema = self.schemas.get_mut(key)?;
        let Catalog::Loaded { catalog, .. } = &self.connections.get(key)?.catalog else {
            return None;
        };
        let LoadedCatalog { snapshot, mark } = catalog.clone();
        let mark = mark?;
        schema.looking = true;
        schema.look_wanted = false;
        Some((snapshot, mark))
    }

    /// The look at the database of `key` that started with `catalog` ended at `now` after `took`. What it
    /// found is kept unless `catalog` was dropped or loaded again meanwhile. Only a replacement makes
    /// results outdated.
    #[cfg(feature = "db")]
    pub(super) fn end_look(
        &mut self,
        now: Duration,
        key: &ConnectionKey,
        catalog: &Arc<Snapshot>,
        looked: Looked,
        took: Duration,
    ) {
        let Some(schema) = self.schemas.get_mut(key) else {
            return;
        };
        schema.looking = false;
        schema.looks_in_vain = match &looked {
            Looked::Unchanged(_) => 0,
            Looked::Reloaded { .. } | Looked::Failed => schema.looks_in_vain.saturating_add(1),
        };
        let doublings = schema.looks_in_vain.saturating_sub(1);
        let pause = took
            .saturating_mul(LOOK_PAUSE_FACTOR)
            .max(self.backoff.look)
            .saturating_mul(1u32.checked_shl(doublings).unwrap_or(u32::MAX))
            .min(LOOK_PAUSE_MAX);
        schema.next_look_at = now.saturating_add(pause);
        let (mark, replacement) = match looked {
            Looked::Unchanged(mark) => (Some(mark), None),
            Looked::Reloaded { mark, replacement } => (mark, replacement),
            Looked::Failed => {
                // The change that the user made may be one that nobody saw yet.
                schema.look_wanted = true;
                return;
            }
        };
        if let Some(connection) = self.connections.get_mut(key)
            && let Catalog::Loaded {
                catalog: loaded, ..
            } = &mut connection.catalog
            && Arc::ptr_eq(&loaded.snapshot, catalog)
        {
            loaded.mark = mark;
            if let Some(replacement) = replacement {
                loaded.snapshot = replacement;
                schema.change(&mut self.next_version);
                schema.failed = false;
            }
        }
    }

    /// A look at the database of `key` ended without a result, as its thread didn't run it or panicked.
    #[cfg(feature = "db")]
    pub(super) fn abort_look(&mut self, key: &ConnectionKey) {
        if let Some(schema) = self.schemas.get_mut(key).filter(|schema| schema.looking) {
            schema.looking = false;
            schema.look_wanted = true;
        }
    }

    /// When the catalog of `key` is loaded again without a request that needs it, `now` if at once.
    /// `None` if it loads, its retries ended, or nobody needs it: no request missed it, and no client
    /// asked whether it changed since it was dropped.
    #[cfg(feature = "db")]
    pub(super) fn next_retry(&self, key: &ConnectionKey, now: Duration) -> Option<Duration> {
        let schema = self.schemas.get(key)?;
        let is_loading = self
            .connections
            .get(key)
            .is_some_and(|connection| matches!(connection.catalog, Catalog::Loading { .. }));
        let has_retries = schema.retries < RETRIES_MAX || self.is_refused(key);
        let is_needed = schema.missed != Missed::No || (schema.expired && schema.look_wanted);
        let is_due = is_needed && !schema.retrying && has_retries;
        (is_due && !is_loading).then(|| self.retry_at(key, now).unwrap_or(now))
    }

    /// Whether the last attempt to connect to the database of `key` was refused.
    #[cfg(feature = "db")]
    fn is_refused(&self, key: &ConnectionKey) -> bool {
        self.connections.get(key).is_some_and(
            |connection| matches!(&connection.health, Health::Failing(failure) if failure.error.refused),
        )
    }

    /// A retry of the catalog of `key` starts, or ends. One after a refusal doesn't count.
    #[cfg(feature = "db")]
    pub(super) fn set_retrying(&mut self, key: &ConnectionKey, retrying: bool) {
        let is_counted = retrying && !self.is_refused(key);
        if let Some(schema) = self.schemas.get_mut(key) {
            schema.retrying = retrying;
            schema.retries = schema.retries.saturating_add(u32::from(is_counted));
        }
    }

    /// Whether a schema change or an invalidation overtook the load `load` of `key` in flight, so that
    /// [`Self::loaded`] won't install its result.
    #[cfg(feature = "db")]
    pub(super) fn is_overtaken(&self, key: &ConnectionKey, load: LoadId) -> bool {
        self.connections.get(key).is_some_and(|connection| {
            connection.is_loading(load)
                && matches!(connection.catalog, Catalog::Loading { invalidated, .. } if invalidated)
        })
    }

    /// An operation on the connection of `key` returned `result` at `now`: a connection failure holds back the next connection attempt, a success
    /// ends that. A query that fails, e.g. on a division by zero, says nothing about the
    /// connection.
    ///
    /// A rejected login also drops the pools, which keep the password they were created with: the
    /// next attempt reads the password file again. What still runs on them ends without changing
    /// the health, so it neither ends nor shortens the wait.
    ///
    /// The pools of a connection that is no longer kept, because no settings use it or it was
    /// idle, may have been created again by a request that used it meanwhile: they are dropped.
    #[cfg(feature = "db")]
    pub(super) fn connection_result(
        &mut self,
        now: Duration,
        key: ConnectionKey,
        result: Result<(), DatabaseConnectionError>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(connection) = self
            .connections
            .get_mut(&key)
            .filter(|connection| connection.used_at.is_some())
        else {
            effects.push(Effect::DropConnection { key });
            return;
        };
        match result {
            Ok(()) => connection.health = Health::Healthy,
            Err(error) if error.connection_failure => {
                let previous = match &connection.health {
                    Health::Failing(failure) => Some(failure),
                    Health::Healthy => None,
                };
                let backoff = if error.is_rejected_login() {
                    connection.used_at = None;
                    effects.push(Effect::ForgetPools { key });
                    Backoff::after_rejected_login(now)
                } else if error.refused {
                    let previous = previous.map(|failure| &failure.backoff);
                    Backoff::after_refusal(previous, self.backoff, now)
                } else {
                    Failure::next_backoff(previous, self.backoff, now)
                };
                if error.refused && previous.is_some_and(|failure| failure.error.refused) {
                    // Every 2 seconds for as long as the database is down.
                    tracing::trace!("Database connection refused again.");
                } else if previous.is_some() {
                    tracing::debug!(
                        "Database connection failed again. Retrying after {:?}: {}",
                        backoff.delay(),
                        error.message
                    );
                } else {
                    tracing::warn!(
                        "Database connection failed. Skipping database-backed features for {:?}: {}",
                        backoff.delay(),
                        error.message
                    );
                }
                connection.health = Health::Failing(Failure { error, backoff });
            }
            Err(_) => {}
        }
    }

    /// A statement on the connection of `key` may have changed its schema, e.g. created a table:
    /// its catalog is loaded again on the next use, so that diagnostics, completions and hover
    /// see it. So are those of the connections to the same database with other settings.
    ///
    /// Cost: O(connections), a handful.
    #[cfg(feature = "db")]
    pub(super) fn schema_may_have_changed(&mut self, key: &ConnectionKey) {
        for (other, schema) in &mut self.schemas {
            if key.may_share_database(other) {
                schema.change(&mut self.next_version);
            }
        }
        self.connections.retain(|other, connection| {
            if key.may_share_database(other) {
                connection.invalidate();
            }
            !connection.is_empty()
        });
    }

    /// Drops the pools of the connections that weren't used for [`POOL_IDLE_TIMEOUT`] at `now`,
    /// and the catalogs that weren't used for [`CATALOG_IDLE_TIMEOUT`]. They are created and
    /// loaded again on the next use.
    #[cfg(feature = "db")]
    pub(super) fn expire(&mut self, now: Duration, effects: &mut Vec<Effect>) {
        self.connections.retain(|key, connection| {
            if let Catalog::Loaded { used_at, .. } = connection.catalog
                && now >= used_at.saturating_add(CATALOG_IDLE_TIMEOUT)
            {
                tracing::debug!(
                    "Dropping the snapshot of {}:{}/{}, unused for {:?}",
                    key.host,
                    key.port,
                    key.database,
                    now.saturating_sub(used_at)
                );
                connection.catalog = Catalog::Absent;
                if let Some(schema) = self.schemas.get_mut(key) {
                    schema.expired = true;
                    // The look in flight can't install what it finds any more.
                    schema.look_wanted |= schema.looking;
                }
            }
            if let Some(used_at) = connection.used_at
                && now >= used_at.saturating_add(POOL_IDLE_TIMEOUT)
            {
                tracing::debug!(
                    "Closing the pool of {}:{}/{}, unused for {:?}",
                    key.host,
                    key.port,
                    key.database,
                    now.saturating_sub(used_at)
                );
                connection.used_at = None;
                // The failure was with the closed pools; the next ones may load it.
                if matches!(connection.catalog, Catalog::Failed(_)) {
                    connection.catalog = Catalog::Absent;
                }
                effects.push(Effect::DropConnection { key: key.clone() });
            }
            !connection.is_empty()
        });
    }

    /// The earliest time at which [`Self::expire`] drops something.
    ///
    /// Cost: O(connections), a handful.
    #[cfg(feature = "db")]
    pub(super) fn next_deadline(&self) -> Option<Duration> {
        self.connections
            .values()
            .filter_map(Connection::next_deadline)
            .min()
    }

    /// Drops the pools, the health and the catalogs of the connections for which `is_used` is
    /// false, e.g. because no configuration points at them any more. A load in flight for one
    /// of them doesn't install what it loads, and is kept until it returns, so that a request
    /// with the settings from before doesn't start a second one meanwhile.
    #[cfg(feature = "db")]
    pub(super) fn retain(
        &mut self,
        is_used: impl Fn(&ConnectionKey) -> bool,
        effects: &mut Vec<Effect>,
    ) {
        self.schemas.retain(|key, _| is_used(key));
        self.connections.retain(|key, connection| {
            if is_used(key) {
                return true;
            }
            if connection.used_at.take().is_some() {
                tracing::debug!(
                    "Dropping the connection to {}:{}/{}, which no configuration uses",
                    key.host,
                    key.port,
                    key.database
                );
                effects.push(Effect::DropConnection { key: key.clone() });
            }
            connection.health = Health::Healthy;
            connection.invalidate();
            !connection.is_empty()
        });
    }

    /// The catalog of `key` for a request at `now`, after it stepped
    /// [`super::state::Event::Connect`].
    #[cfg(feature = "db")]
    pub(super) fn status(&self, key: &ConnectionKey, now: Duration) -> CatalogStatus {
        let Some(connection) = self.connections.get(key) else {
            return CatalogStatus::Loading;
        };
        if let Health::Failing(failure) = &connection.health
            && failure.backoff.is_active(now)
        {
            return CatalogStatus::Unavailable(failure.error.clone());
        }
        match &connection.catalog {
            Catalog::Loaded { catalog, .. } => CatalogStatus::Loaded(Arc::clone(&catalog.snapshot)),
            Catalog::Failed(failure) if failure.backoff.is_active(now) => {
                CatalogStatus::Failed(failure.error.clone())
            }
            Catalog::Absent | Catalog::Loading { .. } | Catalog::Failed(_) => {
                CatalogStatus::Loading
            }
        }
    }

    /// The catalog of `key` if it is loaded, also while its connection is backed off.
    #[cfg(feature = "db")]
    pub(super) fn loaded_catalog(&self, key: &ConnectionKey) -> Option<Arc<Snapshot>> {
        match &self.connections.get(key)?.catalog {
            Catalog::Loaded { catalog, .. } => Some(Arc::clone(&catalog.snapshot)),
            _ => None,
        }
    }

    /// When a request at `now` may use the connection of `key` again, if its connection or its
    /// catalog's queries failed and are backed off: the later of the two backoffs.
    #[cfg(feature = "db")]
    pub(super) fn retry_at(&self, key: &ConnectionKey, now: Duration) -> Option<Duration> {
        let connection = self.connections.get(key)?;
        let health = match &connection.health {
            Health::Failing(failure) => Some(failure),
            Health::Healthy => None,
        };
        let catalog = match &connection.catalog {
            Catalog::Failed(failure) => Some(failure),
            _ => None,
        };
        health
            .into_iter()
            .chain(catalog)
            .filter(|failure| failure.backoff.is_active(now))
            .map(|failure| failure.backoff.next_retry_at())
            .max()
    }

    /// The number of connections that are kept.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// The connections that are kept, with their loaded catalog if they have one.
    #[cfg(all(any(test, feature = "testing"), feature = "db"))]
    pub(super) fn connections(
        &self,
    ) -> impl Iterator<Item = (&ConnectionKey, Option<&Arc<Snapshot>>)> {
        self.connections.iter().map(|(key, connection)| {
            let catalog = match &connection.catalog {
                Catalog::Loaded { catalog, .. } => Some(&catalog.snapshot),
                _ => None,
            };
            (key, catalog)
        })
    }

    /// The load of the catalog of `key` in flight.
    #[cfg(all(any(test, feature = "testing"), feature = "db"))]
    pub(super) fn loading(&self, key: &ConnectionKey) -> Option<LoadId> {
        match self.connections.get(key)?.catalog {
            Catalog::Loading { load, .. } => Some(load),
            _ => None,
        }
    }

    /// Hashes what decides the next steps into `state`, for the explorer of the core. A load is
    /// hashed as its index in `loads`, the loads in flight, since the core only compares loads
    /// for equality. A loaded catalog is hashed without its identity, which the explorer tracks.
    #[cfg(all(test, feature = "db"))]
    pub(super) fn fingerprint(&self, state: &mut impl std::hash::Hasher, loads: &[LoadId]) {
        use std::hash::{Hash, Hasher};

        let failure =
            |failure: &Failure| (failure.backoff.delay(), failure.backoff.next_retry_at());
        // The order of a map's entries differs between equal maps.
        let mut connections: Vec<u64> = self
            .connections
            .iter()
            .map(|(key, connection)| {
                let mut hasher = rustc_hash::FxHasher::default();
                (key, connection.used_at).hash(&mut hasher);
                match &connection.health {
                    Health::Healthy => None,
                    Health::Failing(failed) => Some(failure(failed)),
                }
                .hash(&mut hasher);
                std::mem::discriminant(&connection.catalog).hash(&mut hasher);
                match &connection.catalog {
                    Catalog::Absent => {}
                    Catalog::Loading {
                        load,
                        invalidated,
                        failed,
                    } => {
                        let load = loads.iter().position(|live| live == load);
                        (load, invalidated).hash(&mut hasher);
                        failed.as_ref().map(failure).hash(&mut hasher);
                    }
                    Catalog::Loaded { used_at, .. } => used_at.hash(&mut hasher),
                    Catalog::Failed(failed) => failure(failed).hash(&mut hasher),
                }
                hasher.finish()
            })
            .collect();
        connections.sort_unstable();
        connections.hash(state);
    }
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use std::{path::PathBuf, sync::Arc, time::Duration};

    use pgls_catalog::Snapshot;
    use pgls_configuration::{PartialConfiguration, database::PartialDatabaseConfiguration};

    use super::super::{
        backoff::{BackoffDurations, REJECTED_LOGIN_RETRY},
        connection_key::ConnectionKey,
        state::{Effect, Event, WorkspaceState},
    };
    use super::{
        CATALOG_IDLE_TIMEOUT, CatalogError, CatalogStatus, LoadId, LoadedCatalog, POOL_IDLE_TIMEOUT,
    };
    use crate::{
        diagnostics::DatabaseConnectionError,
        settings::{DatabaseSettings, SchemaFiles},
        workspace::{ProjectKey, SnapshotScope, UpdateSettingsParams},
    };

    const START: Duration = Duration::ZERO;

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn millis(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn key() -> ConnectionKey {
        ConnectionKey::from(&DatabaseSettings::from(Core::database()))
    }

    /// The connection to the same database with another password.
    fn other_key() -> ConnectionKey {
        ConnectionKey::from(&DatabaseSettings::from(Core::other_database()))
    }

    fn empty() -> LoadedCatalog {
        LoadedCatalog {
            snapshot: Arc::new(Snapshot::default()),
            mark: None,
        }
    }

    fn query_failed() -> CatalogError {
        CatalogError::Query(DatabaseConnectionError {
            message: "permission denied for table pg_proc".to_string(),
            code: Some("42501".to_string()),
            connection_failure: false,
            refused: false,
        })
    }

    fn connection_failed() -> DatabaseConnectionError {
        DatabaseConnectionError {
            message: "database \"postgres\" does not exist".to_string(),
            code: Some("3D000".to_string()),
            connection_failure: true,
            refused: false,
        }
    }

    fn login_rejected(code: &str) -> DatabaseConnectionError {
        DatabaseConnectionError {
            message: "password authentication failed".to_string(),
            code: Some(code.to_string()),
            connection_failure: true,
            refused: false,
        }
    }

    /// The core, stepped at explicit times for the connection of [`key`], which the settings of
    /// its project use.
    struct Core {
        state: WorkspaceState,
        project_key: ProjectKey,
    }

    impl Core {
        fn new() -> Self {
            let mut state = WorkspaceState::with_backoff(BackoffDurations::default());
            let project_key = state.use_database(&DatabaseSettings::from(Self::database()));
            Self { state, project_key }
        }

        /// The configuration of the database of [`key`].
        fn database() -> PartialDatabaseConfiguration {
            PartialDatabaseConfiguration {
                host: Some("127.0.0.1".to_string()),
                ..Default::default()
            }
        }

        /// The configuration of the database of [`other_key`].
        fn other_database() -> PartialDatabaseConfiguration {
            PartialDatabaseConfiguration {
                password: Some("changed".to_string()),
                ..Self::database()
            }
        }

        /// The settings of the project change to those of `database`.
        fn configure(&mut self, database: Option<PartialDatabaseConfiguration>) -> Vec<Effect> {
            self.configure_project(self.project_key, database)
        }

        fn configure_project(
            &mut self,
            project_key: ProjectKey,
            database: Option<PartialDatabaseConfiguration>,
        ) -> Vec<Effect> {
            let mut effects = Vec::new();
            let params = UpdateSettingsParams {
                project_key,
                configuration: PartialConfiguration {
                    db: database,
                    ..Default::default()
                },
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            };
            let updated =
                (self.state).update_settings(params, &SchemaFiles::default(), &mut effects);
            assert!(updated.is_ok(), "valid settings: {:?}", updated.err());
            effects
        }

        fn step(&mut self, now: Duration, event: Event) -> Vec<Effect> {
            let mut effects = Vec::new();
            self.state.step(now, event, &mut effects);
            effects
        }

        /// A request at `now` that needs the catalog of [`key`]. Returns the load it starts.
        fn connect(&mut self, now: Duration) -> Option<LoadId> {
            self.connect_to(now, key())
        }

        fn connect_to(&mut self, now: Duration, key: ConnectionKey) -> Option<LoadId> {
            let connect = Event::Connect {
                key: key.clone(),
                catalog: true,
            };
            let effects = self.step(now, connect);
            match effects.as_slice() {
                [] => None,
                [Effect::LoadCatalog { key: loaded, load }] if *loaded == key => Some(*load),
                effects => panic!("unexpected effects {effects:?}"),
            }
        }

        fn loaded(
            &mut self,
            now: Duration,
            load: LoadId,
            result: Result<LoadedCatalog, CatalogError>,
        ) {
            let loaded = Event::CatalogLoaded {
                key: key(),
                load,
                result,
            };
            assert_eq!(self.step(now, loaded), []);
        }

        fn connection_result(
            &mut self,
            now: Duration,
            result: Result<(), DatabaseConnectionError>,
        ) -> Vec<Effect> {
            let event = Event::ConnectionResult { key: key(), result };
            self.step(now, event)
        }

        fn status(&self, now: Duration) -> CatalogStatus {
            self.state.catalog(&key(), now)
        }

        fn catalog(&self, now: Duration) -> Option<Arc<Snapshot>> {
            match self.status(now) {
                CatalogStatus::Loaded(catalog) => Some(catalog),
                _ => None,
            }
        }
    }

    /// The requests that need a catalog while it loads wait for that load instead of starting
    /// their own, and the ones after it get what it loaded.
    #[test]
    fn concurrent_requests_load_a_catalog_once() {
        let mut core = Core::new();
        let load = core.connect(START).expect("a load");
        assert_eq!(core.connect(START), None);
        assert!(matches!(core.status(START), CatalogStatus::Loading));

        let catalog = Arc::new(Snapshot::default());
        core.loaded(
            secs(1),
            load,
            Ok(LoadedCatalog {
                snapshot: Arc::clone(&catalog),
                mark: None,
            }),
        );
        assert_eq!(core.connect(secs(2)), None);
        assert!(
            core.catalog(secs(2))
                .is_some_and(|got| Arc::ptr_eq(&got, &catalog))
        );
        // The result of a load that isn't in flight is ignored.
        core.loaded(secs(3), load, Ok(empty()));
        assert!(
            core.catalog(secs(3))
                .is_some_and(|got| Arc::ptr_eq(&got, &catalog))
        );
    }

    /// A catalog whose queries fail on a working connection isn't loaded again until its backoff,
    /// from when the queries returned, ends; each failure in a row doubles it. Other settings,
    /// which may fix it, load it right away.
    #[test]
    fn failing_catalog_queries_are_backed_off_from_the_failure() {
        let mut core = Core::new();
        let load = core.connect(START).expect("a load");
        let failed_at = secs(20);
        core.loaded(failed_at, load, Err(query_failed()));

        // A request that came in before the failure returned doesn't load it either.
        for now in [START, failed_at, failed_at + millis(4999)] {
            assert_eq!(core.connect(now), None, "{now:?}");
            assert!(
                matches!(core.status(now), CatalogStatus::Failed(_)),
                "{now:?}"
            );
        }
        let retry_at = failed_at + secs(5);
        let load = core.connect(retry_at).expect("a retry");
        core.loaded(retry_at, load, Err(query_failed()));
        assert_eq!(core.connect(retry_at + millis(9999)), None);
        let load = core
            .connect(retry_at + secs(10))
            .expect("a retry after twice the delay");

        // A connection failure of the retry keeps the backoff that the next failure continues.
        core.loaded(retry_at + secs(10), load, Err(CatalogError::Unavailable));
        let load = core.connect(retry_at + secs(10)).expect("a retry");
        core.loaded(retry_at + secs(10), load, Err(query_failed()));
        assert_eq!(core.connect(retry_at + millis(29_999)), None);

        assert!(
            core.connect_to(retry_at + secs(10), other_key()).is_some(),
            "other settings load right away"
        );
    }

    /// A connection that failed isn't used until its backoff, from when it failed, ends; each
    /// failure in a row doubles it. A success ends it, and so do other settings. A query that
    /// fails says nothing about the connection.
    #[test]
    fn failed_connections_are_backed_off_from_the_failure() {
        let mut core = Core::new();
        assert!(core.connect(START).is_some());
        let unavailable = |core: &Core, now| {
            matches!(
                core.status(now),
                CatalogStatus::Unavailable(error) if error.connection_failure
            )
        };

        let failed_at = secs(10);
        core.connection_result(failed_at, Err(connection_failed()));
        assert!(unavailable(&core, failed_at));
        assert!(unavailable(&core, failed_at + millis(4999)));
        assert!(!unavailable(&core, failed_at + secs(5)));

        let failed_again_at = failed_at + secs(5);
        core.connection_result(failed_again_at, Err(connection_failed()));
        assert!(unavailable(&core, failed_again_at + millis(9999)));
        assert!(!unavailable(&core, failed_again_at + secs(10)));

        core.connection_result(failed_again_at, Ok(()));
        assert!(!unavailable(&core, failed_again_at));

        let query_failed = DatabaseConnectionError {
            connection_failure: false,
            refused: false,
            ..connection_failed()
        };
        core.connection_result(failed_again_at, Err(query_failed));
        assert!(!unavailable(&core, failed_again_at));

        // During the backoff, a request neither loads the catalog nor counts as a use.
        core.connection_result(failed_again_at, Err(connection_failed()));
        let in_flight = Event::CatalogLoaded {
            key: key(),
            load: LoadId(0),
            result: Err(CatalogError::Unavailable),
        };
        core.step(failed_again_at, in_flight);
        assert_eq!(core.connect(failed_again_at + secs(1)), None);
        assert_eq!(core.state.next_deadline(), Some(START + POOL_IDLE_TIMEOUT));

        // Changed settings connect right away.
        assert!(core.connect_to(failed_again_at, other_key()).is_some());
    }

    /// A rejected login isn't tried again for [`REJECTED_LOGIN_RETRY`], each time, and its pools
    /// are dropped with their password. What still ran on them doesn't change that. Changed
    /// settings and an invalidation, the explicit retry, connect right away.
    #[test]
    fn rejected_logins_wait_for_a_correction() {
        for code in ["28P01", "28000"] {
            let mut core = Core::new();
            let rejected = |core: &mut Core, now, load| {
                core.loaded(now, load, Err(CatalogError::Unavailable));
                assert_eq!(
                    core.connection_result(now, Err(login_rejected(code))),
                    [Effect::ForgetPools { key: key() }]
                );
            };

            let load = core.connect(START).expect("a load");
            rejected(&mut core, START, load);
            core.connection_result(secs(1), Err(connection_failed()));
            core.connection_result(secs(1), Ok(()));
            let retry_at = START + REJECTED_LOGIN_RETRY;
            assert_eq!(core.connect(retry_at - millis(1)), None);
            assert!(matches!(
                core.status(retry_at - millis(1)),
                CatalogStatus::Unavailable(error) if error.code.as_deref() == Some(code)
            ));

            let load = core.connect(retry_at).expect("a retry");
            rejected(&mut core, retry_at, load);
            let now = retry_at + REJECTED_LOGIN_RETRY - millis(1);
            assert_eq!(core.connect(now), None);

            let mut changed = Core {
                state: core.state.clone(),
                project_key: core.project_key,
            };
            assert!(changed.connect_to(now, other_key()).is_some());

            let scope = SnapshotScope::All;
            assert_eq!(core.step(now, Event::InvalidateCatalog { scope }), []);
            assert!(core.connect(now).is_some());
        }
    }

    /// The explicit retry also ends the backoff of a database that is down.
    #[test]
    fn an_invalidation_ends_the_backoff_of_a_failed_connection() {
        let mut core = Core::new();
        let load = core.connect(START).expect("a load");
        core.loaded(START, load, Err(CatalogError::Unavailable));
        core.connection_result(START, Err(connection_failed()));
        assert_eq!(core.connect(secs(1)), None);

        let scope = SnapshotScope::All;
        core.step(secs(1), Event::InvalidateCatalog { scope });
        assert!(core.connect(secs(1)).is_some());
    }

    /// The pools of a connection are dropped [`POOL_IDLE_TIMEOUT`] after its last use, and its
    /// catalog [`CATALOG_IDLE_TIMEOUT`] after it was last read.
    #[test]
    fn idle_pools_and_catalogs_are_dropped_at_their_deadlines() {
        let mut core = Core::new();
        let load = core.connect(START).expect("a load");
        let loaded_at = secs(1);
        core.loaded(loaded_at, load, Ok(empty()));
        assert_eq!(core.state.next_deadline(), Some(START + POOL_IDLE_TIMEOUT));

        // A use moves the deadline; a request that came in earlier doesn't move it back.
        let used_at = secs(60);
        assert_eq!(core.connect(used_at), None);
        assert_eq!(core.connect(START), None);
        let pools_idle_at = used_at + POOL_IDLE_TIMEOUT;
        assert_eq!(core.state.next_deadline(), Some(pools_idle_at));

        assert_eq!(core.step(pools_idle_at - millis(1), Event::Timer), []);
        assert_eq!(
            core.step(pools_idle_at, Event::Timer),
            [Effect::DropConnection { key: key() }]
        );
        // The catalog stays until it is idle too.
        assert!(core.catalog(pools_idle_at).is_some());
        let catalog_idle_at = used_at + CATALOG_IDLE_TIMEOUT;
        assert_eq!(core.state.next_deadline(), Some(catalog_idle_at));

        assert_eq!(core.step(catalog_idle_at, Event::Timer), []);
        assert!(core.catalog(catalog_idle_at).is_none());
        assert_eq!(core.state.connection_count(), 0);
        assert_eq!(core.state.next_deadline(), None);
    }

    /// A load that was in flight when the schema may have changed doesn't install what it loaded,
    /// since its queries may have read the catalog from before the change: the next request
    /// loads it again. It still finishes before the next load starts, so that no more than one
    /// load of a connection is in flight.
    #[test]
    fn a_load_overtaken_by_a_schema_change_does_not_install_its_catalog() {
        let changes = [
            Event::SchemaMayHaveChanged { key: key() },
            Event::InvalidateCatalog {
                scope: SnapshotScope::Connections,
            },
        ];
        for change in changes {
            let mut core = Core::new();
            let load = core.connect(START).expect("a load");
            assert_eq!(core.step(START, change), []);
            assert_eq!(core.connect(START), None);

            core.loaded(secs(1), load, Ok(empty()));
            assert!(core.catalog(secs(1)).is_none());
            let load = core.connect(secs(1)).expect("a new load");
            core.loaded(secs(2), load, Ok(empty()));
            assert!(core.catalog(secs(2)).is_some());

            // A loaded catalog is dropped right away.
            core.step(secs(2), Event::SchemaMayHaveChanged { key: key() });
            assert!(core.connect(secs(2)).is_some());
        }
    }

    /// A settings change drops the connections that no settings use any more, with their pools
    /// and catalogs. A load of one of them that was in flight doesn't install what it loaded, and
    /// the catalog and the pools that a request with the settings from before the change loads or
    /// creates are dropped when it returns.
    #[test]
    fn connections_that_no_settings_use_are_dropped() {
        let mut core = Core::new();
        let load = core.connect(START).expect("a load");

        let effects = core.configure(None);
        assert_eq!(effects, [Effect::DropConnection { key: key() }]);
        // The load in flight is kept until it returns, so that a request with the settings from
        // before the change waits for it instead of starting a second one.
        assert_eq!(core.state.connection_count(), 1);
        assert_eq!(core.connect(START), None);

        // It installs nothing, and the use of that request ends with it.
        let loaded = Event::CatalogLoaded {
            key: key(),
            load,
            result: Ok(empty()),
        };
        assert_eq!(
            core.step(secs(1), loaded),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
        assert_eq!(
            core.connection_result(secs(1), Ok(())),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);

        // A request with the settings from before the change loads the catalog again. Neither
        // the catalog nor the pools are kept once it returns.
        let load = core.connect(secs(1)).expect("a load");
        let loaded = Event::CatalogLoaded {
            key: key(),
            load,
            result: Ok(empty()),
        };
        assert_eq!(
            core.step(secs(2), loaded),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
        assert_eq!(
            core.connection_result(secs(2), Err(connection_failed())),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
    }

    /// The catalog of a connection isn't used for one with other settings, which can be to another
    /// server, e.g. with another `hostaddr` in the connection string. A load with the settings from
    /// before a change installs nothing, and doesn't hold back the one with the new ones.
    #[test]
    fn other_settings_load_their_own_catalog() {
        for load_returns_first in [true, false] {
            let mut core = Core::new();
            let before = core.connect(START).expect("a load");
            let mut old_load = Some(before);
            if load_returns_first {
                core.loaded(START, before, Ok(empty()));
                assert!(core.catalog(START).is_some());
                old_load = None;
            }

            assert_eq!(
                core.configure(Some(Core::other_database())),
                [Effect::DropConnection { key: key() }]
            );
            let load = core.connect_to(START, other_key()).expect("its own load");
            if let Some(load) = old_load {
                core.loaded(START, load, Ok(empty()));
            }
            assert!(core.catalog(START).is_none());

            let catalog = Arc::new(Snapshot::default());
            let loaded = Event::CatalogLoaded {
                key: other_key(),
                load,
                result: Ok(LoadedCatalog {
                    snapshot: Arc::clone(&catalog),
                    mark: None,
                }),
            };
            assert_eq!(core.step(secs(1), loaded), []);
            assert!(matches!(
                core.state.catalog(&other_key(), secs(1)),
                CatalogStatus::Loaded(got) if Arc::ptr_eq(&got, &catalog)
            ));
            assert_eq!(core.state.connection_count(), 1);
        }
    }

    /// Two projects can use the same database with other settings: a statement executed with those of
    /// one also changes the schema of the other.
    #[test]
    fn a_schema_change_reaches_the_connections_with_other_settings() {
        let databases = [
            Core::database(),
            Core::other_database(),
            PartialDatabaseConfiguration {
                database: Some("elsewhere".to_string()),
                ..Core::database()
            },
        ];
        for (is_changed, expected) in [(false, [true; 3]), (true, [false, false, true])] {
            let mut core = Core::new();
            for (index, database) in databases.iter().enumerate() {
                let folder = PathBuf::from(format!("project-{index}"));
                let project_key = core.state.register_project(folder, None);
                core.configure_project(project_key, Some(database.clone()));
            }
            let keys = databases.clone().map(|database| {
                let key = ConnectionKey::from(&DatabaseSettings::from(database));
                let load = core.connect_to(START, key.clone()).expect("a load");
                let loaded = Event::CatalogLoaded {
                    key: key.clone(),
                    load,
                    result: Ok(empty()),
                };
                assert_eq!(core.step(START, loaded), []);
                key
            });
            if is_changed {
                core.step(START, Event::SchemaMayHaveChanged { key: key() });
            }
            let is_loaded =
                keys.map(|key| matches!(core.state.catalog(&key, START), CatalogStatus::Loaded(_)));
            assert_eq!(is_loaded, expected, "changed: {is_changed}");
        }
    }
}
