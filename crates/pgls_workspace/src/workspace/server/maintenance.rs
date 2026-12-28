//! The workspace's side of [`crate::workspace::maintenance`]. The core decides what is due, see
//! [`super::catalogs::Catalogs::next_retry`].

use std::{collections::HashSet, sync::Arc};

use parking_lot::Mutex;

use super::{
    Acquisition, ConnectionKey, WorkspaceServer, catalogs::CatalogStatus, unavailable_message,
};
use crate::settings::DatabaseSettings;
use crate::workspace::maintenance::{
    DatabaseId, Driver, OnChange, Plan, Retry, SchemaState, SchemaVersion,
};

/// The clients that keep what they show up to date, one per session of the language server.
#[derive(Default)]
pub(super) struct Clients(Mutex<Vec<Arc<OnChange>>>);

impl Clients {
    /// Wakes the clients. The state must not be locked, so that none of them waits for it.
    pub(super) fn wake(&self) {
        let clients = self.0.lock().clone();
        for on_change in clients {
            on_change();
        }
    }
}

struct Client {
    workspace: Arc<WorkspaceServer>,
    on_change: Arc<OnChange>,
    interest: HashSet<DatabaseId>,
}

/// Ends a retry when it returned, panicked or was dropped before it ran.
struct EndRetry {
    workspace: Arc<WorkspaceServer>,
    key: ConnectionKey,
}

impl Drop for EndRetry {
    fn drop(&mut self) {
        let mut state = self.workspace.state.lock();
        state.catalogs_mut().set_retrying(&self.key, false);
        drop(state);
        self.workspace.clients.wake();
    }
}

impl WorkspaceServer {
    pub(super) fn connect_client(self: Arc<Self>, on_change: OnChange) -> Box<dyn Driver> {
        let on_change = Arc::new(on_change);
        self.clients.0.lock().push(Arc::clone(&on_change));
        Box::new(Client {
            workspace: self,
            on_change,
            interest: HashSet::new(),
        })
    }

    /// The version of the schema of the database of `settings` now, if they use one.
    pub(super) fn schema_version(&self, settings: &DatabaseSettings) -> Option<SchemaVersion> {
        settings.enable_connection.then(|| {
            let key = ConnectionKey::from(settings);
            SchemaVersion {
                database: DatabaseId::from(&key),
                version: self.state.lock().catalogs_mut().schema_version(&key),
            }
        })
    }
}

impl Client {
    /// The settings of the databases in use for which `is_wanted`, each once.
    fn databases(
        &self,
        is_wanted: impl Fn(DatabaseId) -> bool,
    ) -> Vec<(DatabaseId, ConnectionKey, DatabaseSettings)> {
        let mut databases: Vec<(DatabaseId, ConnectionKey, DatabaseSettings)> = Vec::new();
        for settings in self.workspace.settings().every_settings() {
            if !settings.db.enable_connection {
                continue;
            }
            let key = ConnectionKey::from(&settings.db);
            let id = DatabaseId::from(&key);
            if is_wanted(id) && databases.iter().all(|(other, ..)| *other != id) {
                databases.push((id, key, settings.db.clone()));
            }
        }
        databases
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let mut clients = self.workspace.clients.0.lock();
        clients.retain(|on_change| !Arc::ptr_eq(on_change, &self.on_change));
    }
}

impl Driver for Client {
    fn set_interest(&mut self, databases: &[DatabaseId]) {
        self.interest = databases.iter().copied().collect();
    }

    fn recheck(&self, database: DatabaseId) {
        for (_, key, _) in self.databases(|id| id == database) {
            self.workspace.state.lock().catalogs_mut().recheck(&key);
        }
    }

    fn poll(&self) -> Plan {
        let mut plan = Plan::default();
        let databases = self.databases(|_| true);
        let now = self.workspace.now();
        let mut state = self.workspace.lock_state(now);
        for (database, key, settings) in databases {
            let is_used = self.interest.contains(&database);
            // The first check of a file asks for the catalog before the client knows its database.
            if !is_used && !state.catalogs_mut().is_answered_early(&key) {
                continue;
            }
            let schema = SchemaVersion {
                database,
                version: state.catalogs_mut().schema_version(&key),
            };
            if is_used {
                plan.schemas.push(SchemaState {
                    schema,
                    is_first: state.catalogs_mut().is_first_version(&key),
                    is_failed: state.catalogs_mut().is_failed(&key),
                });
            }
            if is_used
                && let CatalogStatus::Unavailable(error) = state.catalog(&key, now)
                && error.is_rejected_login()
            {
                plan.rejected_logins
                    .push(unavailable_message(&settings, &error));
            }
            let Some(at) = state.catalogs_mut().next_retry(&key, now) else {
                continue;
            };
            if at > now {
                let wait = at.saturating_sub(now);
                plan.wake_after = Some(plan.wake_after.map_or(wait, |first| first.min(wait)));
                continue;
            }
            state.catalogs_mut().set_retrying(&key, true);
            let end = EndRetry {
                workspace: Arc::clone(&self.workspace),
                key,
            };
            plan.retries.push(Retry::new(move || {
                let workspace = &end.workspace;
                // A load that fails counts as this retry, not as a request that missed the schema.
                let acquired = workspace.load_or_wait(&settings, workspace.now());
                if !matches!(acquired, Acquisition::Ready(_)) {
                    // Also if nothing was loaded, e.g. as the connection failed meanwhile.
                    let mut state = workspace.state.lock();
                    state.catalogs_mut().end_early_answer(&end.key);
                }
            }));
        }
        drop(state);
        plan
    }
}

#[cfg(all(test, feature = "testing"))]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use sqlx::PgPool;

    use super::super::{
        BackoffDurations, Clock,
        catalogs::RETRIES_MAX,
        simulated::{Fault, Io, Recording, SimulatedDatabase},
        state::Event,
    };
    use super::*;
    use crate::features::diagnostics::PullFileDiagnosticsParams;
    use crate::workspace::{InvalidateSnapshotParams, OpenFileParams, SnapshotScope, Workspace};
    use pgls_analyse::RuleCategories;
    use pgls_fs::PgLSPath;

    const BACKOFF: Duration = Duration::from_secs(5);
    const REFUSED: Duration = Duration::from_secs(2);

    struct World {
        workspace: Arc<WorkspaceServer>,
        database: Arc<SimulatedDatabase>,
        clock: Clock,
        settings: DatabaseSettings,
        driver: Box<dyn Driver>,
        loads: Arc<AtomicUsize>,
        wakes: Arc<AtomicUsize>,
    }

    impl World {
        /// A client that uses a database, which is down if `fault` says so.
        async fn new(test_db: &PgPool, fault: Fault) -> Self {
            let recording = Recording::record(test_db, &[&[]], Vec::new()).await;
            let clock = Clock::default();
            let backoff = BackoffDurations {
                initial: BACKOFF,
                max: BACKOFF,
                refused: REFUSED,
            };
            let database = SimulatedDatabase::new(Arc::new(recording), backoff, clock.clone());
            let database = Arc::new(database);
            let loads = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&loads);
            database.set_hook(move |io| {
                counted.fetch_add(
                    usize::from(matches!(io, Io::LoadCatalog(_))),
                    Ordering::Relaxed,
                );
            });
            let workspace = Arc::new(WorkspaceServer::simulated(Arc::clone(&database)));
            let settings = DatabaseSettings {
                enable_connection: true,
                database: "db".to_string(),
                ..Default::default()
            };
            workspace.state.lock().use_database(&settings);
            database.set_fault("db", fault);
            let wakes = Arc::new(AtomicUsize::new(0));
            let woken = Arc::clone(&wakes);
            let on_change = move || {
                woken.fetch_add(1, Ordering::Relaxed);
            };
            let mut driver = Arc::clone(&workspace)
                .maintenance(Box::new(on_change))
                .unwrap();
            driver.set_interest(&[DatabaseId::from(&ConnectionKey::from(&settings))]);
            Self {
                workspace,
                database,
                clock,
                settings,
                driver,
                loads,
                wakes,
            }
        }

        fn request(&self) -> bool {
            let acquired = self
                .workspace
                .acquire_catalog(&self.settings, self.clock.now());
            matches!(acquired, Acquisition::Ready(_))
        }

        fn request_early(&self) -> (Acquisition, bool) {
            let settings = self.workspace.settings();
            let settings = settings.every_settings().next().unwrap();
            self.workspace
                .request_early_catalog(settings, self.clock.now())
        }

        fn version(&self) -> u64 {
            let plan = self.driver.poll();
            assert!(plan.retries.is_empty(), "nothing is due");
            plan.schemas[0].schema.version
        }

        fn loads(&self) -> usize {
            self.loads.load(Ordering::Relaxed)
        }
    }

    /// A schema that a request had to do without is loaded again when the backoff ends, without
    /// another request, and has a new version then. Not before, and not once it is there.
    #[pgls_test_utils::db_test]
    async fn a_missed_schema_is_loaded_when_the_database_is_back(test_db: PgPool) {
        let world = World::new(&test_db, Fault::TimedOut).await;
        let before = world.version();
        assert!(!world.request());
        assert!(world.wakes.load(Ordering::Relaxed) > 0);
        assert_eq!(world.version(), before);
        assert!(world.driver.poll().schemas[0].is_first);
        assert_eq!(world.driver.poll().wake_after, Some(BACKOFF));

        world.database.set_fault("db", Fault::None);
        world.clock.advance(BACKOFF);
        let mut plan = world.driver.poll();
        let retry = plan.retries.pop().expect("a retry is due");
        assert!(
            world.driver.poll().retries.is_empty(),
            "a second retry in flight"
        );
        retry.run();
        assert_eq!(world.loads(), 2);
        let after = world.version();
        assert_ne!(after, before);
        assert!(!world.driver.poll().schemas[0].is_first);
        assert_eq!(world.driver.poll().wake_after, None);

        // What finds the schema doesn't change it.
        assert!(world.request());
        assert_eq!(world.version(), after);
    }

    /// A database that refuses the connection, e.g. one that starts after the editor, is retried every
    /// 2 seconds for as long as a client uses it. If it then doesn't answer, the other retries begin.
    #[pgls_test_utils::db_test]
    async fn a_refused_connection_is_retried_until_the_database_starts(test_db: PgPool) {
        let mut world = World::new(&test_db, Fault::Refused).await;
        assert!(!world.request());
        let retry = |world: &World| {
            let wait = world.driver.poll().wake_after.expect("a retry");
            world.clock.advance(wait);
            let mut retries = world.driver.poll().retries;
            retries.pop().expect("a retry is due").run();
            assert!(retries.is_empty());
            wait
        };
        for _ in 0..10 * RETRIES_MAX {
            assert_eq!(retry(&world), REFUSED);
        }
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        world.driver.set_interest(&[]);
        assert_eq!(world.driver.poll().wake_after, None);
        world.driver.set_interest(&[id]);

        world.database.set_fault("db", Fault::TimedOut);
        assert_eq!(retry(&world), REFUSED);
        for _ in 0..RETRIES_MAX {
            assert_eq!(retry(&world), BACKOFF);
        }
        assert_eq!(world.driver.poll().wake_after, None);

        world.database.set_fault("db", Fault::Refused);
        world.clock.advance(BACKOFF);
        assert!(!world.request());
        let before = world.version();
        world.database.set_fault("db", Fault::None);
        assert_eq!(retry(&world), REFUSED);
        assert_ne!(world.version(), before);
    }

    /// Any request that loads a missed schema gives it a new version, e.g. a completion.
    #[pgls_test_utils::db_test]
    async fn a_request_brings_a_missed_schema_back(test_db: PgPool) {
        let world = World::new(&test_db, Fault::TimedOut).await;
        assert!(!world.request());
        let before = world.version();
        world.database.set_fault("db", Fault::None);
        world.clock.advance(BACKOFF);
        assert!(world.request());
        assert_ne!(world.version(), before);
        assert_eq!(world.driver.poll().wake_after, None);
    }

    /// A database that stays down is retried [`RETRIES_MAX`] times, and again after a request that
    /// misses the schema or a recheck. A retry that is dropped before it runs doesn't block others.
    #[pgls_test_utils::db_test]
    async fn the_retries_of_a_database_end(test_db: PgPool) {
        let world = World::new(&test_db, Fault::TimedOut).await;
        assert!(!world.request());
        let retries = || {
            let mut count = 0;
            while let Some(wait) = world.driver.poll().wake_after {
                world.clock.advance(wait);
                for retry in world.driver.poll().retries {
                    count += 1;
                    assert!(count <= RETRIES_MAX, "the retries never end");
                    retry.run();
                }
            }
            count
        };
        assert_eq!(retries(), RETRIES_MAX);
        world.clock.advance(BACKOFF);
        assert!(world.driver.poll().retries.is_empty());

        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        world.driver.recheck(id);
        let plan = world.driver.poll();
        assert_eq!(plan.retries.len(), 1);
        drop(plan);
        assert_eq!(world.driver.poll().retries.len(), 1);

        assert!(!world.request());
        assert_eq!(retries(), RETRIES_MAX);
    }

    /// An early answer asks for the schema at once, also before the client knows the database of its
    /// file, and is outdated once it's there.
    #[pgls_test_utils::db_test]
    async fn an_early_answer_loads_the_schema(test_db: PgPool) {
        let mut world = World::new(&test_db, Fault::None).await;
        let before = world.version();
        let (acquired, is_early) = world.request_early();
        assert!(is_early && matches!(acquired, Acquisition::Loading));
        assert_eq!(world.loads(), 0, "it waited for the load");

        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        world.driver.set_interest(&[]);
        let plan = world.driver.poll();
        assert!(plan.schemas.is_empty());
        assert_eq!(plan.retries.len(), 1);
        for retry in plan.retries {
            retry.run();
        }
        world.driver.set_interest(&[id]);
        assert_ne!(world.version(), before);
        let (acquired, is_early) = world.request_early();
        assert!(!is_early && matches!(acquired, Acquisition::Ready(_)));
        assert_eq!(world.loads(), 1);
    }

    /// A load that fails ends an early answer too, so that its client asks again and gets what was
    /// left out. That answer is complete, and doesn't cause the next one.
    #[pgls_test_utils::db_test]
    async fn a_failed_load_ends_an_early_answer(test_db: PgPool) {
        let world = World::new(&test_db, Fault::TimedOut).await;
        let before = world.version();
        assert!(world.request_early().1);
        for retry in world.driver.poll().retries {
            retry.run();
        }
        let failed = world.version();
        assert_ne!(failed, before);
        assert!(world.driver.poll().schemas[0].is_failed);

        let (acquired, is_early) = world.request_early();
        assert!(!is_early && matches!(acquired, Acquisition::BackedOff(_)));
        world.clock.advance(BACKOFF);
        assert!(!world.request_early().1);
        assert_eq!(world.driver.poll().schemas[0].schema.version, failed);
    }

    /// The time that a pull waited for the schema is told apart from the time of its analysis.
    #[pgls_test_utils::db_test]
    async fn a_pull_tells_how_long_it_waited(test_db: PgPool) {
        const LOAD: Duration = Duration::from_secs(3);
        let world = World::new(&test_db, Fault::None).await;
        let clock = world.clock.clone();
        world.database.set_hook(move |_| clock.advance(LOAD));
        let project_key = world.workspace.state.lock().use_database(&world.settings);
        let path = PgLSPath::new("db/a.sql");
        world
            .workspace
            .open_file(OpenFileParams {
                project_key,
                path: path.clone(),
                content: "select 1;".to_string(),
                version: 1,
            })
            .unwrap();
        let waited = || {
            let params = PullFileDiagnosticsParams {
                project_key,
                path: path.clone(),
                categories: RuleCategories::all(),
                max_diagnostics: u32::MAX,
                only: Vec::new(),
                skip: Vec::new(),
            };
            world
                .workspace
                .pull_file_diagnostics(params)
                .unwrap()
                .waited
        };
        assert_eq!(waited(), LOAD);
        assert_eq!(waited(), Duration::ZERO, "the schema is loaded");
    }

    /// Databases that no client uses aren't retried, nor are those without a missed schema.
    #[pgls_test_utils::db_test]
    async fn only_used_databases_are_retried(test_db: PgPool) {
        let mut world = World::new(&test_db, Fault::TimedOut).await;
        assert!(world.driver.poll().retries.is_empty());
        assert!(!world.request());
        world.clock.advance(BACKOFF);
        world.driver.set_interest(&[]);
        let plan = world.driver.poll();
        assert!(plan.schemas.is_empty() && plan.retries.is_empty());
    }

    /// Every client learns of a schema change, also of one made by the statement of another one,
    /// and also if the connection was idle for so long that nothing of it was kept.
    #[pgls_test_utils::db_test]
    async fn a_schema_change_has_a_new_version(test_db: PgPool) {
        let world = World::new(&test_db, Fault::None).await;
        assert!(world.request());
        let loaded = world.version();
        world.clock.advance(Duration::from_secs(60 * 60));
        assert_eq!(world.version(), loaded, "an idle schema doesn't change");

        let key = ConnectionKey::from(&DatabaseSettings {
            username: "another".to_string(),
            ..world.settings.clone()
        });
        let changed = Event::SchemaMayHaveChanged { key };
        let now = world.clock.now();
        let mut state = world.workspace.state.lock();
        world.workspace.step(&mut state, now, changed);
        drop(state);
        let changed = world.version();
        assert_ne!(changed, loaded);

        let wakes = world.wakes.load(Ordering::Relaxed);
        world
            .workspace
            .invalidate_snapshot(InvalidateSnapshotParams {
                scope: SnapshotScope::All,
            })
            .unwrap();
        assert!(world.wakes.load(Ordering::Relaxed) > wakes);
        assert_ne!(world.version(), changed);
    }
}
