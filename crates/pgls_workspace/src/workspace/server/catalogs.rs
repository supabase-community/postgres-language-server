#[cfg(feature = "db")]
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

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

/// How many times as long as the queries of a look for schema changes took the next one waits. With
/// 40 ms for 5,000 tables, that's less than a second.
#[cfg(feature = "db")]
const CHECK_PAUSE_FACTOR: u32 = 10;

/// How many times as long as a load after a schema change took the next look waits, from the second
/// one in a row on: two migrations shortly after each other are both noticed at once, and all
/// loads take at most a tenth of the time.
#[cfg(feature = "db")]
const RELOAD_PAUSE_FACTOR: u32 = 20;

/// The longest pause after a look that loaded the catalog again, see [`ChangeCheck::pause`]. In a
/// database whose schema changes all the time, e.g. one that tests use, the editor then shows
/// a new schema up to five minutes late, and loads take far less than a hundredth of the time.
#[cfg(feature = "db")]
const CHECK_PAUSE_MAX: Duration = Duration::from_secs(5 * 60);

/// How long the next look waits after one that loaded the catalog again without a mark that tells
/// which state it is from, see [`CatalogMark::is_known`]: twice as long after each further one in a
/// row, up to [`UNKNOWN_PAUSE_MAX`]. Every such look loads the catalog, e.g. behind a pooler that
/// spreads the connections over several servers.
#[cfg(feature = "db")]
const UNKNOWN_PAUSE_MIN: Duration = Duration::from_secs(5);

/// See [`UNKNOWN_PAUSE_MIN`]. A migration behind such a pooler is noticed up to a minute late, for
/// at most one load a minute.
#[cfg(feature = "db")]
const UNKNOWN_PAUSE_MAX: Duration = Duration::from_secs(60);

/// When a look for schema changes that found another one running is tried again.
#[cfg(feature = "db")]
const CHECK_RUNNING_RETRY: Duration = Duration::from_secs(1);

/// The catalogs of the database connections and their health, part of the core, see
/// [`super::state::WorkspaceState::step`]. Plain data: the shell loads the catalogs and holds the
/// pools, and steps what it learns back in.
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct Catalogs {
    /// The connections that a request used and that some settings use, by database.
    #[cfg(feature = "db")]
    connections: HashMap<ConnectionKey, Connection>,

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

/// A catalog that was loaded, and the state of the database's catalogs before the load, to tell
/// whether they changed since. `None` if the server doesn't tell it.
#[cfg(feature = "db")]
#[derive(Clone, Debug)]
pub(super) struct LoadedCatalog {
    pub(super) catalog: Arc<Snapshot>,
    pub(super) mark: Option<CatalogMark>,
}

#[cfg(all(test, feature = "db"))]
impl From<Arc<Snapshot>> for LoadedCatalog {
    fn from(catalog: Arc<Snapshot>) -> Self {
        Self {
            catalog,
            mark: Some(CatalogMark::simulated(0, 0, 0)),
        }
    }
}

/// What a look for changes of the schema found, see [`super::database::Database::check_catalog`].
#[cfg(feature = "db")]
#[derive(Debug)]
pub(super) enum CatalogChange {
    /// Nothing changed up to the mark.
    None(CatalogMark),
    /// Something was written that doesn't change the snapshot.
    SameSchema(CatalogMark),
    Reloaded(LoadedCatalog),
    /// The database didn't answer or refused the query.
    Unknown,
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
    /// The catalog from before the schema may have changed, for the requests that don't wait for
    /// the new one, see [`Catalogs::outdated`]. Until a load returns, also one that failed, or
    /// the pools are dropped.
    outdated: Option<Outdated>,
    /// When a request last used the connection, while the shell may hold its pools. They are
    /// dropped [`POOL_IDLE_TIMEOUT`] after it.
    used_at: Option<Duration>,
    changes: ChangeCheck,
}

/// The looks whether the schema of a connection changed outside of the language server, e.g. by a
/// migration. The loaded catalog stays in use during a look and the load after it.
#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
struct ChangeCheck {
    /// The revision of the catalog that a look in flight checks.
    running: Option<u64>,
    /// When the next look may start.
    next_at: Duration,
    /// How many looks loaded the catalog again without a rest between them: a look that finds
    /// nothing ends that, once [`RELOAD_PAUSE_FACTOR`] times the last load has passed.
    loads: u32,
    /// When that has passed.
    rested_at: Duration,
    /// How many loads in a row had no known mark, see [`UNKNOWN_PAUSE_MIN`].
    unknown: u32,
    /// The backoff after the last look, if that failed. The failure doesn't make the connection
    /// [`Health::Failing`]: requests go on with the catalog, which they'd lose by that.
    failed: Option<Backoff>,
}

#[cfg(feature = "db")]
impl ChangeCheck {
    /// How long the next look waits after one that loaded the catalog again, which `took` that
    /// long: not at all after the first load, then [`RELOAD_PAUSE_FACTOR`] times as long, and
    /// twice as long after each further one, up to [`CHECK_PAUSE_MAX`].
    fn pause_after_load(&self, took: Duration) -> Duration {
        let Some(doublings) = self.loads.checked_sub(2) else {
            return Duration::ZERO;
        };
        let shortest = took.saturating_mul(RELOAD_PAUSE_FACTOR);
        let max = CHECK_PAUSE_MAX.max(shortest);
        let doubled = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
        let pause = shortest.saturating_mul(doubled);
        if pause > max {
            tracing::info!(
                "The schema changed at {} looks in a row. Looking again in {max:?}",
                self.loads
            );
        }
        pause.min(max)
    }

    /// How long the next look waits after [`Self::unknown`] loads in a row without a known mark.
    fn pause_after_unknown(&self) -> Duration {
        let Some(doublings) = self.unknown.checked_sub(1) else {
            return Duration::ZERO;
        };
        let doubled = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
        UNKNOWN_PAUSE_MIN
            .saturating_mul(doubled)
            .min(UNKNOWN_PAUSE_MAX)
    }
}

/// The catalog from before a schema change.
#[cfg(feature = "db")]
#[derive(Clone)]
pub(super) struct Outdated {
    pub(super) catalog: Arc<Snapshot>,
    /// When the schema may have changed last.
    pub(super) since: Duration,
}

/// The connection failed, so that requests don't wait for its timeout again until the backoff
/// ends.
#[cfg(feature = "db")]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
enum Health {
    #[default]
    Healthy,
    /// `fingerprint` is the one of the settings it failed with: a request with others, e.g. a
    /// corrected password, connects right away.
    Failing { fingerprint: u64, failure: Failure },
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
        fingerprint: u64,
        invalidated: bool,
        failed: Option<Failure>,
    },
    Loaded {
        loaded: LoadedCatalog,
        used_at: Duration,
    },
    /// Its queries failed with the settings of `fingerprint`, see [`CatalogError::Query`].
    Failed { fingerprint: u64, failure: Failure },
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
impl Catalog {
    /// No catalog, or the load in flight, which doesn't install what it loads.
    fn invalidated(self) -> Self {
        match self {
            Catalog::Loading {
                load,
                fingerprint,
                failed,
                ..
            } => Catalog::Loading {
                load,
                fingerprint,
                invalidated: true,
                failed,
            },
            Catalog::Absent | Catalog::Loaded { .. } | Catalog::Failed { .. } => Catalog::Absent,
        }
    }
}

#[cfg(feature = "db")]
impl Connection {
    /// Whether it holds nothing worth keeping.
    fn is_empty(&self) -> bool {
        matches!(self.health, Health::Healthy)
            && matches!(self.catalog, Catalog::Absent)
            && self.outdated.is_none()
            && self.used_at.is_none()
    }

    /// Whether `load` is the load of its catalog in flight.
    fn is_loading(&self, load: LoadId) -> bool {
        matches!(self.catalog, Catalog::Loading { load: in_flight, .. } if in_flight == load)
    }

    /// Drops the catalog at `now`, and keeps it as [`Self::outdated`] while the connection is in
    /// use. A load in flight doesn't install what it loads.
    fn invalidate(&mut self, now: Duration) {
        if let Some(outdated) = &mut self.outdated {
            outdated.since = now;
        }
        if let Catalog::Loaded { loaded, .. } = &self.catalog {
            self.outdated = self.used_at.is_some().then(|| Outdated {
                catalog: Arc::clone(&loaded.catalog),
                since: now,
            });
        }
        self.catalog = std::mem::take(&mut self.catalog).invalidated();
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

    /// Drops the catalogs of `scope` at `now`. A load in flight finishes, but doesn't install what it
    /// loaded.
    pub(super) fn invalidate(&mut self, now: Duration, scope: SnapshotScope) {
        #[cfg(not(feature = "db"))]
        let _ = now;
        // DB completions take precedence when a connection is available, so clearing the JSON
        // schema with the others keeps the behavior consistent. Without a database there are no
        // others to clear.
        if scope == SnapshotScope::All || cfg!(not(feature = "db")) {
            self.json = None;
        }
        #[cfg(feature = "db")]
        for connection in self.connections.values_mut() {
            connection.invalidate(now);
        }
        #[cfg(feature = "db")]
        self.connections
            .retain(|_, connection| !connection.is_empty());
    }

    /// A request at `now` uses the connection of `key` with the settings of `fingerprint`, and
    /// its catalog if `catalog`. Unless the connection is backed off, that's a use that keeps its
    /// pools, and a catalog that isn't loaded and isn't backed off starts loading:
    /// [`Effect::LoadCatalog`]. A catalog that loads already isn't loaded again; the request
    /// waits for that load.
    ///
    /// A failure with other settings says nothing about these, so it ends.
    #[cfg(feature = "db")]
    pub(super) fn connect(
        &mut self,
        now: Duration,
        key: ConnectionKey,
        fingerprint: u64,
        catalog: bool,
        effects: &mut Vec<Effect>,
    ) {
        let connection = self.connections.entry(key.clone()).or_default();
        if let Health::Failing {
            fingerprint: failed_with,
            failure,
        } = &connection.health
        {
            if *failed_with != fingerprint {
                connection.health = Health::Healthy;
            } else if failure.backoff.is_active(now) {
                tracing::debug!(
                    "Skipping database connection retry during backoff until {:?} after the start: {}",
                    failure.backoff.next_retry_at(),
                    failure.error.message
                );
                return;
            }
        }
        connection.used_at = Some(connection.used_at.map_or(now, |used_at| used_at.max(now)));
        if !catalog {
            return;
        }

        let failed = match std::mem::take(&mut connection.catalog) {
            Catalog::Loaded { loaded, used_at } => {
                // A request that came in earlier may use it after a later one.
                connection.catalog = Catalog::Loaded {
                    loaded,
                    used_at: used_at.max(now),
                };
                return;
            }
            loading @ Catalog::Loading { .. } => {
                connection.catalog = loading;
                return;
            }
            Catalog::Failed {
                fingerprint: failed_with,
                failure,
            } if failed_with == fingerprint && failure.backoff.is_active(now) => {
                tracing::debug!(
                    "Skipping the schema snapshot during backoff until {:?} after the start: {}",
                    failure.backoff.next_retry_at(),
                    failure.error.message
                );
                connection.catalog = Catalog::Failed {
                    fingerprint,
                    failure,
                };
                return;
            }
            // A failure with other settings doesn't say anything about these.
            Catalog::Failed {
                fingerprint: failed_with,
                failure,
            } => (failed_with == fingerprint).then_some(failure),
            Catalog::Absent => None,
        };

        let load = LoadId(self.next_load);
        self.next_load += 1;
        connection.catalog = Catalog::Loading {
            load,
            fingerprint,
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
            fingerprint,
            invalidated,
            failed,
            ..
        } = std::mem::take(&mut connection.catalog)
        else {
            return;
        };

        if !invalidated {
            connection.outdated = None;
        }
        connection.catalog = match result {
            _ if invalidated => Catalog::Absent,
            Ok(loaded) => Catalog::Loaded {
                loaded,
                used_at: now,
            },
            Err(CatalogError::Query(error)) => {
                let backoff = Failure::next_backoff(failed.as_ref(), self.backoff, now);
                tracing::warn!(
                    "Failed to load the schema snapshot. Retrying after {:?}: {}",
                    backoff.delay(),
                    error.message
                );
                Catalog::Failed {
                    fingerprint,
                    failure: Failure { error, backoff },
                }
            }
            // The previous failure stays, so that a failure after it continues its backoff.
            Err(CatalogError::Unavailable) => match failed {
                Some(failure) => Catalog::Failed {
                    fingerprint,
                    failure,
                },
                None => Catalog::Absent,
            },
        };
        if connection.is_empty() {
            self.connections.remove(key);
        }
    }

    /// An operation on the connection of `key` with the settings of `fingerprint` returned
    /// `result` at `now`: a connection failure holds back the next connection attempt, a success
    /// ends that. A query that fails, e.g. on a division by zero, says nothing about the
    /// connection.
    ///
    /// The pools of a connection that is no longer kept, because no settings use it or it was
    /// idle, may have been created again by a request that used it meanwhile: they are dropped.
    #[cfg(feature = "db")]
    pub(super) fn connection_result(
        &mut self,
        now: Duration,
        key: ConnectionKey,
        fingerprint: u64,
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
                    Health::Failing { failure, .. } => Some(failure),
                    Health::Healthy => None,
                };
                let backoff = Failure::next_backoff(previous, self.backoff, now);
                if previous.is_some() {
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
                connection.health = Health::Failing {
                    fingerprint,
                    failure: Failure { error, backoff },
                };
            }
            Err(_) => {}
        }
    }

    /// A statement on the connection of `key` may have changed its schema at `now`, e.g. created a table:
    /// its catalog is loaded again on the next use, so that diagnostics, completions and hover
    /// see it.
    #[cfg(feature = "db")]
    pub(super) fn schema_may_have_changed(&mut self, now: Duration, key: &ConnectionKey) {
        if let Some(connection) = self.connections.get_mut(key) {
            connection.invalidate(now);
            if connection.is_empty() {
                self.connections.remove(key);
            }
        }
    }

    /// A session wants to know at `now` whether the schema of the connection of `key` changed since its
    /// catalog was loaded: [`Effect::CheckCatalog`], unless there is no catalog, the server doesn't
    /// tell it, a look is running, or the pause after the last one isn't over, see
    /// [`Self::check_retry_after`]. It's a use of the connection that keeps its pools.
    #[cfg(feature = "db")]
    pub(super) fn check(&mut self, now: Duration, key: ConnectionKey, effects: &mut Vec<Effect>) {
        let Some(connection) = self.connections.get_mut(&key) else {
            return;
        };
        if let Health::Failing { failure, .. } = &connection.health
            && failure.backoff.is_active(now)
        {
            return;
        }
        let Catalog::Loaded { loaded, .. } = &connection.catalog else {
            return;
        };
        let changes = &mut connection.changes;
        if loaded.mark.is_none() || changes.running.is_some() || now < changes.next_at {
            return;
        }
        changes.running = Some(loaded.catalog.revision);
        connection.used_at = Some(connection.used_at.map_or(now, |used_at| used_at.max(now)));
        effects.push(Effect::CheckCatalog { key });
    }

    /// The loaded catalog of the connection of `key`.
    #[cfg(feature = "db")]
    pub(super) fn loaded_catalog(&self, key: &ConnectionKey) -> Option<&LoadedCatalog> {
        match &self.connections.get(key)?.catalog {
            Catalog::Loaded { loaded, .. } => Some(loaded),
            _ => None,
        }
    }

    /// In how long a session that wanted to look for a schema change at `now` can, if
    /// [`Self::check`] didn't start a look because of another one.
    #[cfg(feature = "db")]
    pub(super) fn check_retry_after(&self, now: Duration, key: &ConnectionKey) -> Option<Duration> {
        self.loaded_catalog(key)?.mark.as_ref()?;
        let connection = self.connections.get(key)?;
        if connection.changes.running.is_some() {
            return Some(CHECK_RUNNING_RETRY);
        }
        let backed_off = match &connection.health {
            Health::Failing { failure, .. } => failure.backoff.next_retry_at(),
            Health::Healthy => Duration::ZERO,
        };
        connection
            .changes
            .next_at
            .max(backed_off)
            .checked_sub(now)
            .filter(|pause| !pause.is_zero())
    }

    /// The look for changes since the catalog of `revision` of the connection of `key` found
    /// `change` at `now`, whose queries, or the load if there was one, `took` that long. Only the catalog it looked at is replaced: one
    /// that a [`Self::schema_may_have_changed`] or [`Self::invalidate`] dropped meanwhile is loaded
    /// anew.
    ///
    /// As in [`Self::connection_result`], the pools of a connection that is no longer kept may
    /// have been created again, and are dropped.
    #[cfg(feature = "db")]
    pub(super) fn checked(
        &mut self,
        now: Duration,
        key: ConnectionKey,
        revision: u64,
        took: Duration,
        change: CatalogChange,
        effects: &mut Vec<Effect>,
    ) {
        let Some(connection) = self.connections.get_mut(&key) else {
            effects.push(Effect::DropConnection { key });
            return;
        };
        // It was idle for longer than its pools are kept. Its catalog may be kept still.
        if connection.used_at.is_none() {
            effects.push(Effect::DropConnection { key: key.clone() });
        }
        let changes = &mut connection.changes;
        // The connection was dropped and used again meanwhile, and another look may run.
        if changes.running != Some(revision) {
            return;
        }
        changes.running = None;
        let pause = match &change {
            CatalogChange::Unknown => {
                let backoff = Backoff::after_failure(changes.failed.as_ref(), self.backoff, now);
                let delay = backoff.delay();
                changes.failed = Some(backoff);
                delay
            }
            CatalogChange::None(_) => {
                changes.failed = None;
                changes.unknown = 0;
                if now >= changes.rested_at {
                    changes.loads = 0;
                }
                took.saturating_mul(CHECK_PAUSE_FACTOR)
            }
            CatalogChange::SameSchema(mark)
            | CatalogChange::Reloaded(LoadedCatalog {
                mark: Some(mark), ..
            }) if !mark.is_known() => {
                changes.failed = None;
                changes.unknown = changes.unknown.saturating_add(1);
                let shortest = took.saturating_mul(RELOAD_PAUSE_FACTOR);
                changes.pause_after_unknown().max(shortest)
            }
            CatalogChange::SameSchema(_) | CatalogChange::Reloaded(_) => {
                changes.failed = None;
                changes.unknown = 0;
                changes.loads = changes.loads.saturating_add(1);
                let rest = took.saturating_mul(RELOAD_PAUSE_FACTOR);
                changes.rested_at = now.saturating_add(rest);
                changes.pause_after_load(took)
            }
        };
        changes.next_at = now.saturating_add(pause);

        let Catalog::Loaded { loaded, .. } = &mut connection.catalog else {
            return;
        };
        if loaded.catalog.revision != revision {
            return;
        }
        match change {
            CatalogChange::None(mark) | CatalogChange::SameSchema(mark) => {
                loaded.mark = Some(mark);
            }
            CatalogChange::Reloaded(reloaded) => {
                tracing::debug!(
                    "The schema of {}:{}/{} changed, loaded it again in {took:?}",
                    key.host,
                    key.port,
                    key.database
                );
                *loaded = reloaded;
            }
            CatalogChange::Unknown => {}
        }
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
                connection.outdated = None;
                // The failure was with the closed pools; the next ones may load it.
                if matches!(connection.catalog, Catalog::Failed { .. }) {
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
            connection.catalog = std::mem::take(&mut connection.catalog).invalidated();
            connection.outdated = None;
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
        if let Health::Failing { failure, .. } = &connection.health
            && failure.backoff.is_active(now)
        {
            return CatalogStatus::Unavailable(failure.error.clone());
        }
        match &connection.catalog {
            Catalog::Loaded { loaded, .. } => CatalogStatus::Loaded(Arc::clone(&loaded.catalog)),
            Catalog::Failed { failure, .. } if failure.backoff.is_active(now) => {
                CatalogStatus::Failed(failure.error.clone())
            }
            Catalog::Absent | Catalog::Loading { .. } | Catalog::Failed { .. } => {
                CatalogStatus::Loading
            }
        }
    }

    /// The catalog of `key` for a request with the settings of `fingerprint` that doesn't wait for
    /// it: it steps nothing, so it starts no load.
    ///
    /// A failure with these settings stays the answer after its backoff ended, until a load
    /// finds the database: what the client shows without the database shouldn't change with every
    /// attempt to reconnect.
    #[cfg(feature = "db")]
    pub(super) fn status_without_waiting(
        &self,
        key: &ConnectionKey,
        fingerprint: u64,
    ) -> CatalogStatus {
        let Some(connection) = self.connections.get(key) else {
            return CatalogStatus::Loading;
        };
        if let Catalog::Loaded { loaded, .. } = &connection.catalog {
            return CatalogStatus::Loaded(Arc::clone(&loaded.catalog));
        }
        if let Health::Failing {
            fingerprint: failed_with,
            failure,
        } = &connection.health
            && *failed_with == fingerprint
        {
            return CatalogStatus::Unavailable(failure.error.clone());
        }
        match &connection.catalog {
            Catalog::Failed {
                fingerprint: failed_with,
                failure,
            }
            | Catalog::Loading {
                fingerprint: failed_with,
                failed: Some(failure),
                ..
            } if *failed_with == fingerprint => CatalogStatus::Failed(failure.error.clone()),
            _ => CatalogStatus::Loading,
        }
    }

    /// The catalog of `key` from before its schema may have changed, while the new one isn't
    /// loaded. What the client shows is still from it, so a request that doesn't wait changes
    /// nothing with it, where one without a catalog would take the database's findings away until
    /// the load is done.
    #[cfg(feature = "db")]
    pub(super) fn outdated(&self, key: &ConnectionKey) -> Option<Outdated> {
        self.connections.get(key)?.outdated.clone()
    }

    /// When a request at `now` may use the connection of `key` again, if its connection or its
    /// catalog's queries failed and are backed off: the later of the two backoffs.
    #[cfg(feature = "db")]
    pub(super) fn retry_at(&self, key: &ConnectionKey, now: Duration) -> Option<Duration> {
        let connection = self.connections.get(key)?;
        let health = match &connection.health {
            Health::Failing { failure, .. } => Some(failure),
            Health::Healthy => None,
        };
        let catalog = match &connection.catalog {
            Catalog::Failed { failure, .. } => Some(failure),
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
                Catalog::Loaded { loaded, .. } => Some(&loaded.catalog),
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
                (key, connection.used_at, connection.outdated.is_some()).hash(&mut hasher);
                let changes = &connection.changes;
                (
                    changes.running,
                    changes.next_at,
                    changes.loads,
                    changes.rested_at,
                )
                    .hash(&mut hasher);
                changes
                    .failed
                    .as_ref()
                    .map(Backoff::delay)
                    .hash(&mut hasher);
                match &connection.health {
                    Health::Healthy => None,
                    Health::Failing {
                        fingerprint,
                        failure: failed,
                    } => Some((fingerprint, failure(failed))),
                }
                .hash(&mut hasher);
                std::mem::discriminant(&connection.catalog).hash(&mut hasher);
                match &connection.catalog {
                    Catalog::Absent => {}
                    Catalog::Loading {
                        load,
                        fingerprint,
                        invalidated,
                        failed,
                    } => {
                        let load = loads.iter().position(|live| live == load);
                        (load, fingerprint, invalidated).hash(&mut hasher);
                        failed.as_ref().map(failure).hash(&mut hasher);
                    }
                    Catalog::Loaded { used_at, .. } => used_at.hash(&mut hasher),
                    Catalog::Failed {
                        fingerprint,
                        failure: failed,
                    } => (fingerprint, failure(failed)).hash(&mut hasher),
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
    use std::{sync::Arc, time::Duration};

    use pgls_catalog::Snapshot;
    use pgls_configuration::{PartialConfiguration, database::PartialDatabaseConfiguration};

    use super::super::{
        backoff::BackoffDurations,
        connection_key::ConnectionKey,
        state::{Effect, Event, WorkspaceState},
    };
    use super::{
        CATALOG_IDLE_TIMEOUT, CHECK_PAUSE_MAX, CatalogChange, CatalogError, CatalogMark,
        CatalogStatus, LoadId, LoadedCatalog, POOL_IDLE_TIMEOUT,
    };
    use crate::{
        diagnostics::DatabaseConnectionError,
        settings::{DatabaseSettings, SchemaFiles},
        workspace::{ProjectKey, SnapshotScope, UpdateSettingsParams},
    };

    const START: Duration = Duration::ZERO;
    const FINGERPRINT: u64 = 1;

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn millis(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn key() -> ConnectionKey {
        ConnectionKey {
            host: "127.0.0.1".to_string(),
            port: 5432,
            username: "postgres".to_string(),
            database: "postgres".to_string(),
        }
    }

    fn query_failed() -> CatalogError {
        CatalogError::Query(DatabaseConnectionError {
            message: "permission denied for table pg_proc".to_string(),
            code: Some("42501".to_string()),
            connection_failure: false,
            loading: false,
        })
    }

    fn connection_failed() -> DatabaseConnectionError {
        DatabaseConnectionError {
            message: "password authentication failed".to_string(),
            code: Some("28P01".to_string()),
            connection_failure: true,
            loading: false,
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

        fn step(&mut self, now: Duration, event: Event) -> Vec<Effect> {
            let mut effects = Vec::new();
            self.state.step(now, event, &mut effects);
            effects
        }

        /// A request at `now` with the settings of `fingerprint` that needs the catalog. Returns
        /// the load it starts.
        fn connect(&mut self, now: Duration, fingerprint: u64) -> Option<LoadId> {
            let effects = self.step(
                now,
                Event::Connect {
                    key: key(),
                    fingerprint,
                    catalog: true,
                },
            );
            match effects.as_slice() {
                [] => None,
                [Effect::LoadCatalog { key: loaded, load }] if *loaded == key() => Some(*load),
                effects => panic!("unexpected effects {effects:?}"),
            }
        }

        fn loaded(
            &mut self,
            now: Duration,
            load: LoadId,
            result: Result<Arc<Snapshot>, CatalogError>,
        ) {
            let loaded = Event::CatalogLoaded {
                key: key(),
                load,
                result: result.map(LoadedCatalog::from),
            };
            assert_eq!(self.step(now, loaded), []);
        }

        fn connection_result(
            &mut self,
            now: Duration,
            fingerprint: u64,
            result: Result<(), DatabaseConnectionError>,
        ) -> Vec<Effect> {
            let event = Event::ConnectionResult {
                key: key(),
                fingerprint,
                result,
            };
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
        let load = core.connect(START, FINGERPRINT).expect("a load");
        assert_eq!(core.connect(START, FINGERPRINT), None);
        // Also with other settings of the same database.
        assert_eq!(core.connect(START, FINGERPRINT + 1), None);
        assert!(matches!(core.status(START), CatalogStatus::Loading));

        let catalog = Arc::new(Snapshot::default());
        core.loaded(secs(1), load, Ok(Arc::clone(&catalog)));
        assert_eq!(core.connect(secs(2), FINGERPRINT), None);
        assert!(
            core.catalog(secs(2))
                .is_some_and(|got| Arc::ptr_eq(&got, &catalog))
        );
        // The result of a load that isn't in flight is ignored.
        core.loaded(secs(3), load, Ok(Arc::new(Snapshot::default())));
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
        let load = core.connect(START, FINGERPRINT).expect("a load");
        let failed_at = secs(20);
        core.loaded(failed_at, load, Err(query_failed()));

        // A request that came in before the failure returned doesn't load it either.
        for now in [START, failed_at, failed_at + millis(4999)] {
            assert_eq!(core.connect(now, FINGERPRINT), None, "{now:?}");
            assert!(
                matches!(core.status(now), CatalogStatus::Failed(_)),
                "{now:?}"
            );
        }
        let retry_at = failed_at + secs(5);
        let load = core.connect(retry_at, FINGERPRINT).expect("a retry");
        core.loaded(retry_at, load, Err(query_failed()));
        assert_eq!(core.connect(retry_at + millis(9999), FINGERPRINT), None);
        let load = core
            .connect(retry_at + secs(10), FINGERPRINT)
            .expect("a retry after twice the delay");

        // A connection failure of the retry keeps the backoff that the next failure continues.
        core.loaded(retry_at + secs(10), load, Err(CatalogError::Unavailable));
        let load = core
            .connect(retry_at + secs(10), FINGERPRINT)
            .expect("a retry");
        core.loaded(retry_at + secs(10), load, Err(query_failed()));
        assert_eq!(core.connect(retry_at + millis(29_999), FINGERPRINT), None);

        let load = core
            .connect(retry_at + secs(10), FINGERPRINT + 1)
            .expect("other settings load right away");
        core.loaded(retry_at + secs(11), load, Ok(Arc::new(Snapshot::default())));
        assert!(core.catalog(retry_at + secs(11)).is_some());
    }

    /// A connection that failed isn't used until its backoff, from when it failed, ends; each
    /// failure in a row doubles it. A success ends it, and so do other settings. A query that
    /// fails says nothing about the connection.
    #[test]
    fn failed_connections_are_backed_off_from_the_failure() {
        let mut core = Core::new();
        assert!(core.connect(START, FINGERPRINT).is_some());
        let unavailable = |core: &Core, now| {
            matches!(
                core.status(now),
                CatalogStatus::Unavailable(error) if error.connection_failure
            )
        };

        let failed_at = secs(10);
        core.connection_result(failed_at, FINGERPRINT, Err(connection_failed()));
        assert!(unavailable(&core, failed_at));
        assert!(unavailable(&core, failed_at + millis(4999)));
        assert!(!unavailable(&core, failed_at + secs(5)));

        let failed_again_at = failed_at + secs(5);
        core.connection_result(failed_again_at, FINGERPRINT, Err(connection_failed()));
        assert!(unavailable(&core, failed_again_at + millis(9999)));
        assert!(!unavailable(&core, failed_again_at + secs(10)));

        core.connection_result(failed_again_at, FINGERPRINT, Ok(()));
        assert!(!unavailable(&core, failed_again_at));

        let query_failed = DatabaseConnectionError {
            connection_failure: false,
            ..connection_failed()
        };
        core.connection_result(failed_again_at, FINGERPRINT, Err(query_failed));
        assert!(!unavailable(&core, failed_again_at));

        // During the backoff, a request neither loads the catalog nor counts as a use.
        core.connection_result(failed_again_at, FINGERPRINT, Err(connection_failed()));
        let in_flight = Event::CatalogLoaded {
            key: key(),
            load: LoadId(0),
            result: Err(CatalogError::Unavailable),
        };
        core.step(failed_again_at, in_flight);
        assert_eq!(core.connect(failed_again_at + secs(1), FINGERPRINT), None);
        assert_eq!(core.state.next_deadline(), Some(START + POOL_IDLE_TIMEOUT));

        // A corrected password connects right away.
        assert!(core.connect(failed_again_at, FINGERPRINT + 1).is_some());
        assert!(!unavailable(&core, failed_again_at));
    }

    /// The pools of a connection are dropped [`POOL_IDLE_TIMEOUT`] after its last use, and its
    /// catalog [`CATALOG_IDLE_TIMEOUT`] after it was last read.
    #[test]
    fn idle_pools_and_catalogs_are_dropped_at_their_deadlines() {
        let mut core = Core::new();
        let load = core.connect(START, FINGERPRINT).expect("a load");
        let loaded_at = secs(1);
        core.loaded(loaded_at, load, Ok(Arc::new(Snapshot::default())));
        assert_eq!(core.state.next_deadline(), Some(START + POOL_IDLE_TIMEOUT));

        // A use moves the deadline; a request that came in earlier doesn't move it back.
        let used_at = secs(60);
        assert_eq!(core.connect(used_at, FINGERPRINT), None);
        assert_eq!(core.connect(START, FINGERPRINT), None);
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

    /// The catalog from before a schema change stays for the requests that don't wait, until a
    /// load returns that no other change overtook, whether it failed or not, or the pools are
    /// dropped. A request that waits never gets it.
    #[test]
    fn the_outdated_catalog_stays_until_the_next_load() {
        let mut core = Core::new();
        let change = || Event::SchemaMayHaveChanged { key: key() };
        let outdated = |core: &Core| core.state.outdated_catalog(&key()).map(|kept| kept.catalog);
        let before = Arc::new(Snapshot::default());
        let is_before =
            |core: &Core| outdated(core).is_some_and(|kept| Arc::ptr_eq(&kept, &before));

        let load = core.connect(START, FINGERPRINT).expect("a load");
        core.loaded(START, load, Ok(Arc::clone(&before)));
        assert!(outdated(&core).is_none());
        core.step(START, change());
        assert!(is_before(&core));
        assert!(core.catalog(START).is_none());

        let load = core.connect(START, FINGERPRINT).expect("a load");
        core.step(START, change());
        core.loaded(START, load, Ok(Arc::new(Snapshot::default())));
        assert!(is_before(&core));
        let load = core.connect(START, FINGERPRINT).expect("a load");
        core.loaded(START, load, Ok(Arc::new(Snapshot::default())));
        assert!(outdated(&core).is_none());

        core.step(START, change());
        assert!(outdated(&core).is_some());
        let load = core.connect(START, FINGERPRINT).expect("a load");
        core.loaded(START, load, Err(CatalogError::Unavailable));
        assert!(outdated(&core).is_none());

        let load = core.connect(START, FINGERPRINT).expect("a load");
        core.loaded(START, load, Ok(Arc::clone(&before)));
        core.step(START, change());
        core.step(START + POOL_IDLE_TIMEOUT, Event::Timer);
        assert!(outdated(&core).is_none());
        assert_eq!(core.state.connection_count(), 0);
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
            let load = core.connect(START, FINGERPRINT).expect("a load");
            assert_eq!(core.step(START, change), []);
            assert_eq!(core.connect(START, FINGERPRINT), None);

            core.loaded(secs(1), load, Ok(Arc::new(Snapshot::default())));
            assert!(core.catalog(secs(1)).is_none());
            let load = core.connect(secs(1), FINGERPRINT).expect("a new load");
            core.loaded(secs(2), load, Ok(Arc::new(Snapshot::default())));
            assert!(core.catalog(secs(2)).is_some());

            // A loaded catalog is dropped right away.
            core.step(secs(2), Event::SchemaMayHaveChanged { key: key() });
            assert!(core.connect(secs(2), FINGERPRINT).is_some());
        }
    }

    /// A settings change drops the connections that no settings use any more, with their pools
    /// and catalogs. A load of one of them that was in flight doesn't install what it loaded, and
    /// the catalog and the pools that a request with the settings from before the change loads or
    /// creates are dropped when it returns.
    #[test]
    fn connections_that_no_settings_use_are_dropped() {
        assert_eq!(
            ConnectionKey::from(&DatabaseSettings::from(Core::database())),
            key()
        );
        let mut core = Core::new();
        let load = core.connect(START, FINGERPRINT).expect("a load");

        let mut effects = Vec::new();
        let without_database = UpdateSettingsParams {
            project_key: core.project_key,
            configuration: PartialConfiguration::default(),
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: true,
        };
        core.state
            .update_settings(without_database, &SchemaFiles::default(), &mut effects)
            .expect("valid settings");
        assert_eq!(effects, [Effect::DropConnection { key: key() }]);
        // The load in flight is kept until it returns, so that a request with the settings from
        // before the change waits for it instead of starting a second one.
        assert_eq!(core.state.connection_count(), 1);
        assert_eq!(core.connect(START, FINGERPRINT), None);

        // It installs nothing, and the use of that request ends with it.
        let loaded = Event::CatalogLoaded {
            key: key(),
            load,
            result: Ok(Arc::new(Snapshot::default()).into()),
        };
        assert_eq!(
            core.step(secs(1), loaded),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
        assert_eq!(
            core.connection_result(secs(1), FINGERPRINT, Ok(())),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);

        // A request with the settings from before the change loads the catalog again. Neither
        // the catalog nor the pools are kept once it returns.
        let load = core.connect(secs(1), FINGERPRINT).expect("a load");
        let loaded = Event::CatalogLoaded {
            key: key(),
            load,
            result: Ok(Arc::new(Snapshot::default()).into()),
        };
        assert_eq!(
            core.step(secs(2), loaded),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
        assert_eq!(
            core.connection_result(secs(2), FINGERPRINT, Err(connection_failed())),
            [Effect::DropConnection { key: key() }]
        );
        assert_eq!(core.state.connection_count(), 0);
    }

    impl Core {
        /// A core that loaded the catalog of `revision` at [`START`].
        fn with_catalog(revision: u64) -> Self {
            let mut core = Self::new();
            match core.connect(START, FINGERPRINT) {
                Some(load) => core.loaded(START, load, Ok(catalog(revision))),
                None => panic!("the catalog is loaded already"),
            }
            core
        }

        /// Whether a session that asks at `now` starts a look for schema changes.
        fn check(&mut self, now: Duration) -> bool {
            match self
                .step(now, Event::CheckCatalog { key: key() })
                .as_slice()
            {
                [] => false,
                [Effect::CheckCatalog { key: checked }] if *checked == key() => true,
                effects => panic!("unexpected effects {effects:?}"),
            }
        }

        fn checked(&mut self, now: Duration, revision: u64, took: Duration, change: CatalogChange) {
            let checked = Event::CatalogChecked {
                key: key(),
                revision,
                took,
                change,
            };
            assert_eq!(self.step(now, checked), []);
        }

        fn revision(&self) -> Option<u64> {
            let loaded = self.state.loaded_catalog(&key());
            loaded.map(|loaded| loaded.catalog.revision)
        }
    }

    fn catalog(revision: u64) -> Arc<Snapshot> {
        Arc::new(Snapshot {
            revision,
            ..Snapshot::default()
        })
    }

    /// The old catalog answers while the look and the load after it run, and the new one after.
    #[test]
    fn a_schema_change_elsewhere_replaces_the_catalog() {
        let mut core = Core::with_catalog(1);
        assert!(core.check(secs(1)));
        assert_eq!(core.catalog(secs(1)).unwrap().revision, 1);
        // Another session has to ask again.
        assert!(!core.check(secs(1)));
        assert!(core.state.check_retry_after(secs(1), &key()).is_some());

        let change = CatalogChange::Reloaded(catalog(2).into());
        core.checked(secs(2), 1, secs(1), change);
        assert_eq!(core.catalog(secs(2)).unwrap().revision, 2);
        // The next migration right after it is noticed as well.
        assert!(core.check(secs(2)));
    }

    /// A statement that the user executes, or `pgls.invalidateSnapshot`, during a look wins: what
    /// the look loaded may be from before it.
    #[test]
    fn a_look_does_not_bring_back_an_invalidated_catalog() {
        let mut core = Core::with_catalog(1);
        assert!(core.check(secs(1)));
        core.step(secs(1), Event::SchemaMayHaveChanged { key: key() });
        let change = CatalogChange::Reloaded(catalog(2).into());
        core.checked(secs(2), 1, millis(1), change);
        assert_eq!(core.revision(), None);

        let load = core.connect(secs(3), FINGERPRINT).unwrap();
        core.loaded(secs(3), load, Ok(catalog(3)));
        assert_eq!(core.revision(), Some(3));
        assert!(core.check(secs(4)));
    }

    /// In a database whose schema changes all the time, the pauses double up to a limit, and end with the first look that finds nothing.
    #[test]
    fn a_schema_that_changes_all_the_time_is_loaded_less_and_less() {
        let took = millis(500);
        let mut core = Core::with_catalog(1);
        let (mut now, mut revision, mut pauses) = (secs(1), 1, Vec::new());
        for _ in 0..10 {
            assert!(core.check(now));
            now += took;
            let change = if revision % 2 == 0 {
                CatalogChange::SameSchema(CatalogMark::simulated(0, 0, 0))
            } else {
                CatalogChange::Reloaded(catalog(revision + 1).into())
            };
            core.checked(now, core.revision().unwrap(), took, change);
            revision += 1;
            let pause = core.state.check_retry_after(now, &key());
            let pause = pause.unwrap_or_default();
            assert!(pause.is_zero() || !core.check(now + pause - millis(1)));
            now += pause;
            pauses.push(pause.as_secs());
        }
        let max = CHECK_PAUSE_MAX.as_secs();
        assert_eq!(pauses, [0, 10, 20, 40, 80, 160, max, max, max, max]);

        assert!(core.check(now));
        let none = CatalogChange::None(CatalogMark::simulated(0, 0, 0));
        core.checked(now, core.revision().unwrap(), millis(1), none);
        assert!(core.check(now + millis(10)));
    }

    /// A change at every second look, so that a look that finds nothing comes between the loads,
    /// doesn't make the loads take more than a tenth of the time.
    #[test]
    fn loads_take_at_most_a_tenth_of_the_time() {
        let took = millis(500);
        let mut core = Core::with_catalog(1);
        let (mut now, mut loading) = (START, Duration::ZERO);
        for look in 0..1000 {
            now += millis(1);
            now += core
                .state
                .check_retry_after(now, &key())
                .unwrap_or_default();
            assert!(core.check(now));
            let mark = CatalogMark::simulated(0, 0, 0);
            if look % 2 == 0 {
                now += took;
                loading += took;
                core.checked(now, 1, took, CatalogChange::SameSchema(mark));
            } else {
                core.checked(now, 1, millis(1), CatalogChange::None(mark));
            }
        }
        // The first load has no time before it to share.
        assert!((loading - took) * 10 <= now, "{loading:?} of {now:?}");
    }

    /// Behind a pooler that always mixes servers, every look loads the catalog: they get rarer, down
    /// to one a minute, and a load from one server ends that.
    #[test]
    fn loads_without_a_known_mark_get_rarer() {
        let took = millis(100);
        let mut core = Core::with_catalog(1);
        let (mut now, mut pauses) = (secs(1), Vec::new());
        for _ in 0..6 {
            assert!(core.check(now));
            let mark = CatalogMark::default();
            core.checked(now, 1, took, CatalogChange::SameSchema(mark));
            let pause = core.state.check_retry_after(now, &key()).unwrap();
            assert!(!core.check(now + pause - millis(1)));
            now += pause;
            pauses.push(pause.as_secs());
        }
        assert_eq!(pauses, [5, 10, 20, 40, 60, 60]);

        assert!(core.check(now));
        let change = CatalogChange::Reloaded(catalog(2).into());
        core.checked(now, 1, took, change);
        assert!(core.check(now));
    }

    /// A look that fails changes nothing for the requests: they keep the catalog, and the
    /// connection isn't backed off. The next look waits.
    #[test]
    fn a_look_that_fails_keeps_the_catalog() {
        let mut core = Core::with_catalog(1);
        let mut now = secs(1);
        for delay in [5, 10, 20, 40, 60, 60] {
            assert!(core.check(now));
            core.checked(now, 1, millis(1), CatalogChange::Unknown);
            assert_eq!(core.catalog(now).unwrap().revision, 1);
            assert!(!core.check(now + secs(delay) - millis(1)));
            now += secs(delay);
        }
        // Nothing looks at a connection that is backed off for another reason.
        core.connection_result(now, FINGERPRINT, Err(connection_failed()));
        assert!(!core.check(now));
        let retry = core.state.check_retry_after(now, &key()).unwrap();
        assert!(core.check(now + retry));
    }

    /// Without a mark, e.g. because the role may not read a catalog, nothing looks, as before.
    #[test]
    fn nothing_looks_without_a_mark() {
        let mut core = Core::new();
        let load = core.connect(START, FINGERPRINT).unwrap();
        let loaded = Event::CatalogLoaded {
            key: key(),
            load,
            result: Ok(LoadedCatalog {
                catalog: catalog(1),
                mark: None,
            }),
        };
        assert_eq!(core.step(START, loaded), []);
        assert!(!core.check(secs(1)));
        assert_eq!(core.state.check_retry_after(secs(1), &key()), None);
        assert_eq!(core.revision(), Some(1));
    }

    /// Settings that change during a look drop the connection, and with it the pools that the look
    /// may have created again.
    #[test]
    fn a_look_at_a_dropped_connection_drops_its_pools() {
        let mut core = Core::with_catalog(1);
        assert!(core.check(secs(1)));
        core.step(secs(1) + POOL_IDLE_TIMEOUT, Event::Timer);
        let checked = Event::CatalogChecked {
            key: key(),
            revision: 1,
            took: millis(1),
            change: CatalogChange::Unknown,
        };
        let returned = secs(2) + POOL_IDLE_TIMEOUT;
        let effects = core.step(returned, checked);
        assert_eq!(effects, [Effect::DropConnection { key: key() }]);
        // The catalog is still there, and once the user is back, its schema can be looked at.
        assert!(core.check(returned + secs(60)));
        let change = CatalogChange::Reloaded(catalog(2).into());
        core.checked(returned + secs(61), 1, secs(1), change);
        assert_eq!(core.revision(), Some(2));
    }
}
