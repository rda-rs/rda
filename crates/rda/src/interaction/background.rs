//! The tracked tasks behind the contexts' `spawn` and `cancelled`.
//!
//! An interaction's tasks go into the tracker of the worker that received
//! it (its responder's): the client's tracker in a gateway bot, the
//! endpoint's in HTTP mode. Everything else (prefix commands, event
//! handlers, tasks and jobs) reaches a tracker through [`Background`], a
//! value every router holds and the client points at its own tracker when
//! it starts. Either way the tasks are cancelled and waited for when the
//! client or the HTTP endpoint shuts down.

use std::future::Future;
use std::sync::{Mutex, PoisonError};

use rda_base::rt::{MaybeSend, TaskHandle};
use rda_http::client::Priority;

use super::ctx::States;
use crate::sync::TaskTracker;

/// The tracker for the tasks of contexts without an interaction: the
/// running client's once it started, until then the router's own.
#[derive(Debug, Default)]
pub(crate) struct Background(Mutex<TaskTracker>);

impl Background {
    /// Puts later tasks into `tracker`, the tracker of a client that is
    /// starting.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn attach(&self, tracker: TaskTracker) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = tracker;
    }

    /// The tracker tasks go into now.
    pub(crate) fn tracker(&self) -> TaskTracker {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The tracker of `states`, if they belong to a router.
pub(crate) fn tracker_of(states: &States) -> Option<TaskTracker> {
    states
        .get::<Background>()
        .ok()
        .map(|background| background.tracker())
}

/// The tracker of `states`, or for values not made by a router (only
/// unit tests build those) a tracker of its own.
pub(crate) fn tracker_or_new(states: &States) -> TaskTracker {
    tracker_of(states).unwrap_or_default()
}

/// Starts `task` in `tracker`. The task keeps the default request
/// priority of the code that spawns it (a job's `Background`), so work
/// moved into a task is not promoted to `Realtime`.
pub(crate) fn spawn<F>(tracker: &TaskTracker, task: F) -> TaskHandle
where
    F: Future<Output = ()> + MaybeSend + 'static,
{
    match Priority::current() {
        Some(priority) => tracker.spawn(priority.scope(task)),
        None => tracker.spawn(task),
    }
}

/// Completes once `tracker`'s tasks are asked to stop.
pub(crate) fn cancelled(
    tracker: &TaskTracker,
) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
    let cancellation = tracker.cancellation().clone();
    async move { cancellation.cancelled().await }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[tokio::test]
    async fn tasks_go_into_the_attached_tracker_and_stop_with_it() {
        let mut states = States::default();
        states.insert(Background::default());
        let client = TaskTracker::new();
        states.get::<Background>().unwrap().attach(client.clone());
        let tracker = tracker_or_new(&states);
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stopped);
        let stop = cancelled(&tracker);
        let _ = spawn(&tracker, async move {
            stop.await;
            flag.store(true, Ordering::SeqCst);
        });
        assert_eq!(client.len(), 1, "the task is tracked by the client");
        let clock = rda_rt::tokio::RealClock::new();
        client
            .shutdown(&clock, std::time::Duration::from_secs(5))
            .await
            .expect("the task stops when cancelled");
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_spawned_task_keeps_the_spawners_priority() {
        let tracker = TaskTracker::new();
        let (tell, told) = tokio::sync::oneshot::channel();
        Priority::Background
            .scope(async {
                let _ = spawn(&tracker, async move {
                    let _ = tell.send(Priority::current());
                });
            })
            .await;
        assert_eq!(told.await.unwrap(), Some(Priority::Background));

        let (tell, told) = tokio::sync::oneshot::channel();
        let _ = spawn(&tracker, async move {
            let _ = tell.send(Priority::current());
        });
        assert_eq!(told.await.unwrap(), None, "no scope, no default");
    }
}
