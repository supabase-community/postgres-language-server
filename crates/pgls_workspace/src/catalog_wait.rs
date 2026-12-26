//! How long a request waits for the catalog of the database while it loads.
//!
//! A load takes seconds for a large schema or a slow network, and as long as the connection
//! timeout if the database doesn't answer. The CLI waits for it, since it reports once. The language
//! server loads the catalog in the background, and its requests don't wait that long:
//!
//! - Those that it answers again once the catalog is there, like diagnostics, answer at once with
//!   what they know without it ([`without_waiting`]).
//! - Those that a user waits for, and that nothing refreshes, like completions, wait for a moment
//!   ([`waiting_briefly`]). An answer without the catalog of a database that loads fast would be
//!   worse than one a little later.
//!
//! After a schema change, both answer with the catalog from before it, but wait for the new one
//! for a moment first.
//!
//! Like [`crate::cancellation`], this is a property of the thread that runs the request: the
//! language server runs the workspace in its own process, and the requests of the CLI that reach
//! the same workspace through a transport still wait.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// How long a request that a user waits for waits for a catalog, see [`waiting_briefly`]. With 20 ms
/// of latency, a schema of 5,000 tables took up to 1.4 seconds from the start of the server on a
/// loaded machine, and with 80 ms a small one 1.7.
pub const BRIEF_WAIT_MAX: Duration = Duration::from_secs(2);

/// What a request does about a catalog that isn't loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatalogWait {
    /// Loads it, or waits until another request did.
    Load,
    /// Answers without it.
    Never,
    /// Waits until then for another request to load it. A connection that failed and may be tried
    /// again counts as one that loads.
    Until(Instant),
}

thread_local! {
    static CATALOG_WAIT: Cell<CatalogWait> = const { Cell::new(CatalogWait::Load) };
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

/// The answer of `ask` for a request that a user waits for: with the catalog if it is loaded within
/// `wait_max`, or else one that `lacks_catalog`. If the first answer lacks it, `load` has to load
/// it in the background: after the server idled, or once the backoff of a database that was down
/// ended, no other request does.
///
/// It asks before it waits, so that what else takes long the first time, like compiling the queries
/// of the completions, is done meanwhile. The wait counts from the start.
pub fn waiting_briefly<T>(
    wait_max: Duration,
    ask: impl Fn() -> T,
    lacks_catalog: impl Fn(&T) -> bool,
    load: impl FnOnce(),
) -> T {
    let start = Instant::now();
    let answer = with(CatalogWait::Until(start), &ask);
    if !lacks_catalog(&answer) {
        return answer;
    }
    load();
    let answer = with(CatalogWait::Until(start + wait_max), &ask);
    if !lacks_catalog(&answer) {
        return answer;
    }
    // Once more: the catalog may have arrived while the answer without it was computed. A database
    // that failed before and still loads counts as down again, as for the requests that don't wait.
    without_waiting(ask)
}

/// What the request this thread is running does about a catalog that isn't loaded.
#[cfg(feature = "db")]
pub(crate) fn current() -> CatalogWait {
    CATALOG_WAIT.get()
}

#[cfg(all(test, feature = "db"))]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::time::{Duration, Instant};

    use super::{CatalogWait, current, waiting_briefly, without_waiting};

    #[test]
    fn only_the_requests_inside_do_not_wait() {
        assert_eq!(current(), CatalogWait::Load);
        without_waiting(|| {
            assert_eq!(current(), CatalogWait::Never);
            without_waiting(|| assert_eq!(current(), CatalogWait::Never));
            assert_eq!(current(), CatalogWait::Never);
        });
        assert_eq!(current(), CatalogWait::Load);
        let panicked = std::panic::catch_unwind(|| without_waiting(|| panic!("a request")));
        assert!(panicked.is_err());
        assert_eq!(current(), CatalogWait::Load);
    }

    /// It asks until an answer has the catalog, at most three times, and loads it once, after the
    /// first answer without it.
    #[test]
    fn a_brief_wait_asks_again_after_the_load() {
        let wait_max = Duration::from_secs(1);
        for complete_at in 1..=4 {
            let (waits, loads) = (RefCell::new(Vec::new()), Cell::new(0));
            let start = Instant::now();
            let answer = waiting_briefly(
                wait_max,
                || {
                    waits.borrow_mut().push(current());
                    waits.borrow().len()
                },
                |answer| *answer < complete_at,
                || {
                    assert_eq!(waits.borrow().len(), 1);
                    loads.set(loads.get() + 1);
                },
            );
            assert_eq!(answer, complete_at.min(3));
            assert_eq!(loads.get(), u32::from(complete_at > 1));
            let waits = waits.into_inner();
            assert!(
                matches!(waits[0], CatalogWait::Until(at) if at >= start && at < start + wait_max)
            );
            assert!(waits.get(1).is_none_or(
                |wait| matches!(wait, CatalogWait::Until(at) if *at >= start + wait_max)
            ));
            assert!(waits.get(2).is_none_or(|wait| *wait == CatalogWait::Never));
        }
    }
}
