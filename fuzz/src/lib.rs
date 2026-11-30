//! What the fuzz targets share.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// A reason why a target's oracle skips an input: the oracle doesn't check such inputs, so a bug
/// in them goes unnoticed. [`Skips`] prints how often each happened.
pub struct Skip {
    reason: &'static str,
    count: AtomicU64,
}

impl Skip {
    pub const fn new(reason: &'static str) -> Self {
        Self {
            reason,
            count: AtomicU64::new(0),
        }
    }

    /// Counts one skipped input.
    pub fn count(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

/// The skips of a target, printed to stderr when the fuzzer exits after a run, next to
/// libFuzzer's count of the inputs it ran (`Done <n> runs`). A crash exits without them.
pub struct Skips {
    target: &'static str,
    skips: &'static [&'static Skip],
}

/// The skips [`Skips::print_at_exit`] prints.
static PRINTED: OnceLock<&'static Skips> = OnceLock::new();

impl Skips {
    pub const fn new(target: &'static str, skips: &'static [&'static Skip]) -> Self {
        Self { target, skips }
    }

    /// Prints the counts when the process exits, as libFuzzer does with `exit` at the end of a
    /// run. Call it from the `init` of `fuzz_target!`.
    pub fn print_at_exit(&'static self) {
        if PRINTED.set(self).is_ok() {
            // SAFETY: `print` is a function without arguments that doesn't unwind.
            unsafe { libc::atexit(Self::print) };
        }
    }

    extern "C" fn print() {
        let Some(skips) = PRINTED.get() else {
            return;
        };
        // Writes that fail are dropped: a panic can't unwind out of `atexit`.
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{}: skipped inputs by reason", skips.target);
        for skip in skips.skips {
            let count = skip.count.load(Ordering::Relaxed);
            let _ = writeln!(stderr, "  {count:>10}  {}", skip.reason);
        }
    }
}
