//! How long a request waits for the catalog of the database while it loads.
//!
//! A load takes seconds for a large schema or a slow network, and as long as the connection
//! timeout if the database doesn't answer. The CLI waits for it, since it reports once. In the
//! language server, it depends on whether the client gets a better answer later:
//!
//! - What the server refreshes once the catalog is there, like diagnostics, is answered at once
//!   with what is known without it ([`without_waiting`]).
//! - What a user asks for and nothing refreshes, like completions, waits like the CLI: an answer
//!   without the catalog would stay until the next keystroke ([`unless_outdated`]).
//!
//! After a schema change, there is the catalog from before it. Both wait for the new one for a
//! moment only (`RELOAD_WAIT_MAX`), then answer with the old one and say so.
//!
//! Like [`crate::cancellation`], this is a property of the thread that runs the request: the
//! language server runs the workspace in its own process, and the requests of the CLI that reach
//! the same workspace through a transport still wait.

use std::cell::Cell;
use std::time::Duration;

/// What a request does about a catalog that isn't loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatalogWait {
    /// Loads it, or waits until another request did.
    Load,
    /// Like [`Self::Load`], unless there is one from before a schema change.
    UnlessOutdated,
    /// Answers without it.
    Never,
}

thread_local! {
    static CATALOG_WAIT: Cell<CatalogWait> = const { Cell::new(CatalogWait::Load) };
    /// How long the requests of this thread waited in all, see [`measure`].
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn with<T>(wait: CatalogWait, f: impl FnOnce() -> T) -> T {
    struct Restore(CatalogWait);

    impl Drop for Restore {
        fn drop(&mut self) {
            CATALOG_WAIT.set(self.0);
        }
    }

    let _restore = Restore(CATALOG_WAIT.replace(wait));
    f()
}

/// Runs `f` on this thread so that the requests it makes don't wait for a catalog that isn't
/// loaded, and don't load it either: the caller does, with
/// [`crate::Workspace::check_database_connection`], which waits. Until then, a request
/// answers without the catalog and says so, see
/// [`crate::features::diagnostics::PullDiagnosticsResult::provisional`] and
/// [`crate::diagnostics::DatabaseConnectionError::is_loading`].
pub fn without_waiting<T>(f: impl FnOnce() -> T) -> T {
    with(CatalogWait::Never, f)
}

/// Runs `f` on this thread so that the requests it makes wait for the first load of a catalog, but
/// answer with the one from before a schema change if the new one takes long. Such an answer is
/// provisional. The caller has to see to it that the new one is loaded.
pub fn unless_outdated<T>(f: impl FnOnce() -> T) -> T {
    with(CatalogWait::UnlessOutdated, f)
}

/// Runs `f`, and returns how long the requests it made on this thread waited for a new catalog after
/// a schema change. That is part of how long they took, but says nothing about their work.
pub fn measure<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let before = WAITED.get();
    let result = f();
    (result, WAITED.get().saturating_sub(before))
}

/// The request this thread is running waited for `waited`, see [`measure`].
#[cfg(feature = "db")]
pub(crate) fn add_waited(waited: Duration) {
    WAITED.set(WAITED.get().saturating_add(waited));
}

/// What the request this thread is running does about a catalog that isn't loaded.
#[cfg(feature = "db")]
pub(crate) fn current() -> CatalogWait {
    CATALOG_WAIT.get()
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use super::{CatalogWait, current, unless_outdated, without_waiting};

    #[test]
    fn only_the_requests_inside_wait_differently() {
        assert_eq!(current(), CatalogWait::Load);
        without_waiting(|| {
            assert_eq!(current(), CatalogWait::Never);
            unless_outdated(|| assert_eq!(current(), CatalogWait::UnlessOutdated));
            assert_eq!(current(), CatalogWait::Never);
        });
        assert_eq!(current(), CatalogWait::Load);
        let panicked = std::panic::catch_unwind(|| without_waiting(|| panic!("a request")));
        assert!(panicked.is_err());
        assert_eq!(current(), CatalogWait::Load);
    }
}
