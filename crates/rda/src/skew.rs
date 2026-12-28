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
//! The `Date` header of Discord's REST responses
//! ([`Http::server_date`](rda_http::client::Http::server_date)) is a
//! second, coarser reading of Discord's clock. The interaction worker
//! passes it to the tracker, which checks the estimate against it: an
//! estimate the header contradicts is not used to correct deadlines, and
//! a WARN is logged once.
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

use rda_base::skew::SkewEstimator;
use rda_base::time::{Clock, Mono, Wall};
#[cfg(feature = "gateway")]
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
#[cfg(feature = "gateway")]
use rda_model::gateway::DispatchEvent;

pub use rda_base::skew::{ClockSkew, SkewWarning};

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
    /// The sliding minimum of `received_wall - date` over the `Date`
    /// headers of Discord's responses.
    dates: SkewEstimator,
    /// Whether a disagreement between the estimate and the `Date`
    /// header was logged.
    disagreement_logged: bool,
}

impl State {
    /// Logs, once, an estimate the `Date` header contradicts.
    fn check_dates(&mut self, now: Mono) {
        if self.disagreement_logged {
            return;
        }
        let (Some(skew), Some(dates)) = (self.estimator.estimate(now), self.dates.estimate(now))
        else {
            return;
        };
        if !skew.agrees_with_date(dates) {
            self.disagreement_logged = true;
            tracing::warn!(
                "the clock skew from event IDs ({skew}) disagrees with Discord's HTTP Date \
                 header ({dates}, whole seconds); interaction deadlines are not corrected \
                 while it does"
            );
        }
    }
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
        state.check_dates(self.inner.clock.mono());
    }

    /// Records the `Date` header `date` of a response from Discord that
    /// arrived at monotonic instant `received`, such as
    /// [`Http::server_date`](rda_http::client::Http::server_date) returns;
    /// the interaction worker does this itself. Recording the same
    /// response again changes nothing.
    ///
    /// The header only cross-checks the estimate: while the two disagree
    /// by more than the header's one-second resolution allows (plus
    /// [`DATE_TOLERANCE`](rda_base::skew::DATE_TOLERANCE)),
    /// [`valid`](Self::valid) returns `None`. It never becomes the
    /// estimate itself.
    pub fn record_server_date(&self, received: Mono, date: Wall) {
        let received_wall = self.wall_at(received);
        let mut state = self.lock();
        // Its own over-the-limit warning is not used: a whole-second
        // reading may be up to a second high.
        let _ = state.dates.record(received, received_wall, date);
        state.check_dates(self.inner.clock.mono());
    }

    /// The current estimate, valid or not: the value of the
    /// `clock_skew_seconds` metric (use
    /// [`ClockSkew::as_secs_f64`]). `None` before the first live event and
    /// when none arrived in the last 10 minutes.
    pub fn estimate(&self) -> Option<ClockSkew> {
        let now = self.inner.clock.mono();
        self.lock().estimator.estimate(now)
    }

    /// The current estimate if it may be used to correct deadlines: fresh,
    /// at most 2 seconds in magnitude and not contradicted by a fresh
    /// `Date` header reading (see
    /// [`record_server_date`](Self::record_server_date)).
    pub fn valid(&self) -> Option<ClockSkew> {
        let now = self.inner.clock.mono();
        let state = self.lock();
        let skew = state.estimator.valid(now)?;
        match state.dates.estimate(now) {
            Some(dates) if !skew.agrees_with_date(dates) => None,
            _ => Some(skew),
        }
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
                let created_at = message.id.created_at().to_wall();
                self.record(shard, envelope.received_at, created_at);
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
    use rda_base::time::ms;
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
            Payload::Lifecycle(Lifecycle::disconnected(Some(4000), true)),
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
        clock.advance(ms(700)).await;
        // Received at local NOW, created 50 ms earlier: skew 50 ms, even
        // though it is recorded 700 ms later.
        tracker.record(0, received, Wall::from_unix_millis(NOW - 50));
        assert_eq!(tracker.valid(), Some(ClockSkew::from_millis(50)));
        assert_eq!(
            tracker.age_at_receipt(received, Wall::from_unix_millis(NOW - 1050)),
            Some(ms(1000))
        );
        // Capped at Discord's whole window.
        assert_eq!(
            tracker.age_at_receipt(received, Wall::from_unix_millis(NOW - 60_000)),
            Some(MAX_AGE_AT_RECEIPT)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_contradicting_date_header_invalidates_the_estimate() {
        let clock = TestClock::new(Wall::from_unix_millis(NOW));
        let tracker = ClockSkewTracker::new(Arc::new(clock.clone()));
        let received = clock.mono();
        tracker.record(0, received, Wall::from_unix_millis(NOW - 200));
        // Discord's clock read 400 ms behind, in whole seconds: consistent.
        tracker.record_server_date(received, Wall::from_unix_millis(NOW - 400));
        assert_eq!(tracker.valid(), Some(ClockSkew::from_millis(200)));
        // A response says the local clock is 5 s behind Discord's, which
        // event IDs 200 ms ahead cannot be.
        tracker.record_server_date(received, Wall::from_unix_millis(NOW + 5_000));
        assert_eq!(tracker.valid(), None);
        assert_eq!(
            tracker.age_at_receipt(received, Wall::from_unix_millis(NOW - 1_000)),
            None,
            "no correction while they disagree"
        );
        assert_eq!(
            tracker.estimate(),
            Some(ClockSkew::from_millis(200)),
            "the estimate itself stays"
        );
    }
}
