//! Checks that work takes time linear in the size of its input.
//!
//! The work runs with `n` repeats of its input and with `SCALE * n`, where `n` is the smallest
//! power of two at which the fastest of `TIMED_RUNS` runs takes the calibrated minimum. With
//! linear time, the larger input takes `SCALE` times as long, with quadratic `SCALE²`. The check
//! allows `RATIO_MAX`, three times the linear ratio, and takes the fastest of `TIMED_RUNS` runs,
//! so a noisy CI machine doesn't fail it, while a quadratic loop does. The work is timed with
//! [`CpuTime`], since a busy machine preempts the larger input more often. A ratio above
//! `RATIO_MAX` measures both inputs again, up to `REMEASURES_MAX` times, and keeps the fastest run
//! of each: CPU time still grows when other tests share the core or its caches, which made
//! linear work take 29.7 times as long once, while a quadratic loop stays above it.
//!
//! A quadratic part much cheaper than the work per repeat only shows on far larger inputs than
//! the pull requests can afford, so the nightly run multiplies the calibrated minimum by
//! `SCALING_CALIBRATION_FACTOR`.
//!
//! A check that takes longer than `WALL_TIME_MAX` by the wall clock fails with the time it spent
//! building inputs, so that setup work that grows faster than the timed work fails its check
//! instead of running into the timeout of the job.

use std::time::{Duration, Instant};

/// How many times larger the second input is.
const SCALE: usize = 8;

/// The most the second input may take, as a multiple of the first.
const RATIO_MAX: f64 = 3.0 * SCALE as f64;

/// How long a run of the first input takes at least by default, so that the timer and the noise
/// don't dominate.
const CALIBRATED_TIME_MIN: Duration = Duration::from_millis(3);

/// The variable that multiplies the calibrated minimum, e.g. for a nightly run on larger inputs.
const CALIBRATION_FACTOR_VAR: &str = "SCALING_CALIBRATION_FACTOR";

/// The factor without the variable.
const CALIBRATION_FACTOR_DEFAULT: u32 = 1;

/// The most repeats the calibration tries, which bounds the size of the input: `SCALE` times it
/// is 32 MiB of a unit of one byte. Below it, even such cheap work reaches the default 3 ms in
/// debug; with 65536, a long string literal for the formatter stopped at 0.8 ms, where a runner
/// that preempts the larger input fails the check.
const REPEATS_MAX: usize = 1 << 22;

/// How many runs of each input are timed; the fastest counts.
const TIMED_RUNS: usize = 3;

/// How many times a ratio above `RATIO_MAX` measures both inputs again before it fails. A
/// passing check measures each input once, so only a failing one takes longer.
const REMEASURES_MAX: usize = 2;

/// How long a check may take by the wall clock, input building and runs outside the timing
/// included, at the default calibration factor. The checks of the pull requests take up to 5 s.
const WALL_TIME_MAX: Duration = Duration::from_secs(60);

/// How long a check may take by the wall clock per unit of the calibration factor, where it
/// allows more than `WALL_TIME_MAX`. At the nightly 30, that is 300 s, while the slowest check
/// took 100 s: the 45 minutes of the job fit all the checks and a few that hit the limit.
const WALL_TIME_PER_FACTOR_MAX: Duration = Duration::from_secs(10);

/// Work that grows with a number of repeats, on the input that `input` builds and timed by `run`.
pub struct LinearTime<I, R> {
    name: String,
    /// Builds the input of the given number of repeats, once for all the timed runs of that
    /// number: building the input often takes longer than the work.
    input: I,
    /// Runs the work once on the input, and returns how long the work took by [`CpuTime`],
    /// without anything else the run needs, like a copy of the input that the work consumes.
    run: R,
    calibrated_time_min: Duration,
    /// The most repeats of the larger input.
    large_repeats_max: usize,
    /// How long the check may take by the wall clock.
    wall_time_max: Duration,
    started: Instant,
    /// The wall time spent in `input`.
    building: Duration,
    /// The wall time spent in `run`, which includes the work it doesn't time.
    running: Duration,
    /// The sum of the times that `run` returned.
    timed: Duration,
    remeasures: usize,
}

impl<T, I: FnMut(usize) -> T, R: FnMut(&T) -> Duration> LinearTime<I, R> {
    pub fn new(name: impl Into<String>, input: I, run: R) -> Self {
        Self {
            name: name.into(),
            input,
            run,
            calibrated_time_min: CALIBRATED_TIME_MIN,
            large_repeats_max: REPEATS_MAX * SCALE,
            wall_time_max: WALL_TIME_MAX.max(WALL_TIME_PER_FACTOR_MAX * Self::calibration_factor()),
            started: Instant::now(),
            building: Duration::ZERO,
            running: Duration::ZERO,
            timed: Duration::ZERO,
            remeasures: 0,
        }
    }

    /// Calibrates `n` to at least `time` instead of the default 3 ms, for work with a large
    /// overhead per run that would hide a quadratic part at a small input.
    pub fn calibrated_to(mut self, time: Duration) -> Self {
        self.calibrated_time_min = time;
        self
    }

    /// Keeps the larger input at most `repeats` instead of `SCALE` times `REPEATS_MAX`, for work
    /// that gives up above a limit of its own, or whose input takes too much memory above it. A
    /// nightly calibration of cheap work reaches that limit, and the larger input then tests the
    /// work that gives up instead. An input larger than the memory of the runner swaps, which
    /// slows down the runs of the larger input far more than those of the first.
    pub fn repeats_at_most(mut self, repeats: usize) -> Self {
        self.large_repeats_max = repeats;
        self
    }

    /// Asserts that the work takes at most `RATIO_MAX` times as long on `SCALE` times the
    /// repeats.
    pub fn assert(mut self) {
        self.started = Instant::now();
        let calibrated_time_min = self.calibrated_time_min * Self::calibration_factor();
        // The fastest of the timed runs calibrates: a single slow run would stop at an input so
        // small that the overhead and the noise dominate.
        let mut repeats = 1;
        let mut small = self.fastest(repeats);
        while repeats * 2 * SCALE <= self.large_repeats_max && small < calibrated_time_min {
            repeats *= 2;
            small = self.fastest(repeats);
        }
        if small < calibrated_time_min {
            println!(
                "{}: the calibration stops at {repeats} repeats, {small:?} instead of \
                 {calibrated_time_min:?}",
                self.name
            );
        }
        let mut large = self.fastest(repeats * SCALE);
        let mut ratio = Self::ratio(small, large);
        println!(
            "{}: {repeats} → {} repeats, {ratio:.1}× ({small:?} → {large:?})",
            self.name,
            repeats * SCALE
        );
        // A neighbour that slows down the runs of one input passes by the next measure, while a
        // quadratic loop is as slow in each.
        while ratio > RATIO_MAX && self.remeasures < REMEASURES_MAX {
            self.remeasures += 1;
            small = small.min(self.fastest(repeats));
            large = large.min(self.fastest(repeats * SCALE));
            ratio = Self::ratio(small, large);
            println!(
                "{}: measured again ({} of {REMEASURES_MAX}), {ratio:.1}× ({small:?} → {large:?})",
                self.name, self.remeasures
            );
        }
        assert!(
            ratio <= RATIO_MAX,
            "{}: {SCALE} times the input ({repeats} repeats) takes {ratio:.1} times as long \
             ({small:?} → {large:?}), at most {RATIO_MAX} is linear",
            self.name
        );
    }

    /// How many times as long `large` takes as `small`.
    fn ratio(small: Duration, large: Duration) -> f64 {
        large.as_secs_f64() / small.as_secs_f64().max(f64::EPSILON)
    }

    /// `CALIBRATION_FACTOR_VAR`, or `CALIBRATION_FACTOR_DEFAULT` without it.
    fn calibration_factor() -> u32 {
        match std::env::var(CALIBRATION_FACTOR_VAR) {
            Ok(factor) => factor
                .parse()
                .unwrap_or_else(|_| panic!("{CALIBRATION_FACTOR_VAR} is not an integer: {factor}")),
            Err(_) => CALIBRATION_FACTOR_DEFAULT,
        }
    }

    /// The fastest of `TIMED_RUNS` runs on the input of `repeats`.
    fn fastest(&mut self, repeats: usize) -> Duration {
        let building = Instant::now();
        let input = (self.input)(repeats);
        self.building += building.elapsed();
        self.assert_within_wall_time(repeats);
        (0..TIMED_RUNS)
            .map(|_| {
                let running = Instant::now();
                let time = (self.run)(&input);
                self.running += running.elapsed();
                self.timed += time;
                self.assert_within_wall_time(repeats);
                time
            })
            .min()
            .unwrap_or_default()
    }

    /// Asserts that the check took at most `wall_time_max` so far. It can't stop an input that is
    /// still being built, or a run, so it fails after the one that crossed the limit.
    fn assert_within_wall_time(&self, repeats: usize) {
        let elapsed = self.started.elapsed();
        assert!(
            elapsed <= self.wall_time_max,
            "{}: the check took {elapsed:?} by the wall clock at {repeats} repeats, more than \
             {:?}: {:?} building inputs, {:?} in runs of which {:?} timed, measured again {} of \
             {REMEASURES_MAX} times",
            self.name,
            self.wall_time_max,
            self.building,
            self.running,
            self.timed,
            self.remeasures
        );
    }
}

/// The CPU time of the current thread, which doesn't count the time the thread waits for a core.
/// On a runner with more threads than cores, a run of the larger input waits for one more often
/// than a run of the smaller, so the wall clock failed `LinearTime` on linear work, while a
/// quadratic loop takes CPU time as well. Windows counts the time of a thread in ticks of about
/// 15 ms, so it times with the wall clock.
#[derive(Clone, Copy, Debug)]
pub struct CpuTime {
    #[cfg(unix)]
    start: Duration,
    #[cfg(not(unix))]
    start: std::time::Instant,
}

#[cfg(unix)]
impl CpuTime {
    pub fn now() -> Self {
        Self {
            start: Self::thread_time(),
        }
    }

    pub fn elapsed(self) -> Duration {
        Self::thread_time().saturating_sub(self.start)
    }

    /// `CLOCK_THREAD_CPUTIME_ID`.
    fn thread_time() -> Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a valid `timespec` for the call to write to.
        let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
        assert_eq!(result, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID) failed");
        Duration::new(
            u64::try_from(time.tv_sec).unwrap_or_default(),
            u32::try_from(time.tv_nsec).unwrap_or_default(),
        )
    }
}

#[cfg(not(unix))]
impl CpuTime {
    pub fn now() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }

    pub fn elapsed(self) -> Duration {
        self.start.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_neighbour_that_slows_down_one_measure_passes() {
        // The runs of the first larger input, `SCALE` times the input before, take 4 times as
        // long, like the CI run whose linear work took 29.7 times as long.
        let mut last = 0;
        let mut slowed_down = false;
        let mut bursts = 0;
        LinearTime::new(
            "linear work with a burst",
            |repeats| repeats,
            |&repeats: &usize| {
                if repeats != last {
                    slowed_down = repeats == SCALE * last && bursts == 0;
                    bursts += usize::from(slowed_down);
                    last = repeats;
                }
                let micros = if slowed_down { 4 * repeats } else { repeats };
                Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
            },
        )
        .assert();
    }

    #[test]
    #[should_panic(expected = "building inputs")]
    fn slow_input_building_fails() {
        let mut check = LinearTime::new(
            "slow input building",
            |repeats| {
                std::thread::sleep(Duration::from_millis(10));
                repeats
            },
            |&repeats: &usize| Duration::from_micros(u64::try_from(repeats).unwrap_or(u64::MAX)),
        );
        check.wall_time_max = Duration::from_millis(50);
        check.assert();
    }

    #[test]
    #[should_panic(expected = "at most 24 is linear")]
    fn quadratic_work_fails() {
        LinearTime::new(
            "quadratic work",
            |repeats| repeats,
            |&repeats: &usize| {
                Duration::from_nanos(u64::try_from(repeats * repeats).unwrap_or(u64::MAX))
            },
        )
        .assert();
    }
}
