use std::{
    any::Any,
    future::Future,
    io,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

use tokio::runtime::{EnterGuard, Runtime};

use crate::{WORKER_STACK_SIZE_BYTES, WorkspaceError};

/// How often [`WorkspaceRuntime::run_until`] checks whether to stop.
const STOP_CHECK_PERIOD: Duration = Duration::from_millis(20);

/// Where the workspace runs its async work, the database queries: a runtime of its own, created
/// on first use.
///
/// The workspace's methods are sync and called from threads that may not belong to a runtime, so
/// the futures run on this runtime while the calling thread waits for them. See
/// https://greptime.com/blogs/2023-03-09-bridging-async-and-sync-rust for details.
///
/// Its workers type check statements, which walks their parse trees and parses them with
/// tree-sitter, so they get the stack size of the language server's threads. Creating it fails
/// if the OS can't start its threads: the request that tried reports that, and the next request
/// tries again.
#[derive(Default)]
pub(crate) struct WorkspaceRuntime {
    runtime: OnceLock<Runtime>,
    /// Held while the runtime is created, so that only one request creates it.
    init: Mutex<()>,
}

impl WorkspaceRuntime {
    /// Runs `future` on the runtime and waits for it on this thread.
    pub(crate) fn run<F, R>(&self, future: F) -> Result<R, WorkspaceError>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        let handle = self.get()?.handle();
        futures::executor::block_on(async { handle.spawn(future).await.map_err(|e| e.into()) })
    }

    /// Like [`Self::run`], for a future that winds down once `stop` is set, like one that stops
    /// starting new work. While it runs, `should_stop` is checked on this thread, before it
    /// starts and every [`STOP_CHECK_PERIOD`], so that it can read what is local to the thread,
    /// like the request's cancellation. Once it returns `true`, `stop` is set.
    pub(crate) fn run_until<F, R>(
        &self,
        future: F,
        stop: &Arc<AtomicBool>,
        should_stop: &dyn Fn() -> bool,
    ) -> Result<R, WorkspaceError>
    where
        F: Future<Output = R> + Send + 'static,
        R: Send + 'static,
    {
        if should_stop() {
            stop.store(true, Ordering::Relaxed);
        }
        let handle = self.get()?.handle();
        let (done, finished) = mpsc::channel::<()>();
        let task = handle.spawn(async move {
            let result = future.await;
            // The receiver only waits for this, and a panic drops the sender as well.
            let _ = done.send(());
            result
        });
        while let Err(RecvTimeoutError::Timeout) = finished.recv_timeout(STOP_CHECK_PERIOD) {
            if !stop.load(Ordering::Relaxed) && should_stop() {
                stop.store(true, Ordering::Relaxed);
            }
        }
        futures::executor::block_on(task).map_err(|e| e.into())
    }

    /// Enters the runtime's context on this thread until the guard is dropped, so that what
    /// spawns on the current runtime, like sqlx's pool maintenance, spawns on this one.
    pub(crate) fn enter(&self) -> Result<EnterGuard<'_>, WorkspaceError> {
        Ok(self.get()?.enter())
    }

    fn get(&self) -> Result<&Runtime, WorkspaceError> {
        self.get_or_build(Self::build)
    }

    fn build() -> io::Result<Runtime> {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(WORKER_STACK_SIZE_BYTES)
            .build()
    }

    /// Returns the runtime, and creates it with `build` if no earlier call did.
    ///
    /// Tokio's `Builder::build` panics instead of returning an error when the OS can't spawn a
    /// worker thread. The panic is reported as an error, and the runtime stays unset, so the next
    /// call tries again instead of failing for the rest of the session.
    fn get_or_build(
        &self,
        build: impl FnOnce() -> io::Result<Runtime>,
    ) -> Result<&Runtime, WorkspaceError> {
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime);
        }
        let _init = self.init.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime);
        }
        let runtime = match panic::catch_unwind(AssertUnwindSafe(build)) {
            Ok(Ok(runtime)) => runtime,
            Ok(Err(err)) => return Err(Self::error(&err.to_string())),
            Err(payload) => return Err(Self::error(Self::panic_message(payload.as_ref()))),
        };
        Ok(self.runtime.get_or_init(|| runtime))
    }

    fn error(reason: &str) -> WorkspaceError {
        WorkspaceError::runtime(&format!("Failed to create the Tokio runtime: {reason}"))
    }

    fn panic_message(payload: &(dyn Any + Send)) -> &str {
        if let Some(msg) = payload.downcast_ref::<&'static str>() {
            msg
        } else if let Some(msg) = payload.downcast_ref::<String>() {
            msg
        } else {
            "it panicked"
        }
    }
}

impl Drop for WorkspaceRuntime {
    /// Drops the runtime's tasks without waiting for them. The workspace may be dropped on a
    /// thread of an async runtime, where waiting would panic.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        hint::black_box,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::{STOP_CHECK_PERIOD, WorkspaceRuntime};
    use crate::WorkspaceError;

    /// Recurses until the frames below `base` take at least `target` bytes of stack, and returns
    /// how many they take.
    fn use_stack(base: usize, target: usize) -> usize {
        let frame = black_box([0u8; 1024]);
        let used = base.abs_diff(frame.as_ptr() as usize);
        if used >= target {
            return used;
        }
        black_box(use_stack(base, target)) + usize::from(frame[0])
    }

    /// The futures get the stack of the language server's threads, not tokio's 2 MiB default,
    /// which this recursion would overflow, aborting the process.
    #[test]
    fn futures_run_with_the_worker_stack_size() {
        const TARGET: usize = 4 * 1024 * 1024;
        let used = WorkspaceRuntime::default()
            .run(async {
                let base = black_box(0u8);
                use_stack(&base as *const u8 as usize, TARGET)
            })
            .unwrap();
        assert!(used >= TARGET);
    }

    #[test]
    fn the_future_stops_once_it_should() {
        let stop = Arc::new(AtomicBool::new(false));
        let counted = Arc::new(AtomicUsize::new(0));
        let stops = AtomicUsize::new(0);
        // Counts until it is stopped, which the first check after it counted does. A busy machine
        // may start it only after a few checks, so they wait for it instead of counting to a number.
        // It then winds down for longer than a check period, during which it isn't checked again.
        WorkspaceRuntime::default()
            .run_until(
                {
                    let stop = Arc::clone(&stop);
                    let counted = Arc::clone(&counted);
                    async move {
                        while !stop.load(Ordering::Relaxed) {
                            counted.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(Duration::from_millis(5));
                            tokio::task::yield_now().await;
                        }
                        std::thread::sleep(2 * STOP_CHECK_PERIOD);
                    }
                },
                &stop,
                &|| {
                    let should_stop = counted.load(Ordering::Relaxed) > 0;
                    if should_stop {
                        stops.fetch_add(1, Ordering::Relaxed);
                    }
                    should_stop
                },
            )
            .unwrap();
        assert!(counted.load(Ordering::Relaxed) > 0);
        // A check while it ran said to stop, and none was made after that one.
        assert_eq!(stops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_future_that_should_stop_right_away_is_stopped_before_it_starts() {
        let stop = Arc::new(AtomicBool::new(false));
        let started = WorkspaceRuntime::default()
            .run_until(
                {
                    let stop = Arc::clone(&stop);
                    async move { !stop.load(Ordering::Relaxed) }
                },
                &stop,
                &|| true,
            )
            .unwrap();
        assert!(!started);
    }

    /// Tokio panics when it can't spawn a worker thread. That's reported as an error, and the
    /// next call creates the runtime instead of failing until the server restarts.
    #[test]
    fn a_runtime_that_fails_to_start_is_created_by_the_next_call() {
        let own = WorkspaceRuntime::default();

        // The OS can't map a 1 PiB stack, so spawning the first worker thread fails.
        let failed = own.get_or_build(|| {
            tokio::runtime::Builder::new_multi_thread()
                .thread_stack_size(1 << 50)
                .build()
        });
        assert!(matches!(failed, Err(WorkspaceError::RuntimeError(_))));
        assert!(own.runtime.get().is_none());

        let runtime = own.get().unwrap();
        assert_eq!(runtime.block_on(async { 1 }), 1);
    }

    /// The workspace, and with it its runtime, may be dropped on a thread of the language
    /// server's runtime.
    #[tokio::test]
    async fn the_runtime_can_be_dropped_in_an_async_context() {
        let runtime = WorkspaceRuntime::default();
        assert_eq!(runtime.run(async { 1 }).unwrap(), 1);
        drop(runtime);
    }
}
