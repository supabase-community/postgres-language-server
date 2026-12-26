//! Requests that don't wait for the catalog of the database while it loads.
//!
//! A load takes seconds for a large schema or a slow network, and as long as the connection
//! timeout if the database doesn't answer. The CLI waits for it, since it reports once. The language
//! server answers with what it knows without the catalog, loads the catalog in the background, and
//! refreshes the answer once it's there. After a schema change, it answers with the catalog from
//! before it, but waits for the new one for a moment first (`RELOAD_WAIT_MAX`).
//!
//! Like [`crate::cancellation`], this is a property of the thread that runs the request: the
//! language server runs the workspace in its own process, and the requests of the CLI that reach
//! the same workspace through a transport still wait.

use std::cell::Cell;

thread_local! {
    static WITHOUT_WAITING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `f` on this thread so that the requests it makes don't wait for a catalog that isn't
/// loaded, and don't load it either: the caller does, with
/// [`crate::Workspace::check_database_connection`], which waits. Until then, a request
/// answers without the catalog and says so, see
/// [`crate::features::diagnostics::PullDiagnosticsResult::provisional`] and
/// [`crate::diagnostics::DatabaseConnectionError::is_loading`].
pub fn without_waiting<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);

    impl Drop for Restore {
        fn drop(&mut self) {
            WITHOUT_WAITING.set(self.0);
        }
    }

    let _restore = Restore(WITHOUT_WAITING.replace(true));
    f()
}

/// Whether the request this thread is running waits for the catalog.
#[cfg(feature = "db")]
pub(crate) fn waits() -> bool {
    !WITHOUT_WAITING.get()
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use super::{waits, without_waiting};

    #[test]
    fn only_the_requests_inside_do_not_wait() {
        assert!(waits());
        without_waiting(|| {
            assert!(!waits());
            without_waiting(|| assert!(!waits()));
            assert!(!waits());
        });
        assert!(waits());
        let panicked = std::panic::catch_unwind(|| without_waiting(|| panic!("a request")));
        assert!(panicked.is_err());
        assert!(waits());
    }
}
