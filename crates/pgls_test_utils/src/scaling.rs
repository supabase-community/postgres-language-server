//! Checks that work takes time linear in the size of its input.
//!
//! The work runs with `n` repeats of its input and with `SCALE * n`, where `n` is the smallest
//! power of two at which the fastest of `TIMED_RUNS` runs takes the calibrated minimum. With
//! linear time, the larger input takes `SCALE` times as long, with quadratic `SCALE²`. The check
//! allows `RATIO_MAX`, three times the linear ratio, and takes the fastest of `TIMED_RUNS` runs,
//! so a noisy CI machine doesn't fail it, while a quadratic loop does.

use std::time::Duration;

/// How many times larger the second input is.
const SCALE: usize = 8;

/// The most the second input may take, as a multiple of the first.
const RATIO_MAX: f64 = 3.0 * SCALE as f64;

/// How long a run of the first input takes at least by default, so that the timer and the noise
/// don't dominate.
const CALIBRATED_TIME_MIN: Duration = Duration::from_millis(3);

/// The most repeats the calibration tries; an input this large is linear in any case.
const REPEATS_MAX: usize = 1 << 16;

/// How many runs of each input are timed; the fastest counts.
const TIMED_RUNS: usize = 3;

/// Work that grows with a number of repeats, timed by `run`.
pub struct LinearTime<F> {
    name: String,
    /// Runs the work once on the input of the given number of repeats, and returns how long the
    /// work took, without building the input or anything else the work needs.
    run: F,
    calibrated_time_min: Duration,
}

impl<F: FnMut(usize) -> Duration> LinearTime<F> {
    pub fn new(name: impl Into<String>, run: F) -> Self {
        Self {
            name: name.into(),
            run,
            calibrated_time_min: CALIBRATED_TIME_MIN,
        }
    }

    /// Calibrates `n` to at least `time` instead of the default 3 ms, for work with a large
    /// overhead per run that would hide a quadratic part at a small input.
    pub fn calibrated_to(mut self, time: Duration) -> Self {
        self.calibrated_time_min = time;
        self
    }

    /// Asserts that the work takes at most `RATIO_MAX` times as long on `SCALE` times the
    /// repeats.
    pub fn assert(mut self) {
        // The fastest of the timed runs calibrates: a single slow run would stop at an input so
        // small that the overhead and the noise dominate.
        let mut repeats = 1;
        let mut small = self.fastest(repeats);
        while repeats < REPEATS_MAX && small < self.calibrated_time_min {
            repeats *= 2;
            small = self.fastest(repeats);
        }
        let large = self.fastest(repeats * SCALE);
        let ratio = large.as_secs_f64() / small.as_secs_f64().max(f64::EPSILON);
        println!(
            "{}: {repeats} → {} repeats, {ratio:.1}× ({small:?} → {large:?})",
            self.name,
            repeats * SCALE
        );
        assert!(
            ratio <= RATIO_MAX,
            "{}: {SCALE} times the input ({repeats} repeats) takes {ratio:.1} times as long \
             ({small:?} → {large:?}), at most {RATIO_MAX} is linear",
            self.name
        );
    }

    /// The fastest of `TIMED_RUNS` runs with `repeats`.
    fn fastest(&mut self, repeats: usize) -> Duration {
        (0..TIMED_RUNS)
            .map(|_| (self.run)(repeats))
            .min()
            .unwrap_or_default()
    }
}
