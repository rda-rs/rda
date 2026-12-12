//! [`TestClock`]: a clock that tests move by hand.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, JumpKind, Mono, Sleep, Wall};
use tokio::time::Instant;

use crate::jumps::JumpHub;
use crate::tokio::clock::{TokioSleep, now};

struct Shared {
    origin: Instant,
    /// Wall time at `origin` plus every wall jump, in milliseconds.
    wall_base: AtomicI64,
    /// Time spent "suspended": counts for boot time, not for monotonic time.
    suspended: AtomicU64,
    jumps: Arc<JumpHub>,
}

/// A clock for tests: monotonic time is tokio's paused time, wall time is set
/// by the test.
///
/// Run the test on a tokio runtime with paused time
/// (`#[tokio::test(start_paused = true)]`). Then tokio timers and this clock
/// stay consistent: [`advance`](Self::advance) moves both, and RDA code that
/// sleeps on this clock wakes exactly when the test says.
///
/// Wall time starts at the value given to [`new`](Self::new) and moves with
/// monotonic time, unless the test makes it jump with
/// [`jump_wall`](Self::jump_wall) or [`suspend`](Self::suspend). Jumps reach
/// [`subscribe_jumps`](Clock::subscribe_jumps) subscribers at once, so tests do
/// not wait for a detector.
///
/// Cloning gives another handle to the same clock.
///
/// # Examples
///
/// ```
/// use rda_base::time::{Clock, Wall, secs};
/// use rda_rt::test::TestClock;
///
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() {
/// let clock = TestClock::new(Wall::from_unix_millis(1_000_000));
/// clock.advance(secs(90)).await;
/// assert_eq!(clock.wall().as_unix_millis(), 1_090_000);
/// # }
/// ```
#[derive(Clone)]
pub struct TestClock(Arc<Shared>);

impl TestClock {
    /// A clock whose wall time is `wall` now.
    pub fn new(wall: Wall) -> Self {
        Self(Arc::new(Shared {
            origin: now(),
            wall_base: AtomicI64::new(wall.as_unix_millis()),
            suspended: AtomicU64::new(0),
            jumps: Arc::default(),
        }))
    }

    /// Moves time forward by `duration`: monotonic, wall and boot time, and every
    /// tokio timer, which fire in order.
    ///
    /// # Panics
    ///
    /// Panics when tokio time is not paused (see `tokio::time::advance`).
    pub async fn advance(&self, duration: Duration) {
        tokio::time::advance(duration).await;
    }

    /// Steps wall time forward (`Forward`) or back (`Backward`) by `by` without
    /// moving monotonic time, like an NTP correction, and reports the jump.
    pub fn jump_wall(&self, kind: JumpKind, by: Duration) {
        let millis = i64::try_from(by.as_millis()).unwrap_or(i64::MAX);
        let delta = match kind {
            JumpKind::Backward => millis.saturating_neg(),
            _ => millis,
        };
        self.0.wall_base.fetch_add(delta, Ordering::SeqCst);
        self.0.jumps.record(kind, by);
    }

    /// Simulates a system suspend of `duration`: wall and boot time move,
    /// monotonic time and tokio timers do not, and a forward jump is reported.
    pub fn suspend(&self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.0.suspended.fetch_add(nanos, Ordering::SeqCst);
        self.jump_wall(JumpKind::Forward, duration);
    }
}

impl Clock for TestClock {
    fn mono(&self) -> Mono {
        let elapsed = now().saturating_duration_since(self.0.origin);
        Mono::from_nanos(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
    }

    fn wall(&self) -> Wall {
        let elapsed = Duration::from_nanos(self.mono().as_nanos());
        Wall::from_unix_millis(self.0.wall_base.load(Ordering::SeqCst)).saturating_add(elapsed)
    }

    fn boot(&self) -> Boot {
        let suspended = self.0.suspended.load(Ordering::SeqCst);
        Boot::from_nanos(self.mono().as_nanos().saturating_add(suspended))
    }

    fn sleep_until(&self, deadline: Mono) -> Sleep {
        Sleep::new(TokioSleep::new(self.0.origin, deadline))
    }

    fn epoch(&self) -> ClockEpoch {
        self.0.jumps.epoch()
    }

    fn subscribe_jumps(&self) -> ClockJumps {
        self.0.jumps.subscribe()
    }
}

impl std::fmt::Debug for TestClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestClock")
            .field("mono", &self.mono())
            .field("wall", &self.wall())
            .field("epoch", &self.epoch())
            .finish()
    }
}
