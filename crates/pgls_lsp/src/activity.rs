//! What the server is still doing after it answered, so that a test can wait until it's idle.
//!
//! As in gopls' integration tests (`gopls/internal/test/integration/expectation.go`), a test
//! client counts the notifications it sends and waits until the server handled as many and
//! finished the work they started, with a timeout on the real clock. rust-analyzer's and ty's
//! tests wait for the server's own idle report the same way.
//!
//! A test can also give the server a [Schedule]: random delays at the points where the order of
//! its concurrent work matters ([AwaitPoint]), so that random sessions reach the interleavings
//! that a busy machine produces only rarely.
//!
//! Only the `testing` feature counts and delays. Without it, the types are empty and counting and
//! pausing compile to nothing.

#[cfg(feature = "testing")]
use std::sync::Arc;
#[cfg(feature = "testing")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "testing")]
use std::time::Duration;

#[cfg(feature = "testing")]
use tokio::sync::watch;

/// Counts the work of a connection that outlives the message that started it: the work on the
/// blocking thread pool, the debounced diagnostics and configuration reloads, and the requests
/// to the client that the server doesn't wait for. It also counts the notifications the server
/// handled and the diagnostics it published.
#[derive(Clone, Default)]
pub struct Activity {
    #[cfg(feature = "testing")]
    progress: Arc<watch::Sender<Progress>>,
    /// The delays of [Activity::pause], if a test set a schedule.
    #[cfg(feature = "testing")]
    schedule: Option<Arc<Schedule>>,
}

/// A point where the server's concurrent work can interleave with other work, and where a
/// [Schedule] delays it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AwaitPoint {
    /// A debounced diagnostics run, once its debounce expired.
    Debounce,
    /// Work on the blocking thread pool, e.g. the analysis of a diagnostics run or a request.
    Blocking,
    /// Diagnostics that a run computed, before it checks that they are current and publishes them.
    Publish,
    /// A document that the client closed, before the server forgets it.
    Close,
    /// A configuration reload or change, once it marked the configuration as loading.
    ConfigurationReload,
    /// Diagnostics of every document, before they are computed again.
    Refresh,
    /// The test client, before it reads the server's messages: a slow editor, whose full pipe
    /// makes the server's writes wait, e.g. a publish that holds the publishing lock.
    #[cfg(feature = "testing")]
    Read,
}

/// Random delays at the [AwaitPoint]s, from a seed: each point waits for up to `delay_max` a
/// quarter of the times it is reached.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct Schedule {
    /// The state of the random numbers, see [Schedule::delay].
    state: AtomicU64,
    delay_max: Duration,
}

#[cfg(feature = "testing")]
impl Schedule {
    pub fn new(seed: u64, delay_max: Duration) -> Self {
        Self {
            state: AtomicU64::new(seed),
            delay_max,
        }
    }

    /// The next delay at `point`. The points share one sequence of random numbers (SplitMix64),
    /// taken in the order the server reaches them.
    fn delay(&self, point: AwaitPoint) -> Option<Duration> {
        let mut x = self
            .state
            .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            ^ (point as u64);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        let micros = u64::try_from(self.delay_max.as_micros()).unwrap_or(u64::MAX);
        (x.is_multiple_of(4) && micros > 0).then(|| Duration::from_micros((x >> 2) % micros))
    }
}

/// What [Activity] counted so far.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The jobs in flight.
    pub jobs: usize,
    /// The notifications the server handled, once the jobs they started were counted.
    pub notifications: u64,
    /// The `textDocument/publishDiagnostics` notifications the server sent.
    pub diagnostics_published: u64,
}

impl Activity {
    /// Counts like [Activity::default], and delays the server's work at its [AwaitPoint]s as
    /// `schedule` says.
    #[cfg(feature = "testing")]
    pub(crate) fn with_schedule(schedule: Arc<Schedule>) -> Self {
        Self {
            schedule: Some(schedule),
            ..Self::default()
        }
    }

    /// Waits at `point` for as long as the schedule says, if there is one.
    pub(crate) async fn pause(&self, point: AwaitPoint) {
        #[cfg(feature = "testing")]
        if let Some(delay) = self.schedule.as_ref().and_then(|s| s.delay(point)) {
            tokio::time::sleep(delay).await;
        }
        #[cfg(not(feature = "testing"))]
        let _ = point;
    }

    /// Blocks the thread at `point` for as long as the schedule says, for work on the blocking
    /// thread pool.
    pub(crate) fn pause_blocking(&self, point: AwaitPoint) {
        #[cfg(feature = "testing")]
        if let Some(delay) = self.schedule.as_ref().and_then(|s| s.delay(point)) {
            std::thread::sleep(delay);
        }
        #[cfg(not(feature = "testing"))]
        let _ = point;
    }

    /// Starts a job, which lasts until the returned guard is dropped. Move it into the task that
    /// does the work, so that the job ends when the task finishes or is aborted.
    pub(crate) fn job(&self) -> Job {
        #[cfg(feature = "testing")]
        self.progress
            .send_modify(|progress| progress.jobs = progress.jobs.saturating_add(1));
        Job {
            #[cfg(feature = "testing")]
            activity: self.clone(),
        }
    }

    /// Counts a notification as handled when the returned guard is dropped. Take it first thing
    /// in the handler, so that it counts after the jobs the handler starts.
    pub(crate) fn notification(&self) -> HandledNotification {
        HandledNotification {
            #[cfg(feature = "testing")]
            activity: self.clone(),
        }
    }

    /// Counts diagnostics that the server published.
    pub(crate) fn diagnostics_published(&self) {
        #[cfg(feature = "testing")]
        self.progress.send_modify(|progress| {
            progress.diagnostics_published = progress.diagnostics_published.saturating_add(1);
        });
    }

    /// What was counted so far.
    #[cfg(feature = "testing")]
    pub fn progress(&self) -> Progress {
        *self.progress.borrow()
    }

    /// Waits until the server handled `notifications` notifications and no job is in flight, at
    /// most `timeout` on the real clock, and returns what was counted then.
    #[cfg(feature = "testing")]
    pub async fn wait_until_idle(
        &self,
        notifications: u64,
        timeout: Duration,
    ) -> anyhow::Result<Progress> {
        let mut receiver = self.progress.subscribe();
        let idle = async {
            receiver
                .wait_for(|progress| progress.jobs == 0 && progress.notifications >= notifications)
                .await
                .map(|progress| *progress)
        };
        match tokio::time::timeout(timeout, idle).await {
            Ok(Ok(progress)) => Ok(progress),
            // `self` holds the sender, so the channel stays open.
            Ok(Err(closed)) => Err(closed.into()),
            Err(_) => anyhow::bail!(
                "the server isn't idle after {timeout:?}, waiting for {notifications} \
                 notifications: {:?}",
                self.progress()
            ),
        }
    }
}

/// A job of [Activity], which ends when this is dropped.
pub(crate) struct Job {
    #[cfg(feature = "testing")]
    activity: Activity,
}

#[cfg(feature = "testing")]
impl Drop for Job {
    fn drop(&mut self) {
        self.activity
            .progress
            .send_modify(|progress| progress.jobs = progress.jobs.saturating_sub(1));
    }
}

/// A notification that [Activity] counts as handled when this is dropped.
pub(crate) struct HandledNotification {
    #[cfg(feature = "testing")]
    activity: Activity,
}

#[cfg(feature = "testing")]
impl Drop for HandledNotification {
    fn drop(&mut self) {
        self.activity.progress.send_modify(|progress| {
            progress.notifications = progress.notifications.saturating_add(1);
        });
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use std::time::Duration;

    use super::{Activity, Progress};

    #[tokio::test]
    async fn idle_once_the_notifications_are_handled_and_the_jobs_ended() {
        let activity = Activity::default();
        let handled = activity.notification();
        let job = activity.job();
        drop(handled);
        assert_eq!(
            activity.progress(),
            Progress {
                jobs: 1,
                notifications: 1,
                diagnostics_published: 0
            }
        );

        let waiting = tokio::spawn({
            let activity = activity.clone();
            async move { activity.wait_until_idle(1, Duration::from_secs(30)).await }
        });
        activity.diagnostics_published();
        drop(job);
        let progress = waiting.await.unwrap().unwrap();
        assert_eq!(progress.jobs, 0);
        assert_eq!(progress.diagnostics_published, 1);
    }

    #[tokio::test]
    async fn a_job_that_doesnt_end_times_out() {
        let activity = Activity::default();
        let _job = activity.job();
        let waited = activity.wait_until_idle(0, Duration::from_millis(10)).await;
        assert!(waited.is_err());
    }
}
