//! Fan-out of clock jump notifications to [`ClockJumps`] subscribers.
//!
//! Shared by the real and the test clock. It needs no executor: subscribers
//! register their waker and are woken when a jump is recorded.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rda_base::time::{ClockEpoch, ClockJump, ClockJumps, JumpKind, JumpSource};

/// How many past jumps are kept for subscribers that have not polled yet. A
/// subscriber that falls further behind skips to the oldest kept jump.
#[cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, reason = "no jump detector on wasm yet")
)]
const HISTORY: usize = 16;

#[derive(Default)]
struct State {
    epoch: ClockEpoch,
    recent: VecDeque<ClockJump>,
    wakers: Vec<Waker>,
}

/// The jump epoch of a clock and its subscribers.
#[derive(Default)]
pub(crate) struct JumpHub(Mutex<State>);

impl JumpHub {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding this lock cannot leave the state inconsistent:
        // every update is a single push or assignment.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current epoch.
    pub(crate) fn epoch(&self) -> ClockEpoch {
        self.lock().epoch
    }

    /// Records a jump: increments the epoch and wakes every subscriber.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "no jump detector on wasm yet")
    )]
    pub(crate) fn record(&self, kind: JumpKind, by: Duration) -> ClockJump {
        let mut state = self.lock();
        state.epoch = state.epoch.next();
        let jump = ClockJump {
            kind,
            by,
            epoch: state.epoch,
        };
        if state.recent.len() == HISTORY {
            state.recent.pop_front();
        }
        state.recent.push_back(jump);
        let wakers = std::mem::take(&mut state.wakers);
        drop(state);
        wakers.into_iter().for_each(Waker::wake);
        jump
    }

    /// A subscription that sees every jump recorded from now on.
    pub(crate) fn subscribe(self: &Arc<Self>) -> ClockJumps {
        let seen = self.epoch();
        ClockJumps::new(Subscriber {
            hub: Arc::clone(self),
            seen,
        })
    }
}

struct Subscriber {
    hub: Arc<JumpHub>,
    seen: ClockEpoch,
}

impl JumpSource for Subscriber {
    fn poll_jump(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<ClockJump>> {
        let mut state = self.hub.lock();
        let seen = self.seen;
        if let Some(jump) = state.recent.iter().find(|jump| jump.epoch > seen).copied() {
            drop(state);
            self.seen = jump.epoch;
            return Poll::Ready(Some(jump));
        }
        if !state.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
            state.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(jumps: &mut ClockJumps) -> Poll<Option<ClockJump>> {
        jumps.poll_jump(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn subscribers_see_jumps_after_subscribing_in_order() {
        let hub = Arc::new(JumpHub::default());
        hub.record(JumpKind::Forward, Duration::from_secs(1));
        let mut jumps = hub.subscribe();
        assert!(
            poll(&mut jumps).is_pending(),
            "earlier jumps are not replayed"
        );
        hub.record(JumpKind::Backward, Duration::from_secs(2));
        hub.record(JumpKind::Forward, Duration::from_secs(3));
        let Poll::Ready(Some(first)) = poll(&mut jumps) else {
            panic!("no jump")
        };
        assert_eq!((first.kind, first.epoch.get()), (JumpKind::Backward, 2));
        let Poll::Ready(Some(second)) = poll(&mut jumps) else {
            panic!("no jump")
        };
        assert_eq!(second.epoch.get(), 3);
        assert!(poll(&mut jumps).is_pending());
        assert_eq!(hub.epoch().get(), 3);
    }
}
