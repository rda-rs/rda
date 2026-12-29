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
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
use rda_base::time::{Clock, Mono};
use rda_http::client::Priority;

use super::ctx::States;
use crate::sync::TaskTracker;

/// What contexts without an interaction of their own reach through the
/// router: the tracker for their tasks (the running client's once it
/// started, until then the router's own), and the running client's
/// collectors and View store, so a prefix command can wait for clicks on
/// the messages it sent.
#[derive(Debug, Default)]
pub(crate) struct Background {
    tracker: Mutex<TaskTracker>,
    components: Mutex<Option<Components>>,
}

/// The collectors and the View store of a running client's interaction
/// worker.
#[derive(Clone, Debug)]
pub(crate) struct Components {
    /// The registry the worker feeds clicks to before its handlers.
    #[cfg(feature = "gateway")]
    pub(crate) waiters: rda_gateway::waiter::Registry<super::IncomingInteraction>,
    /// The open in-memory Views.
    pub(crate) views: super::view::Views,
}

impl Background {
    /// Puts later tasks into `tracker`, the tracker of a client that is
    /// starting.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn attach(&self, tracker: TaskTracker) {
        *self.tracker.lock().unwrap_or_else(PoisonError::into_inner) = tracker;
    }

    /// The tracker tasks go into now.
    pub(crate) fn tracker(&self) -> TaskTracker {
        self.tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Hands later prefix uses the collectors and View store of a client
    /// run that is starting.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn attach_components(&self, components: Components) {
        *self
            .components
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(components);
    }

    /// The collectors and View store of the running client, if one
    /// started.
    pub(crate) fn components(&self) -> Option<Components> {
        self.components
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The collectors and View store of the client `states` belong to, once
/// it runs.
pub(crate) fn components_of(states: &States) -> Option<Components> {
    states
        .get::<Background>()
        .ok()
        .and_then(|background| background.components())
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

#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
/// The tracker of a task runner, job worker or drain that was started by
/// hand: no client waits for what its runs spawn, so it does. Empty when a
/// client runs it. Dropping it tells the tasks to stop.
pub(crate) struct OwnTracker(Option<TaskTracker>);

#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
impl OwnTracker {
    /// Gives `states` a tracker if they have none.
    pub(crate) fn of(states: &mut States) -> Self {
        if tracker_of(states).is_some() {
            return Self(None);
        }
        let background = Background::default();
        let tracker = background.tracker();
        states.insert(background);
        Self(Some(tracker))
    }

    /// Tells the tasks to stop.
    pub(crate) fn cancel(&self) {
        if let Some(tracker) = &self.0 {
            tracker.cancellation().cancel();
        }
    }

    /// Tells the tasks to stop and waits for them until `deadline`.
    pub(crate) async fn shutdown(&self, clock: &dyn Clock, deadline: Mono) {
        let Some(tracker) = &self.0 else { return };
        let left = deadline.saturating_duration_since(clock.mono());
        if let Err(error) = tracker.shutdown(clock, left).await {
            tracing::warn!(%error, "spawned tasks did not stop in time");
        }
    }

    /// Waits for the tasks until `deadline`, without telling them to stop.
    pub(crate) async fn wait(&self, clock: &dyn Clock, deadline: Mono) {
        if let Some(tracker) = &self.0 {
            crate::race::first(tracker.wait(), clock.sleep_until(deadline)).await;
        }
    }
}

#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
impl Drop for OwnTracker {
    fn drop(&mut self) {
        self.cancel();
    }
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
