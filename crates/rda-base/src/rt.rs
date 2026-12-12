//! Runtime abstraction: task spawning and the `Send` bounds that differ between
//! native targets and WebAssembly.
//!
//! RDA's library crates never call `tokio::spawn` directly. They spawn work through a
//! [`Runtime`], whose implementations live in `rda-rt` (tokio on native targets, the
//! browser event loop on `wasm32`, and a deterministic one for tests). This keeps the
//! protocol logic independent of any particular executor.
//!
//! On WebAssembly everything runs on one thread and futures are usually not `Send`.
//! [`MaybeSend`] and [`MaybeSync`] are therefore `Send`/`Sync` on native targets and
//! no bound at all on `wasm32`, so one signature works on both.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// `Send` on native targets, no requirement on `wasm32`.
///
/// Use it in bounds instead of `Send` wherever a value crosses an async boundary
/// that must also work on WebAssembly. It is implemented automatically for every
/// type that meets the bound, so it never needs to be implemented by hand.
///
/// Because it is not an auto trait, it cannot be added to a trait object as
/// `dyn Trait + MaybeSend`; make it a supertrait of `Trait` instead.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> MaybeSend for T {}

/// `Send` on native targets, no requirement on `wasm32`.
///
/// Use it in bounds instead of `Send` wherever a value crosses an async boundary
/// that must also work on WebAssembly. It is implemented automatically for every
/// type, so it never needs to be implemented by hand.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSend for T {}

/// `Sync` on native targets, no requirement on `wasm32`.
///
/// The counterpart of [`MaybeSend`] for shared references; implemented
/// automatically for every type that meets the bound.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSync: Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Sync + ?Sized> MaybeSync for T {}

/// `Sync` on native targets, no requirement on `wasm32`.
///
/// The counterpart of [`MaybeSend`] for shared references; implemented
/// automatically for every type.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSync {}
#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSync for T {}

/// A boxed future that is `Send` on native targets (see [`MaybeSend`]).
///
/// This is the type [`Runtime::spawn`] accepts. Create one with `Box::pin(future)`.
#[cfg(not(target_arch = "wasm32"))]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A boxed future that is `Send` on native targets (see [`MaybeSend`]).
///
/// This is the type [`Runtime::spawn`] accepts. Create one with `Box::pin(future)`.
#[cfg(target_arch = "wasm32")]
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A boxed closure for [`Runtime::spawn_blocking`], `Send` on native targets.
#[cfg(not(target_arch = "wasm32"))]
pub type BlockingWork = Box<dyn FnOnce() + Send + 'static>;

/// A boxed closure for [`Runtime::spawn_blocking`], `Send` on native targets.
#[cfg(target_arch = "wasm32")]
pub type BlockingWork = Box<dyn FnOnce() + 'static>;

/// Spawns tasks on an executor.
///
/// Library code receives a `Runtime` (usually as `Arc<dyn Runtime>`) instead of
/// calling an executor directly. Time is not part of this trait: timers, sleeping and
/// the current time come from [`Clock`](crate::time::Clock).
///
/// The trait is object-safe: futures and closures are passed boxed.
///
/// # Implementing
///
/// Implementations live in `rda-rt`. A spawned task must keep running when its
/// [`TaskHandle`] is dropped (dropping detaches, it does not cancel), and a panic
/// inside a task must not bring down the executor.
pub trait Runtime: MaybeSend + MaybeSync + 'static {
    /// Starts `task` in the background and returns a handle to abort or observe it.
    ///
    /// The task runs until it completes or [`TaskHandle::abort`] is called. Results
    /// are not returned through the handle; send them through a channel if needed.
    fn spawn(&self, task: BoxFuture<'static, ()>) -> TaskHandle;

    /// Runs blocking or CPU-heavy `work` without stalling the async executor.
    ///
    /// On native targets this uses a thread pool for blocking work. On `wasm32`,
    /// where there are no threads, implementations may run the work inline on the
    /// next turn of the event loop, so keep it short there.
    fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle;
}

impl<R: Runtime + ?Sized> Runtime for Arc<R> {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> TaskHandle {
        (**self).spawn(task)
    }

    fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle {
        (**self).spawn_blocking(work)
    }
}

/// The control surface a [`Runtime`] implementation provides for one task.
///
/// Implement this for the executor's own join or abort handle and wrap it in
/// [`TaskHandle::new`].
pub trait TaskControl: MaybeSend + MaybeSync + 'static {
    /// Requests cancellation. The task stops at its next suspension point; calling
    /// this on a finished task does nothing.
    fn abort(&self);

    /// Whether the task has completed, panicked or been aborted.
    fn is_finished(&self) -> bool;
}

/// A handle to a task started by a [`Runtime`].
///
/// Dropping the handle detaches the task: it keeps running. Call
/// [`abort`](Self::abort) to cancel it.
#[must_use = "dropping a TaskHandle detaches the task; call `abort` to cancel it"]
pub struct TaskHandle(Box<dyn TaskControl>);

impl TaskHandle {
    /// Wraps an implementation's task control. Used by `Runtime` implementations.
    pub fn new(control: impl TaskControl) -> Self {
        Self(Box::new(control))
    }

    /// Requests cancellation of the task (see [`TaskControl::abort`]).
    pub fn abort(&self) {
        self.0.abort();
    }

    /// Whether the task has completed, panicked or been aborted.
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl std::fmt::Debug for TaskHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskHandle")
            .field("finished", &self.is_finished())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Flag(Arc<AtomicBool>);

    impl TaskControl for Flag {
        fn abort(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
        fn is_finished(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// A runtime that runs blocking work inline and never polls futures.
    struct Inline;

    impl Runtime for Inline {
        fn spawn(&self, _task: BoxFuture<'static, ()>) -> TaskHandle {
            TaskHandle::new(Flag(Arc::new(AtomicBool::new(false))))
        }
        fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle {
            work();
            TaskHandle::new(Flag(Arc::new(AtomicBool::new(true))))
        }
    }

    #[test]
    fn handle_forwards_to_control() {
        let state = Arc::new(AtomicBool::new(false));
        let handle = TaskHandle::new(Flag(state.clone()));
        assert!(!handle.is_finished());
        handle.abort();
        assert!(handle.is_finished());
        assert!(state.load(Ordering::SeqCst));
    }

    #[test]
    fn runtime_is_object_safe_and_shareable() {
        let runtime: Arc<dyn Runtime> = Arc::new(Inline);
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let handle = runtime.spawn_blocking(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(ran.load(Ordering::SeqCst));
        assert!(handle.is_finished());
        let pending = runtime.spawn(Box::pin(async {}));
        assert!(!pending.is_finished());
    }

    fn assert_send<T: Send>() {}

    #[test]
    fn handle_is_send_on_native() {
        assert_send::<TaskHandle>();
    }
}
