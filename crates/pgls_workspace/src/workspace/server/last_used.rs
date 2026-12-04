use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// When a cached value was last used, as the time since the workspace started, see
/// [`super::WorkspaceServer::now`]. It can be updated through a shared reference, so that a cache
/// hit under a read lock still counts as a use.
#[derive(Default)]
pub(crate) struct LastUsed {
    /// The milliseconds from the start of the workspace to the last use.
    millis: AtomicU64,
}

impl LastUsed {
    pub(crate) fn at(now: Duration) -> Self {
        Self {
            millis: AtomicU64::new(Self::millis(now)),
        }
    }

    /// Records a use at `now`. A request that read the time before another one may touch it
    /// after it, which doesn't move it back.
    pub(crate) fn touch(&self, now: Duration) {
        self.millis.fetch_max(Self::millis(now), Ordering::Relaxed);
    }

    /// How long it wasn't used at `now`.
    pub(crate) fn idle_for(&self, now: Duration) -> Duration {
        Duration::from_millis(Self::millis(now).saturating_sub(self.millis.load(Ordering::Relaxed)))
    }

    fn millis(time: Duration) -> u64 {
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    }
}
