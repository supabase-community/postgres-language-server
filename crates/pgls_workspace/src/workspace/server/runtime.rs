use std::{
    any::Any,
    future::Future,
    io,
    panic::{self, AssertUnwindSafe},
    sync::{Mutex, OnceLock, PoisonError},
};

use tokio::runtime::{EnterGuard, Runtime};

use crate::{WORKER_STACK_SIZE_BYTES, WorkspaceError};

/// Where the workspace runs its async work, the database queries: a runtime of its own, created
/// on first use.
///
/// The workspace's methods are sync and called from threads that may not belong to a runtime, so
/// the futures run on this runtime while the calling thread waits for them. See
/// https://greptime.com/blogs/2023-03-09-bridging-async-and-sync-rust for details.
///
/// Its workers get the stack size of the language server's threads. Creating it fails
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
        // Unconstrained: on a thread inside a tokio task, e.g. of a test, awaiting the join
        // handle draws on that task's cooperative budget, which never refills while the thread
        // blocks here, and after 128 calls the handle stays pending for good.
        futures::executor::block_on(tokio::task::unconstrained(async {
            handle.spawn(future).await.map_err(|e| e.into())
        }))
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
    use std::hint::black_box;

    use super::WorkspaceRuntime;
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
    /// A caller inside a tokio task, like a test, can run more futures than its task's
    /// cooperative budget of 128 allows before it yields, which it never does while it blocks.
    #[tokio::test]
    async fn runs_more_futures_than_a_task_budget() {
        let runtime = WorkspaceRuntime::default();
        for i in 0..1000 {
            assert_eq!(runtime.run(async move { i }).unwrap(), i);
        }
    }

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
