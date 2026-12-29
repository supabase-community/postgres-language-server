use std::time::Duration;

/// How long the workspace waits before it logs in again by itself after the server rejected the
/// login. The same password is most likely rejected again, and servers ban an address after a few
/// failed logins: Supabase after about three, and then it refuses the corrected password too.
/// Corrected settings and `pgls.invalidateSnapshot` log in at once.
pub(crate) const REJECTED_LOGIN_RETRY: Duration = Duration::from_secs(10 * 60);

/// How long the workspace waits before it retries a database operation that failed: `initial`
/// after the first failure, doubling with every failure in a row, up to `max`.
///
/// A database that refuses the connection is tried again every `refused` instead: it answers in a
/// single round trip, and is usually one that starts after the editor. So one that stays down costs at
/// most 30 attempts a minute, however many files use it.
///
/// The defaults are 5 seconds, a minute and 2 seconds. Tests set them short, so that they can wait
/// for a retry on the real clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackoffDurations {
    pub initial: Duration,
    pub max: Duration,
    pub refused: Duration,
    /// The shortest pause between two looks at a database whether its schema changed, 3 seconds. A look
    /// takes one round trip if nothing was committed since the last one.
    pub look: Duration,
}

impl Default for BackoffDurations {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(5),
            max: Duration::from_secs(60),
            refused: Duration::from_secs(2),
            look: Duration::from_secs(3),
        }
    }
}

/// How long to wait before retrying an operation that failed, see [BackoffDurations]. The times
/// are the time since the workspace started, see [`super::WorkspaceServer::now`].
#[cfg_attr(test, derive(Clone))]
pub(crate) struct Backoff {
    attempts: u32,
    delay: Duration,
    next_retry_at: Duration,
}

impl Backoff {
    /// The backoff after another failure at `now`, following the failures in a row before it, if
    /// any.
    pub(crate) fn after_failure(
        previous: Option<&Backoff>,
        durations: BackoffDurations,
        now: Duration,
    ) -> Self {
        let attempts = previous.map_or(1, |backoff| backoff.attempts.saturating_add(1));
        let multiplier = 1u32
            .checked_shl(attempts.saturating_sub(1))
            .unwrap_or(u32::MAX);
        let delay = durations
            .initial
            .saturating_mul(multiplier)
            .min(durations.max);
        Self {
            attempts,
            delay,
            next_retry_at: now.saturating_add(delay),
        }
    }

    /// The backoff after the connection was refused at `now`. That neither continues nor ends the
    /// failures in a row before it.
    pub(crate) fn after_refusal(
        previous: Option<&Backoff>,
        durations: BackoffDurations,
        now: Duration,
    ) -> Self {
        Self {
            attempts: previous.map_or(0, |backoff| backoff.attempts),
            delay: durations.refused,
            next_retry_at: now.saturating_add(durations.refused),
        }
    }

    /// The backoff after the server rejected a login at `now`. Another kind of failure after it
    /// starts at the initial delay again.
    pub(crate) fn after_rejected_login(now: Duration) -> Self {
        Self {
            attempts: 0,
            delay: REJECTED_LOGIN_RETRY,
            next_retry_at: now.saturating_add(REJECTED_LOGIN_RETRY),
        }
    }

    /// Whether the operation should not be retried yet at `now`.
    pub(crate) fn is_active(&self, now: Duration) -> bool {
        now < self.next_retry_at
    }

    /// When the operation may be retried.
    pub(crate) fn next_retry_at(&self) -> Duration {
        self.next_retry_at
    }

    /// How long the operation isn't retried after the failure.
    pub(crate) fn delay(&self) -> Duration {
        self.delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_a_minute() {
        let durations = BackoffDurations::default();
        let mut now = Duration::from_secs(100);
        let mut backoff = Backoff::after_failure(None, durations, now);
        let mut delays = vec![];
        for _ in 0..6 {
            delays.push(backoff.delay().as_secs());
            assert_eq!(backoff.next_retry_at(), now + backoff.delay());
            now = backoff.next_retry_at();
            backoff = Backoff::after_failure(Some(&backoff), durations, now);
        }
        assert_eq!(delays, [5, 10, 20, 40, 60, 60]);
    }

    /// A refused connection is tried again at the same interval, and neither continues nor ends the
    /// backoff of the other failures.
    #[test]
    fn a_refused_connection_does_not_back_off() {
        let durations = BackoffDurations::default();
        let mut backoff = None;
        let mut delays = vec![];
        for refused in [true, true, false, false, true, true, false] {
            let after = if refused {
                Backoff::after_refusal
            } else {
                Backoff::after_failure
            };
            let next = after(backoff.as_ref(), durations, Duration::ZERO);
            delays.push(next.delay().as_secs());
            backoff = Some(next);
        }
        assert_eq!(delays, [2, 2, 5, 10, 2, 2, 20]);
    }

    /// The operation is held back from the failure up to, not including, its retry.
    #[test]
    fn is_active_until_the_retry() {
        let durations = BackoffDurations {
            initial: Duration::from_millis(10),
            max: Duration::from_millis(15),
            refused: Duration::from_millis(5),
            look: Duration::from_millis(5),
        };
        let failed_at = Duration::from_secs(1);
        let first = Backoff::after_failure(None, durations, failed_at);
        let second = Backoff::after_failure(Some(&first), durations, failed_at);
        assert_eq!(second.delay(), Duration::from_millis(15));

        assert!(second.is_active(failed_at));
        assert!(second.is_active(failed_at + Duration::from_millis(14)));
        assert!(!second.is_active(failed_at + Duration::from_millis(15)));
    }
}
