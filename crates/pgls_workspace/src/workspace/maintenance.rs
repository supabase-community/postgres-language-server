//! What a long-lived client, i.e. the language server, needs to keep what it shows up to date with the
//! databases: which version of a schema it is from, and the work that brings a schema back that
//! couldn't be loaded. The workspace decides all of it, the client only runs the jobs and checks its
//! files again when the version of their schema changes.
//!
//! None of it is a request of the workspace's protocol: a client in another process can't be woken.

use std::time::Duration;

/// Tells the databases of the settings apart. Two settings with other credentials are two databases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DatabaseId(pub u64);

/// What a result knows of its database's schema. A result is outdated once the database has another
/// version: its schema may have changed, or it is available and wasn't when the result was made. A
/// later version is a greater number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SchemaVersion {
    pub database: DatabaseId,
    pub version: u64,
}

/// The schema of a database now, see [`Driver::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SchemaState {
    pub schema: SchemaVersion,
    /// Whether it had no other version since a request first asked for one. If it had, a result
    /// that a client got before it knew the database can be outdated.
    pub is_first: bool,
    /// Whether the last load failed. Requests that need the schema have nothing new then, but an
    /// early answer gets what it left out.
    pub is_failed: bool,
}

/// Called when [`Driver::poll`] may have something new, on any thread and often. It must not call the
/// workspace.
pub type OnChange = Box<dyn Fn() + Send + Sync>;

/// The connection of a client to the maintenance of the databases. Dropping it ends it.
pub trait Driver: Send {
    /// Sets the databases whose schemas the client uses. Only those are retried, and those that an
    /// early answer waits for.
    fn set_interest(&mut self, databases: &[DatabaseId]);

    /// The user opened, saved or edited a file that uses `database`. If a request had to do without its
    /// schema, it is tried again although its retries ended. Otherwise a job looks whether the schema
    /// changed since it was loaded, e.g. by a migration that ran outside of the editor. Calls
    /// [`OnChange`] unless that was asked for already.
    ///
    /// Cost: O(settings), a handful, for each edit.
    fn recheck(&self, database: DatabaseId);

    /// The state of the databases of [`Self::set_interest`], and the work that is due.
    ///
    /// Cost: O(settings²) at worst, a handful of settings.
    fn poll(&self) -> Plan;
}

/// See [`Driver::poll`].
#[derive(Default)]
pub struct Plan {
    pub schemas: Vec<SchemaState>,
    /// Why logins were rejected, and how to try again, to show to the user.
    pub rejected_logins: Vec<String>,
    /// The work to do, each on a thread that may block.
    pub jobs: Vec<Job>,
    /// When to poll again, also if nothing changes.
    pub wake_after: Option<Duration>,
}

/// Loads a schema that a request had to do without, or looks whether one changed and loads it again. At
/// most one of each of a database is in flight for all clients. Dropping it without running it lets the next poll plan it again.
pub struct Job(Box<dyn FnOnce() + Send>);

impl Job {
    #[cfg(feature = "db")]
    pub(crate) fn new(run: impl FnOnce() + Send + 'static) -> Self {
        Self(Box::new(run))
    }

    pub fn run(self) {
        (self.0)();
    }
}
