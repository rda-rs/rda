//! The runs of this process, so that a run whose job was replaced from here
//! can go on to its end.
//!
//! A worker stops a run when the store says that its claim is gone, because
//! another worker may have the job then. A job that is replaced is gone for
//! the store too, but nobody else runs it: often it is the run itself that
//! put its next one in its place.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::JobId;

/// The jobs that this process runs now.
#[derive(Default)]
pub(super) struct Runs {
    /// Each with whether its job was replaced.
    running: Mutex<HashMap<JobId, Arc<AtomicBool>>>,
    /// How many replacements wait for the store.
    replacing: AtomicUsize,
}

impl Runs {
    fn lock(&self) -> MutexGuard<'_, HashMap<JobId, Arc<AtomicBool>>> {
        // The lock guards plain data and runs no user code.
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks job `id` as running until the mark is dropped.
    pub(super) fn begin(self: &Arc<Self>, id: JobId) -> RunMark {
        let replaced = Arc::new(AtomicBool::new(false));
        self.lock().insert(id, Arc::clone(&replaced));
        RunMark {
            runs: Arc::clone(self),
            id,
            replaced,
        }
    }

    /// Begins to replace a job. The workers wait for the end of it before
    /// they give up a run whose claim is gone.
    pub(super) fn replace(&self) -> Replacing<'_> {
        self.replacing.fetch_add(1, Ordering::SeqCst);
        Replacing(self)
    }
}

/// A replacement that waits for the store.
pub(super) struct Replacing<'a>(&'a Runs);

impl Replacing<'_> {
    /// Job `old` is gone, and another one is in its place.
    pub(super) fn gone(&self, old: JobId) {
        if let Some(replaced) = self.0.lock().get(&old) {
            replaced.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for Replacing<'_> {
    fn drop(&mut self) {
        self.0.replacing.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A run of this process.
pub(super) struct RunMark {
    runs: Arc<Runs>,
    id: JobId,
    replaced: Arc<AtomicBool>,
}

impl RunMark {
    /// Whether another job took the place of the job of this run.
    pub(super) fn is_replaced(&self) -> bool {
        self.replaced.load(Ordering::SeqCst)
    }

    /// Whether the job may just have been replaced, although
    /// [`is_replaced`](Self::is_replaced) does not know yet.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn may_be_replaced(&self) -> bool {
        // In this order: a replacement marks the run before it is over.
        let replacing = self.runs.replacing.load(Ordering::SeqCst) > 0;
        self.is_replaced() || replacing
    }
}

impl Drop for RunMark {
    fn drop(&mut self) {
        let mut running = self.runs.lock();
        // Another worker of this process may run the job by now.
        if let Some(replaced) = running.get(&self.id)
            && Arc::ptr_eq(replaced, &self.replaced)
        {
            running.remove(&self.id);
        }
    }
}
