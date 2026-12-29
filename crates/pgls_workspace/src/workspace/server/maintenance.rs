//! The workspace's side of [`crate::workspace::maintenance`]. The core decides what is due, see
//! [`super::catalogs::Catalogs::next_retry`].

use std::{collections::HashSet, sync::Arc, time::Duration};

use parking_lot::Mutex;
use pgls_catalog::{CatalogMark, Snapshot};

use super::{
    Acquisition, ConnectionKey, WorkspaceServer,
    catalogs::{CatalogStatus, Looked},
    unavailable_message,
};
use crate::workspace::maintenance::{
    DatabaseId, Driver, Job, OnChange, Plan, SchemaState, SchemaVersion,
};
use crate::{WorkspaceError, diagnostics::DatabaseConnectionError, settings::DatabaseSettings};

/// The clients that keep what they show up to date, one per session of the language server.
#[derive(Default)]
pub(super) struct Clients(Mutex<Vec<Arc<OnChange>>>);

impl Clients {
    /// Whether nobody looks for changes of the schemas, e.g. in the CLI.
    pub(super) fn is_empty(&self) -> bool {
        self.0.lock().is_empty()
    }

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

/// Ends a look when it panicked or was dropped before it ran.
struct EndLook {
    workspace: Arc<WorkspaceServer>,
    key: ConnectionKey,
}

impl Drop for EndLook {
    fn drop(&mut self) {
        let mut state = self.workspace.state.lock();
        state.catalogs_mut().abort_look(&self.key);
        drop(state);
        self.workspace.clients.wake();
    }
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

    /// Looks whether the schema of the database of `settings` changed since `catalog` was loaded, from
    /// the state `mark`, and loads it again if so. Meanwhile requests get `catalog`. They
    /// don't lose it by a look that fails.
    fn look(
        &self,
        settings: &DatabaseSettings,
        key: &ConnectionKey,
        catalog: &Arc<Snapshot>,
        mark: &CatalogMark,
    ) {
        let started = self.now();
        let looked = self.with_connection(settings, started, || {
            let looked = self.database.pools(settings).and_then(|pools| match pools {
                Some(pools) => self.database.look(&pools, catalog, mark),
                None => Err(WorkspaceError::runtime("The database can't be used.")),
            });
            #[cfg(feature = "testing")]
            let looked = match &self.database.simulated {
                Some(simulated) => simulated.look(settings, catalog, mark),
                None => looked,
            };
            Some(looked.map_err(Self::look_error))
        });
        let looked = match looked {
            Some(Ok(looked)) => looked,
            Some(Err(error)) => {
                tracing::debug!("Couldn't look whether the database schema changed: {error}");
                Looked::Failed
            }
            // The connection is backed off.
            None => Looked::Failed,
        };
        let now = self.now();
        let took = now.saturating_sub(started);
        let mut state = self.state.lock();
        (state.catalogs_mut()).end_look(now, key, catalog, looked, took);
    }

    /// What the `error` of a look says about the connection: only a rejected login holds back the
    /// requests. A look also times out behind the lock of a migration, on a database that works.
    fn look_error(error: WorkspaceError) -> WorkspaceError {
        match error {
            WorkspaceError::DatabaseConnectionError(error) if !error.is_rejected_login() => {
                WorkspaceError::DatabaseConnectionError(DatabaseConnectionError {
                    connection_failure: false,
                    refused: false,
                    ..error
                })
            }
            error => error,
        }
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

impl Plan {
    /// Whether what starts at `at` is due at `now`. Otherwise the client polls again then.
    fn is_due(&mut self, at: Duration, now: Duration) -> bool {
        let wait = at.saturating_sub(now);
        if wait.is_zero() {
            return true;
        }
        self.wake_after = Some(self.wake_after.map_or(wait, |first| first.min(wait)));
        false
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
            // Drops a catalog that nobody used for too long first.
            let mut state = self.workspace.lock_state(self.workspace.now());
            let is_new = state.catalogs_mut().recheck(&key);
            drop(state);
            if is_new {
                self.workspace.clients.wake();
            }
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
            let look = state
                .catalogs_mut()
                .next_look(&key, now)
                .filter(|_| is_used);
            if let Some(at) = look
                && plan.is_due(at, now)
                && let Some((catalog, mark)) = state.catalogs_mut().start_look(&key)
            {
                let end = EndLook {
                    workspace: Arc::clone(&self.workspace),
                    key: key.clone(),
                };
                let settings = settings.clone();
                plan.jobs.push(Job::new(move || {
                    end.workspace.look(&settings, &end.key, &catalog, &mark);
                }));
            }
            let retry = state.catalogs_mut().next_retry(&key, now);
            if !retry.is_some_and(|at| plan.is_due(at, now)) {
                continue;
            }
            state.catalogs_mut().set_retrying(&key, true);
            let end = EndRetry {
                workspace: Arc::clone(&self.workspace),
                key,
            };
            plan.jobs.push(Job::new(move || {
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
        backoff::REJECTED_LOGIN_RETRY,
        catalogs::RETRIES_MAX,
        simulated::{Fault, Io, Recording, SimulatedDatabase},
        state::Event,
    };
    use super::*;
    use crate::features::diagnostics::PullFileDiagnosticsParams;
    use crate::workspace::{
        InvalidateSnapshotParams, OpenFileParams, SnapshotScope, UnregisterProjectFolderParams,
        Workspace,
    };
    use pgls_analyse::RuleCategories;
    use pgls_fs::PgLSPath;

    const BACKOFF: Duration = Duration::from_secs(5);
    const REFUSED: Duration = Duration::from_secs(2);
    const LOOK: Duration = Duration::from_secs(3);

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
            Self::with_schemas(test_db, fault, &[&[]]).await
        }

        /// Like [`Self::new`], with a database that can have each of `schemas`.
        async fn with_schemas(test_db: &PgPool, fault: Fault, schemas: &[&[&str]]) -> Self {
            let recording = Recording::record(test_db, schemas, Vec::new()).await;
            let clock = Clock::default();
            let backoff = BackoffDurations {
                initial: BACKOFF,
                max: BACKOFF,
                refused: REFUSED,
                look: LOOK,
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
            assert!(plan.jobs.is_empty(), "nothing is due");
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
        let retry = plan.jobs.pop().expect("a retry is due");
        assert!(
            world.driver.poll().jobs.is_empty(),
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
            let mut retries = world.driver.poll().jobs;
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

    /// Whether `catalog` is from after the migration of the tests below.
    fn is_migrated(catalog: &Snapshot) -> bool {
        catalog.tables.iter().any(|table| table.name == "migrated")
    }

    /// A migration outside of the editor is noticed when a client asks, at most once in a pause. The
    /// schema has a new version then, and not before the new one is there.
    #[pgls_test_utils::db_test]
    async fn a_migration_is_noticed_when_a_client_asks(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        // Without a poll, which starts a look that is due.
        let version = || (world.workspace.schema_version(&world.settings).unwrap()).version;
        let loaded = version();
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        let look = || {
            world.driver.recheck(id);
            let plan = world.driver.poll();
            let count = plan.jobs.len();
            plan.jobs.into_iter().for_each(Job::run);
            (count, plan.wake_after)
        };
        let has_table = || {
            let catalog = world.workspace.catalog(&world.settings, world.clock.now());
            is_migrated(&catalog.unwrap().unwrap())
        };

        world.database.migrate("db", 1);
        assert_eq!(world.version(), loaded, "nobody asked");
        assert_eq!(look(), (1, None));
        let migrated = version();
        assert_ne!(migrated, loaded);
        assert!(has_table());

        // The next one is in the pause, and looks when that ends.
        world.database.migrate("db", 0);
        assert_eq!(look(), (0, Some(LOOK)));
        world.clock.advance(LOOK);
        assert_eq!(look(), (1, None));
        assert_ne!(version(), migrated);
        assert!(!has_table());

        // Two changes in a row double the pause, and a look that finds none ends that.
        assert_eq!(look(), (0, Some(2 * LOOK)));
        world.clock.advance(2 * LOOK);
        let same = version();
        assert_eq!(look(), (1, None));
        assert_eq!(version(), same);
        assert_eq!(look(), (0, Some(LOOK)));
        assert_eq!(world.loads(), 1, "the looks don't take the catalog away");
    }

    /// A look that fails leaves the catalog, says nothing to the requests, and is repeated.
    #[pgls_test_utils::db_test]
    async fn a_look_that_fails_is_repeated(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        let loaded = world.version();
        world.database.migrate("db", 1);
        world.database.set_fault("db", Fault::TimedOut);
        world
            .driver
            .recheck(DatabaseId::from(&ConnectionKey::from(&world.settings)));
        for wait in [1, 2, 4].map(|factor| factor * LOOK) {
            let jobs = world.driver.poll().jobs;
            assert_eq!(jobs.len(), 1);
            jobs.into_iter().for_each(Job::run);
            assert!(world.request());
            assert_eq!(world.driver.poll().wake_after, Some(wait));
            assert_eq!(world.version(), loaded);
            world.clock.advance(wait);
        }
        world.database.set_fault("db", Fault::None);
        // One that never runs doesn't block the next.
        drop(world.driver.poll().jobs);
        world.driver.poll().jobs.into_iter().for_each(Job::run);
        assert_ne!(world.version(), loaded);
        assert_eq!(world.driver.poll().wake_after, None);
    }

    /// A login that is rejected in the background counts like any other: nothing logs in again for ten
    /// minutes, or the server may ban the address. Requests keep the catalog.
    #[pgls_test_utils::db_test]
    async fn a_look_does_not_repeat_a_rejected_login(test_db: PgPool) {
        let world = World::new(&test_db, Fault::None).await;
        assert!(world.request());
        world.database.set_fault("db", Fault::Rejected);
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&looks);
        world.database.set_hook(move |io| {
            counted.fetch_add(usize::from(matches!(io, Io::Look(_))), Ordering::Relaxed);
        });
        world.driver.recheck(id);
        world.driver.poll().jobs.into_iter().for_each(Job::run);

        let plan = world.driver.poll();
        assert_eq!(plan.rejected_logins.len(), 1);
        assert_eq!(plan.wake_after, Some(REJECTED_LOGIN_RETRY));
        world
            .clock
            .advance(REJECTED_LOGIN_RETRY - Duration::from_millis(1));
        world.driver.recheck(id);
        assert!(world.driver.poll().jobs.is_empty());
        assert!(world.request());
        assert_eq!(looks.load(Ordering::Relaxed), 1);

        // The password is right again.
        world.database.set_fault("db", Fault::None);
        world.clock.advance(Duration::from_millis(1));
        world.driver.poll().jobs.into_iter().for_each(Job::run);
        assert_eq!(looks.load(Ordering::Relaxed), 2);
        assert!(world.driver.poll().rejected_logins.is_empty());
    }

    /// Seed 7007 of the seeded walks with faults: the settings stop using a database before the look at
    /// it runs. That uses the connection once more, but doesn't keep it.
    #[pgls_test_utils::db_test]
    async fn a_look_keeps_no_connection_that_no_settings_use(test_db: PgPool) {
        for fault in [Fault::None, Fault::TimedOut] {
            let world = World::new(&test_db, Fault::None).await;
            assert!(world.request());
            world.database.set_fault("db", fault);
            let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
            world.driver.recheck(id);
            let jobs = world.driver.poll().jobs;
            assert_eq!(jobs.len(), 1);
            world
                .workspace
                .unregister_project_folder(UnregisterProjectFolderParams {
                    path: PgLSPath::new("db"),
                })
                .unwrap();
            jobs.into_iter().for_each(Job::run);
            assert_eq!(world.workspace.state.lock().connection_count(), 0);
        }
    }

    /// A migration while nobody used the schema for so long that it was dropped: a client that asks
    /// loads it again, and what was found with the old one is outdated. So it is if a request loads it.
    #[pgls_test_utils::db_test]
    async fn a_migration_is_noticed_after_the_catalog_was_dropped(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        let has_table = || {
            let catalog = world.workspace.catalog(&world.settings, world.clock.now());
            is_migrated(&catalog.unwrap().unwrap())
        };
        let mut last = world.version();
        for (loads, schema, asks) in [(2, 1, true), (3, 0, false)] {
            world.database.migrate("db", schema);
            world.clock.advance(Duration::from_secs(60 * 60));
            assert_eq!(world.version(), last, "nobody asked");
            if asks {
                world.driver.recheck(id);
                let jobs = world.driver.poll().jobs;
                assert_eq!(jobs.len(), 1);
                jobs.into_iter().for_each(Job::run);
            } else {
                assert!(world.request());
            }
            assert_eq!(world.loads(), loads);
            assert_eq!(has_table(), schema == 1);
            // The load may be from before the client asked, so a look may follow.
            for job in world.driver.poll().jobs {
                job.run();
            }
            let version = world.version();
            assert_ne!(version, last);
            last = version;
        }
    }

    /// The catalog is dropped while a look at it runs, which finds a migration but can't install it: the
    /// next poll loads the schema.
    #[pgls_test_utils::db_test]
    async fn a_look_that_outlasts_its_catalog_is_repeated(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        let before = world.version();
        world.database.migrate("db", 1);
        world
            .driver
            .recheck(DatabaseId::from(&ConnectionKey::from(&world.settings)));
        let look = world.driver.poll().jobs.pop().expect("a look");
        world.clock.advance(Duration::from_secs(60 * 60));
        look.run();
        for job in world.driver.poll().jobs {
            job.run();
        }
        assert_eq!(world.loads(), 2);
        assert_ne!(
            (world.workspace.schema_version(&world.settings).unwrap()).version,
            before
        );
    }

    /// A role that may not read what tells a change: nothing looks, but a save after the catalog was
    /// dropped still loads it.
    #[pgls_test_utils::db_test]
    async fn a_save_loads_a_dropped_catalog_without_a_mark(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        world.database.hide_marks();
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        // An opened file asks before the catalog is there.
        world.version();
        world.driver.recheck(id);
        assert!(world.request());
        world.driver.recheck(id);
        let before = world.version();

        world.database.migrate("db", 1);
        world.clock.advance(Duration::from_secs(60 * 60));
        let wakes = world.wakes.load(Ordering::Relaxed);
        world.driver.recheck(id);
        assert!(world.wakes.load(Ordering::Relaxed) > wakes);
        let jobs = world.driver.poll().jobs;
        assert_eq!(jobs.len(), 1);
        jobs.into_iter().for_each(Job::run);
        assert_ne!(world.version(), before);
    }

    /// A migration that leaves the schema as it was causes a load, but makes nothing outdated. The next
    /// look compares with the state after it.
    #[pgls_test_utils::db_test]
    async fn a_reload_of_the_same_schema_keeps_its_version(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table t ()", "drop table t"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        let version = || (world.workspace.schema_version(&world.settings).unwrap()).version;
        let loaded = version();
        world.database.migrate("db", 1);
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        for pause in [LOOK, LOOK] {
            world.driver.recheck(id);
            world.driver.poll().jobs.into_iter().for_each(Job::run);
            assert_eq!(version(), loaded);
            world.driver.recheck(id);
            // Twice as long if the second look found a change again.
            assert_eq!(world.driver.poll().wake_after, Some(pause));
            world.clock.advance(pause);
        }
    }

    /// Typing asks for a look at each key. Only the first one wakes the clients until the look ran.
    #[pgls_test_utils::db_test]
    async fn a_look_that_is_asked_for_already_wakes_nobody(test_db: PgPool) {
        let world = World::new(&test_db, Fault::None).await;
        assert!(world.request());
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        let wakes = || world.wakes.load(Ordering::Relaxed);
        for _ in 0..2 {
            let before = wakes();
            for _ in 0..10 {
                world.driver.recheck(id);
            }
            assert_eq!(wakes(), before + 1);
            world.driver.poll().jobs.into_iter().for_each(Job::run);
            world.clock.advance(LOOK);
        }
    }

    /// A look that a statement in the editor overtakes doesn't bring its older schema back.
    #[pgls_test_utils::db_test]
    async fn a_look_does_not_replace_a_newer_catalog(test_db: PgPool) {
        let schemas: [&[&str]; 3] = [
            &[],
            &["create table older ()"],
            &["create table migrated ()"],
        ];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        assert!(world.request());
        world.database.migrate("db", 1);
        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        world.driver.recheck(id);
        let (database, workspace) = (
            Arc::downgrade(&world.database),
            Arc::downgrade(&world.workspace),
        );
        let settings = world.settings.clone();
        world.database.set_hook(move |io| {
            if !matches!(io, Io::Look(_)) {
                return;
            }
            let (database, workspace) = (database.upgrade().unwrap(), workspace.upgrade().unwrap());
            database.migrate("db", 2);
            let key = ConnectionKey::from(&settings);
            let now = workspace.now();
            let changed = Event::SchemaMayHaveChanged { key };
            workspace.step(&mut workspace.state.lock(), now, changed);
            let acquired = workspace.acquire_catalog(&settings, now);
            assert!(matches!(acquired, Acquisition::Ready(_)));
        });
        world.driver.poll().jobs.into_iter().for_each(Job::run);
        let catalog = world.workspace.catalog(&world.settings, world.clock.now());
        assert!(is_migrated(&catalog.unwrap().unwrap()));
    }

    /// A migration and a save while the schema loads: the load may have read the schema before the
    /// migration, so its end doesn't answer the save.
    #[pgls_test_utils::db_test]
    async fn a_save_during_a_load_still_looks(test_db: PgPool) {
        let schemas: [&[&str]; 2] = [&[], &["create table migrated ()"]];
        let world = World::with_schemas(&test_db, Fault::None, &schemas).await;
        // The file is known before the load.
        world.version();
        let (database, workspace) = (
            Arc::downgrade(&world.database),
            Arc::downgrade(&world.workspace),
        );
        let key = ConnectionKey::from(&world.settings);
        world.database.set_hook(move |io| {
            if matches!(io, Io::LoadCatalog(_)) {
                database.upgrade().unwrap().migrate("db", 1);
                let workspace = workspace.upgrade().unwrap();
                let _ = workspace.state.lock().catalogs_mut().recheck(&key);
            }
        });
        assert!(world.request());
        world.driver.poll().jobs.into_iter().for_each(Job::run);
        let catalog = world.workspace.catalog(&world.settings, world.clock.now());
        assert!(is_migrated(&catalog.unwrap().unwrap()));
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
                for retry in world.driver.poll().jobs {
                    count += 1;
                    assert!(count <= RETRIES_MAX, "the retries never end");
                    retry.run();
                }
            }
            count
        };
        assert_eq!(retries(), RETRIES_MAX);
        world.clock.advance(BACKOFF);
        assert!(world.driver.poll().jobs.is_empty());

        let id = DatabaseId::from(&ConnectionKey::from(&world.settings));
        world.driver.recheck(id);
        let plan = world.driver.poll();
        assert_eq!(plan.jobs.len(), 1);
        drop(plan);
        assert_eq!(world.driver.poll().jobs.len(), 1);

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
        assert_eq!(plan.jobs.len(), 1);
        for retry in plan.jobs {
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
        for retry in world.driver.poll().jobs {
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
        assert!(world.driver.poll().jobs.is_empty());
        assert!(!world.request());
        world.clock.advance(BACKOFF);
        world.driver.set_interest(&[]);
        let plan = world.driver.poll();
        assert!(plan.schemas.is_empty() && plan.jobs.is_empty());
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
