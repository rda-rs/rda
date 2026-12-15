//! Clock skew tracking for a client: feeds the [`SkewEstimator`] from live
//! events and lets the interaction worker read it.
//!
//! An interaction must be answered within three seconds of Discord
//! creating it, but RDA can only measure time from when it *arrived*. An
//! interaction that waited somewhere first (a slow network, a backlog
//! after a reconnect) has less time left than it seems. The interaction's
//! ID says when Discord created it, by Discord's clock; with an estimate
//! of how far the local clock is from Discord's, RDA works out how old the
//! interaction already was on arrival and defers it earlier.
//!
//! A [`ClockSkewTracker`] holds that estimate. A
//! [`Client`] owns one, feeds it the snowflake times
//! of live `MESSAGE_CREATE` and `INTERACTION_CREATE` events, and shares it
//! with its interaction worker; read it with
//! [`Client::clock_skew`].
//!
//! Events Discord replays after a resume are old by design, so they are
//! not counted: a shard's events are skipped from its disconnect until
//! `READY` or `RESUMED` arrives.
//!
#![cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
#![cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
#![cfg_attr(
    feature = "gateway",
    doc = "[`Client::clock_skew`]: crate::client::Client::clock_skew"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`Client::clock_skew`]: crate#feature-flags"
)]

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::skew::{ClockSkew, SkewEstimator, SkewWarning};
use rda_base::time::{Clock, Mono, Wall};
#[cfg(feature = "gateway")]
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
#[cfg(feature = "gateway")]
use rda_model::gateway::DispatchEvent;

/// The most an interaction's age at receipt is taken to be: Discord's
/// whole response window.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Responding to an Interaction": the initial response is due within 3 s.
pub const MAX_AGE_AT_RECEIPT: Duration = Duration::from_secs(3);

/// The clock skew estimate of one client, shared by everything that
/// feeds or reads it. Cloning gives another handle to the same estimate.
///
/// See the [module docs](self). Its estimate is the value of the
/// `clock_skew_seconds` metric
/// ([`CLOCK_SKEW_SECONDS`](crate::metrics::CLOCK_SKEW_SECONDS)): export
/// [`estimate`](Self::estimate) under that name.
#[derive(Clone)]
pub struct ClockSkewTracker {
    inner: Arc<Shared>,
}

struct Shared {
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    estimator: SkewEstimator,
    /// Shards between a disconnect and their next `READY` or `RESUMED`:
    /// what they deliver may be replayed.
    replaying: HashSet<u32>,
    /// The over-the-limit warning, until [`ClockSkewTracker::take_warning`]
    /// takes it.
    warning: Option<SkewWarning>,
}

impl fmt::Debug for ClockSkewTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClockSkewTracker")
            .field("estimate", &self.estimate())
            .finish_non_exhaustive()
    }
}

impl ClockSkewTracker {
    /// A tracker with no samples, reading the time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            inner: Arc::new(Shared {
                clock,
                state: Mutex::new(State::default()),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The local wall time at monotonic instant `received`, derived from
    /// the clock's current wall and monotonic time.
    fn wall_at(&self, received: Mono) -> Wall {
        let clock = &self.inner.clock;
        clock
            .wall()
            .saturating_sub(clock.mono().saturating_duration_since(received))
    }

    /// Records that an event from `shard` carrying a snowflake created at
    /// `created_at` was received at monotonic instant `received`. Ignored
    /// while `shard` may be replaying events (between a disconnect and its
    /// next `READY` or `RESUMED`).
    ///
    /// Call it only for live events whose snowflake was created just
    /// before they were sent, such as `MESSAGE_CREATE` and
    /// `INTERACTION_CREATE`; the client does this itself.
    pub fn record(&self, shard: u32, received: Mono, created_at: Wall) {
        let received_wall = self.wall_at(received);
        let mut state = self.lock();
        if state.replaying.contains(&shard) {
            return;
        }
        if let Some(warning) = state.estimator.record(received, received_wall, created_at) {
            // Logged once; also kept for `take_warning`.
            tracing::warn!("{warning}");
            state.warning = Some(warning);
        }
    }

    /// The current estimate, valid or not: the value of the
    /// `clock_skew_seconds` metric (use
    /// [`ClockSkew::as_secs_f64`]). `None` before the first live event and
    /// when none arrived in the last 10 minutes.
    pub fn estimate(&self) -> Option<ClockSkew> {
        let now = self.inner.clock.mono();
        self.lock().estimator.estimate(now)
    }

    /// The current estimate if it may be used to correct deadlines: fresh
    /// and at most 2 seconds in magnitude.
    pub fn valid(&self) -> Option<ClockSkew> {
        let now = self.inner.clock.mono();
        self.lock().estimator.valid(now)
    }

    /// The one warning that the local clock is more than 2 seconds off
    /// from Discord's, the first time this is called after the estimate
    /// crossed that limit; `None` before that and on every later call. Its
    /// text is meant for a WARN log line.
    pub fn take_warning(&self) -> Option<SkewWarning> {
        self.lock().warning.take()
    }

    /// How old something created at `created_at` (Discord's clock) already
    /// was when it was received at monotonic instant `received`, corrected
    /// for the skew and capped at [`MAX_AGE_AT_RECEIPT`]. `None` when the
    /// estimate is not [`valid`](Self::valid): the age is then unknown and
    /// must not be guessed.
    pub fn age_at_receipt(&self, received: Mono, created_at: Wall) -> Option<Duration> {
        let skew = self.valid()?;
        let age = skew.age_at_receipt(self.wall_at(received), created_at);
        Some(age.min(MAX_AGE_AT_RECEIPT))
    }

    /// Updates the replay state from an event on its way to the handlers
    /// and records a live `MESSAGE_CREATE`.
    #[cfg(feature = "gateway")]
    pub(crate) fn observe(&self, envelope: &Envelope) {
        let shard = envelope.shard;
        match &envelope.payload {
            Payload::Event(DispatchEvent::MessageCreate(message)) => {
                self.record(shard, envelope.received_at, message.id.created_at());
            }
            Payload::Event(DispatchEvent::Ready(_) | DispatchEvent::Resumed) => {
                self.lock().replaying.remove(&shard);
            }
            Payload::Lifecycle(Lifecycle::Disconnected { .. }) => {
                self.lock().replaying.insert(shard);
            }
            _ => {}
        }
    }
}

#[cfg(feature = "gateway")]
/// A [`Dispatch`] that shows each event to a [`ClockSkewTracker`] before
/// handing it on.
pub(crate) struct SkewObserved {
    pub(crate) tracker: ClockSkewTracker,
    pub(crate) inner: Arc<dyn Dispatch>,
}

#[cfg(feature = "gateway")]
impl Dispatch for SkewObserved {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        // An event offered again after an overflow is recorded again; a
        // repeated sample does not change a minimum.
        self.tracker.observe(&envelope);
        self.inner.try_dispatch(envelope)
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

#[cfg(all(test, feature = "gateway"))]
mod tests {
    use super::*;
    use rda_base::time::millis;
    use rda_rt::test::TestClock;

    const NOW: i64 = 1_800_000_000_000;

    fn envelope(clock: &TestClock, payload: Payload) -> Envelope {
        Envelope::new(0, clock.mono(), payload)
    }

    #[tokio::test(start_paused = true)]
    async fn replayed_events_are_not_counted() {
        let clock = TestClock::new(Wall::from_unix_millis(NOW));
        let tracker = ClockSkewTracker::new(Arc::new(clock.clone()));
        tracker.observe(&envelope(
            &clock,
            Payload::Lifecycle(Lifecycle::Disconnected {
                code: Some(4000),
                will_reconnect: true,
            }),
        ));
        // A replayed event, 30 s old: ignored.
        tracker.record(0, clock.mono(), Wall::from_unix_millis(NOW - 30_000));
        assert_eq!(tracker.estimate(), None);
        // Another shard is live.
        tracker.record(1, clock.mono(), Wall::from_unix_millis(NOW - 200));
        assert_eq!(tracker.estimate(), Some(ClockSkew::from_millis(200)));

        tracker.observe(&envelope(&clock, Payload::Event(DispatchEvent::Resumed)));
        tracker.record(0, clock.mono(), Wall::from_unix_millis(NOW - 80));
        assert_eq!(tracker.valid(), Some(ClockSkew::from_millis(80)));
    }

    #[tokio::test(start_paused = true)]
    async fn the_receipt_wall_time_and_age_are_measured_back_from_now() {
        let clock = TestClock::new(Wall::from_unix_millis(NOW));
        let tracker = ClockSkewTracker::new(Arc::new(clock.clone()));
        let received = clock.mono();
        clock.advance(millis(700)).await;
        // Received at local NOW, created 50 ms earlier: skew 50 ms, even
        // though it is recorded 700 ms later.
        tracker.record(0, received, Wall::from_unix_millis(NOW - 50));
        assert_eq!(tracker.valid(), Some(ClockSkew::from_millis(50)));
        assert_eq!(
            tracker.age_at_receipt(received, Wall::from_unix_millis(NOW - 1050)),
            Some(millis(1000))
        );
        // Capped at Discord's whole window.
        assert_eq!(
            tracker.age_at_receipt(received, Wall::from_unix_millis(NOW - 60_000)),
            Some(MAX_AGE_AT_RECEIPT)
        );
    }
}
