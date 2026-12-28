//! Local accounting of the daily session start limit.
//!
//! Every IDENTIFY uses one of the bot's daily session starts. Running out
//! makes Discord end all sessions and reset the bot token, so RDA counts
//! starts locally from the last `GET /gateway/bot` answer, refreshes that
//! answer rarely (one request for all shards), and keeps a reserve that only
//! single-shard reconnects may use: a mass re-identify after an outage must
//! not drain the limit.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_base::time::{Clock, Mono};
use rda_model::gateway::GatewayBotSessionStartLimit;
use rda_store::identify::{IDENTIFY_INTERVAL, SessionStartCount, SessionStartLedger};

use super::close::FatalReason;
use crate::rest::GatewayRest;

/// How often the limit is refreshed even when nothing happened.
const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);

/// The shortest time between two refreshes, so a limit that keeps reporting
/// `reset_after: 0` (or a failing endpoint) is not asked again on every
/// identify.
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// How long the limit lasts once it reset, when no fresh answer says.
// discord: discord-api-docs developers/events/gateway.mdx, "Session Start
// Limit Object" (`total` per day, `reset_after` in milliseconds) and
// "Sharding for Large Bots" (the limit is per day).
const LIMIT_PERIOD: Duration = Duration::from_secs(24 * 60 * 60);

/// How recently another shard must have identified for a start to count
/// as part of a mass identify: two identify intervals, so the last shards
/// of a bucket-paced mass identify (one per bucket every five seconds) are
/// still recognised once nobody else is waiting.
const MASS_WINDOW: Duration = Duration::from_secs(2 * IDENTIFY_INTERVAL.as_secs());

/// The smallest reserve, whatever the shard count.
const MIN_RESERVE: u32 = 5;

/// Why a session start was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartRefused {
    /// No session starts are left until the limit resets in `reset_after`.
    #[non_exhaustive]
    Exhausted {
        /// Time until the limit resets.
        reset_after: Duration,
    },
    /// Only the reserve is left, and this start is part of a multi-shard
    /// (mass) identify.
    #[non_exhaustive]
    ReserveReached {
        /// Time until the limit resets.
        reset_after: Duration,
    },
}

/// The locally counted session start limit.
#[derive(Clone, Debug)]
pub struct SessionStarts {
    total: u32,
    remaining: u32,
    resets_at: Mono,
    fetched_at: Mono,
    max_concurrency: u16,
    reserve: u32,
    /// The reserve was set by hand and no longer follows the shard count.
    fixed_reserve: bool,
}

impl SessionStarts {
    /// Starts counting from `limit`, fetched at `now`, for a bot running
    /// `shard_total` shards.
    pub fn new(limit: &GatewayBotSessionStartLimit, now: Mono, shard_total: u32) -> Self {
        let mut starts = Self {
            total: 0,
            remaining: 0,
            resets_at: now,
            fetched_at: now,
            max_concurrency: 1,
            reserve: default_reserve(shard_total),
            fixed_reserve: false,
        };
        starts.update(limit, now);
        starts
    }

    /// Replaces the count with a fresh `limit` fetched at `now`.
    pub fn update(&mut self, limit: &GatewayBotSessionStartLimit, now: Mono) {
        let clamp = |value: i64| u32::try_from(value.max(0)).unwrap_or(u32::MAX);
        self.total = clamp(limit.total);
        self.remaining = clamp(limit.remaining);
        self.resets_at = now.saturating_add(Duration::from_millis(
            u64::try_from(limit.reset_after.max(0)).unwrap_or(0),
        ));
        self.fetched_at = now;
        self.max_concurrency = u16::try_from(limit.max_concurrency.max(1)).unwrap_or(u16::MAX);
    }

    /// Takes over a count another process shared: `remaining` of `total`
    /// starts, resetting `reset_after` from `now`. Unlike
    /// [`update`](Self::update), it does not count as a fetch, so the
    /// refresh schedule stays as it was.
    pub fn adopt(&mut self, remaining: u32, total: u32, reset_after: Duration, now: Mono) {
        self.remaining = remaining;
        self.total = total;
        self.resets_at = now.saturating_add(reset_after);
    }

    /// Session starts left, as counted locally.
    pub fn remaining(&self) -> u32 {
        self.remaining
    }

    /// The daily total.
    pub fn total(&self) -> u32 {
        self.total
    }

    /// How many identify buckets run in parallel.
    pub fn max_concurrency(&self) -> u16 {
        self.max_concurrency
    }

    /// The reserve kept for single-shard reconnects:
    /// `max(5, 2% of the shard count)`, or the value given to
    /// [`set_fixed_reserve`](Self::set_fixed_reserve).
    pub fn reserve(&self) -> u32 {
        self.reserve
    }

    /// Keeps `reserve` starts for single-shard reconnects instead of
    /// `max(5, 2% of the shard count)`, from now on: a later
    /// [`set_shard_total`](Self::set_shard_total) keeps it. A reserve of 0
    /// lets a mass identify use every start, like allowing mass
    /// identifies.
    pub fn set_fixed_reserve(&mut self, reserve: u32) {
        self.reserve = reserve;
        self.fixed_reserve = true;
    }

    /// When the limit resets, as far as the last answer said.
    pub fn resets_at(&self) -> Mono {
        self.resets_at
    }

    /// Sizes the reserve for `shard_total` shards, after the shard count
    /// changed (resharding). A reserve set with
    /// [`set_fixed_reserve`](Self::set_fixed_reserve) stays as it is.
    pub fn set_shard_total(&mut self, shard_total: u32) {
        if !self.fixed_reserve {
            self.reserve = default_reserve(shard_total);
        }
    }

    /// Whether the count should be refreshed from `GET /gateway/bot`: the
    /// limit has reset, or ten minutes passed since the last fetch, and at
    /// least a minute passed since the last fetch. Also refresh after a
    /// 4004 or 4010-4014 close.
    pub fn needs_refresh(&self, now: Mono) -> bool {
        self.may_refresh(now)
            && (now >= self.resets_at
                || now.saturating_duration_since(self.fetched_at) >= REFRESH_EVERY)
    }

    /// Whether a minute passed since the last fetch, so a refresh asked for
    /// out of turn (after a close that ended a shard) may run.
    pub fn may_refresh(&self, now: Mono) -> bool {
        now.saturating_duration_since(self.fetched_at) >= MIN_REFRESH_INTERVAL
    }

    /// When [`needs_refresh`](Self::needs_refresh) turns true next.
    pub fn next_refresh(&self) -> Mono {
        let earliest = self.fetched_at.saturating_add(MIN_REFRESH_INTERVAL);
        self.resets_at
            .min(self.fetched_at.saturating_add(REFRESH_EVERY))
            .max(earliest)
    }

    /// Records at `now` that no fresh limit could be read: if the reset
    /// time passed, the limit is assumed to have reset to its total for
    /// another day, as Discord resets it; otherwise the count stays.
    /// Either way the next refresh waits the minimum interval.
    pub fn refresh_failed(&mut self, now: Mono) {
        if now >= self.resets_at {
            self.remaining = self.total;
            self.resets_at = now.saturating_add(LIMIT_PERIOD);
        }
        self.fetched_at = now;
    }

    /// Takes one session start at `now`. `mass` marks a start that is part
    /// of identifying several shards at once (startup, or recovering from an
    /// outage); those may not use the reserve.
    ///
    /// # Errors
    ///
    /// [`StartRefused::ReserveReached`] when `mass` is set and fewer starts
    /// than the reserve are left (none included);
    /// [`StartRefused::Exhausted`] when no start is left at all.
    pub fn try_start(&mut self, now: Mono, mass: bool) -> Result<(), StartRefused> {
        let reset_after = self.resets_at.saturating_duration_since(now);
        if mass && self.remaining < self.reserve {
            return Err(StartRefused::ReserveReached { reset_after });
        }
        if self.remaining == 0 {
            return Err(StartRefused::Exhausted { reset_after });
        }
        self.remaining -= 1;
        Ok(())
    }
}

/// The session start count of one process, shared by all its shards.
///
/// Give every shard the same gate through
/// [`ShardOptions::session_starts`](super::task::ShardOptions::session_starts).
/// Before a shard sends IDENTIFY it takes a start from the gate:
///
/// - The count starts from the `session_start_limit` of `GET /gateway/bot`
///   and goes down by one per IDENTIFY. RESUME uses no start.
/// - The count is refreshed from `GET /gateway/bot` (with
///   [`rest`](Self::rest)), one request for all shards: when the limit
///   has reset, every ten minutes, and after a close that ends a shard
///   (4004, 4010-4014); never more than once a minute.
/// - While fewer starts than the [`reserve`](Self::reserve) are left, a
///   *mass* identify (another shard is waiting to identify too, or
///   identified less than ten seconds ago) is refused: the shard stops
///   with [`FatalReason::SessionStartsExhausted`]. A single shard that has
///   to identify again (after an invalid session, say) may still use the
///   reserve. [`allow_mass_identify`](Self::allow_mass_identify) lifts the
///   refusal.
/// - With no start left at all, a single shard waits until the limit
///   resets, offline, and identifies then.
///
/// The count is per process unless a [ledger](Self::ledger) shares it.
/// Without one, several processes running shard ranges of one bot each
/// count their own starts and see the others' only when they refresh, so
/// the reserve, sized on the bot's whole shard count, is what keeps them
/// apart between refreshes.
pub struct SessionStartGate {
    clock: Arc<dyn Clock>,
    state: Mutex<GateState>,
    /// Held while a refresh runs, so shards never ask in parallel.
    refreshing: tokio::sync::Mutex<()>,
    rest: Option<Arc<dyn GatewayRest>>,
    metrics: Option<Arc<dyn MetricsSink>>,
    allow_mass_identify: bool,
    /// The count shared with the bot's other processes.
    ledger: Option<SessionStartLedger>,
}

#[derive(Debug)]
struct GateState {
    starts: SessionStarts,
    /// Shards between deciding to identify and taking their start.
    waiting: u32,
    /// The shard that took the last start, and when.
    last_start: Option<(u32, Mono)>,
    /// A refresh was asked for regardless of the timing.
    forced: bool,
    /// The shard count, to tell a single-shard bot apart.
    shard_total: u32,
}

impl fmt::Debug for SessionStartGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("SessionStartGate")
            .field("remaining", &state.starts.remaining())
            .field("reserve", &state.starts.reserve())
            .field("waiting", &state.waiting)
            .field("allow_mass_identify", &self.allow_mass_identify)
            .finish_non_exhaustive()
    }
}

impl SessionStartGate {
    /// A gate counting from `limit`, the `session_start_limit` of
    /// `GET /gateway/bot` read just now, for a bot running `shard_total`
    /// shards in all (across every process).
    pub fn new(
        limit: &GatewayBotSessionStartLimit,
        clock: Arc<dyn Clock>,
        shard_total: u32,
    ) -> Self {
        let starts = SessionStarts::new(limit, clock.mono(), shard_total);
        Self {
            clock,
            state: Mutex::new(GateState {
                starts,
                waiting: 0,
                last_start: None,
                forced: false,
                shard_total,
            }),
            refreshing: tokio::sync::Mutex::new(()),
            rest: None,
            metrics: None,
            allow_mass_identify: false,
            ledger: None,
        }
    }

    /// Shares the count with the bot's other processes through `ledger`,
    /// which must live in a store every process uses (Redis, Postgres).
    ///
    /// Without a ledger, each process counts only the starts of its own
    /// shards and sees the others' when it next reads
    /// `GET /gateway/bot`. With one:
    ///
    /// - every answer of `GET /gateway/bot` this gate reads is recorded in
    ///   the ledger, for every process;
    /// - before a shard takes a start, and before
    ///   [`sync`](Self::sync) checks a mass identify, the gate takes over
    ///   the shared count; every start a shard takes is spent in the
    ///   ledger too.
    ///
    /// The ledger is consulted after the identify queue let the shard
    /// through, so a shard refused for the reserve never holds a bucket's
    /// turn. Two processes can still read the same count a moment before
    /// both spend from it; the reserve covers that. When the store cannot
    /// be reached, the gate goes on with its local count and logs a
    /// warning: the store never keeps a shard from identifying.
    #[must_use]
    pub fn ledger(mut self, ledger: SessionStartLedger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// Refreshes the count through `rest`. Without it the count is never
    /// refreshed; once the limit's reset time passes it is assumed to be
    /// back at its total.
    #[must_use]
    pub fn rest(mut self, rest: Arc<dyn GatewayRest>) -> Self {
        self.rest = Some(rest);
        self
    }

    /// Reports the count as the gauge `rda_gateway_session_starts_remaining`
    /// whenever it changes (and once now).
    #[must_use]
    pub fn metrics(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self.report(self.lock().starts.remaining());
        self
    }

    /// Lets a mass identify use the reserve, down to the last
    /// start. Only for an operator who knows the limit will last, such as
    /// right after it reset; running out makes Discord end every session
    /// and reset the bot token. Off by default.
    #[must_use]
    pub fn allow_mass_identify(self) -> Self {
        self.allow_mass_identify_if(true)
    }

    /// Lets a mass identify use the reserve like
    /// [`allow_mass_identify`](Self::allow_mass_identify) if `condition` is
    /// true and keeps the reserve (the default) if it is false. Use it
    /// when an operator setting decides.
    #[must_use]
    pub fn allow_mass_identify_if(mut self, condition: bool) -> Self {
        self.allow_mass_identify = condition;
        self
    }

    /// Keeps `reserve` starts for single shards instead of the default
    /// `max(5, 2% of the shard count)`; resharding no longer resizes it.
    ///
    /// Raise it when several processes run shard ranges of one bot and
    /// may start at the same moment (each counts only its own starts until
    /// it refreshes), or when the bot reconnects single shards often.
    /// Lower it only for a small bot that restarts all its shards several
    /// times a day and can afford to run closer to the limit. A reserve of
    /// 0 lets a mass identify use every start, like
    /// [`allow_mass_identify`](Self::allow_mass_identify).
    #[must_use]
    pub fn fixed_reserve(self, reserve: u32) -> Self {
        self.lock().starts.set_fixed_reserve(reserve);
        self
    }

    /// Session starts left, as counted locally.
    pub fn remaining(&self) -> u32 {
        self.lock().starts.remaining()
    }

    /// How many identify buckets run in parallel, from the last answer.
    pub fn max_concurrency(&self) -> u16 {
        self.lock().starts.max_concurrency()
    }

    /// The daily total from the last answer.
    pub fn total(&self) -> u32 {
        self.lock().starts.total()
    }

    /// The starts kept for single shards: `max(5, 2% of the shard count)`,
    /// or the [fixed reserve](Self::fixed_reserve).
    pub fn reserve(&self) -> u32 {
        self.lock().starts.reserve()
    }

    /// Time until the limit resets, as far as the last answer said.
    pub fn resets_in(&self) -> Duration {
        self.lock()
            .starts
            .resets_at()
            .saturating_duration_since(self.clock.mono())
    }

    /// Replaces the count with `limit`, a `session_start_limit` read just
    /// now (for example by code that called `GET /gateway/bot` anyway).
    pub fn update(&self, limit: &GatewayBotSessionStartLimit) {
        let remaining = {
            let mut state = self.lock();
            state.starts.update(limit, self.clock.mono());
            state.forced = false;
            state.starts.remaining()
        };
        self.report(remaining);
    }

    /// Takes over the count the bot's other processes share through the
    /// [ledger](Self::ledger), if one is attached and holds a count. Call
    /// it before [`check_mass`](Self::check_mass) so the check sees the
    /// starts of every process; shards call it themselves before they take
    /// a start.
    pub async fn sync(&self) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        match ledger.load().await {
            Ok(Some(count)) => self.adopt(count),
            Ok(None) => {}
            Err(error) => tracing::warn!(
                %error,
                "cannot read the shared session start count; counting on locally"
            ),
        }
    }

    /// Records `limit`, a fresh answer of `GET /gateway/bot`, in the
    /// [ledger](Self::ledger) for the bot's other processes. The gate does
    /// it itself for every answer its refreshes read; call it once for the
    /// answer the gate was created from. Without a ledger it does nothing.
    pub async fn publish(&self, limit: &GatewayBotSessionStartLimit) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let clamp = |value: i64| u32::try_from(value.max(0)).unwrap_or(u32::MAX);
        let reset_after =
            Duration::from_millis(u64::try_from(limit.reset_after.max(0)).unwrap_or(0));
        if let Err(error) = ledger
            .record(clamp(limit.remaining), clamp(limit.total), reset_after)
            .await
        {
            tracing::warn!(%error, "cannot share the session start count with the other processes");
        }
    }

    /// Spends the start a shard just took in the ledger, and takes over
    /// what is left there.
    pub(crate) async fn spend_shared(&self) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        match ledger.spend().await {
            Ok(Some(count)) => self.adopt(count),
            Ok(None) => {}
            Err(error) => tracing::warn!(
                %error,
                "cannot spend a start of the shared session start count; counting on locally"
            ),
        }
    }

    fn adopt(&self, count: SessionStartCount) {
        let remaining = {
            let mut state = self.lock();
            let now = self.clock.mono();
            state
                .starts
                .adopt(count.remaining, count.total, count.reset_after, now);
            state.starts.remaining()
        };
        self.report(remaining);
    }

    /// Sizes the reserve for a new shard count, after resharding.
    pub fn set_shard_total(&self, shard_total: u32) {
        let mut state = self.lock();
        state.starts.set_shard_total(shard_total);
        state.shard_total = shard_total;
    }

    /// Asks for a refresh on the next occasion, whatever the timing (still
    /// at most once a minute): after a close that ended a shard.
    pub fn invalidate(&self) {
        self.lock().forced = true;
    }

    /// Checks that `starts` shards may identify at once now (startup or a
    /// new generation of shards) without using the reserve.
    ///
    /// # Errors
    ///
    /// [`FatalReason::SessionStartsExhausted`] when fewer than `starts`
    /// plus the reserve are left and mass identifies are not
    /// [allowed](Self::allow_mass_identify). One start alone is never
    /// refused here.
    pub fn check_mass(&self, starts: u32) -> Result<(), FatalReason> {
        let state = self.lock();
        let needed = starts.saturating_add(state.starts.reserve());
        if starts <= 1 || self.allow_mass_identify || state.starts.remaining() >= needed {
            return Ok(());
        }
        Err(FatalReason::SessionStartsExhausted {
            reset_after: state
                .starts
                .resets_at()
                .saturating_duration_since(self.clock.mono()),
        })
    }

    /// Refreshes the count from `GET /gateway/bot` if it is due; one
    /// request at a time for all shards, so callers arriving during a
    /// refresh wait for it and use its answer. A failed request keeps the
    /// local count (see [`SessionStarts::refresh_failed`]).
    pub async fn refresh(&self) {
        if !self.due() {
            return;
        }
        let _flight = self.refreshing.lock().await;
        if !self.due() {
            // Another shard refreshed while this one waited.
            return;
        }
        let fetched = match &self.rest {
            Some(rest) => match rest.gateway_bot().await {
                Ok(bot) => Some(bot.session_start_limit),
                Err(error) => {
                    tracing::warn!(%error, "cannot refresh the session start limit; counting on locally");
                    None
                }
            },
            None => None,
        };
        match fetched {
            Some(limit) => {
                self.update(&limit);
                self.publish(&limit).await;
            }
            None => {
                let remaining = {
                    let mut state = self.lock();
                    state.starts.refresh_failed(self.clock.mono());
                    state.forced = false;
                    state.starts.remaining()
                };
                self.report(remaining);
            }
        }
    }

    /// Refreshes the count whenever it is due (every ten minutes, or when
    /// the limit resets), until `stop` completes; keeps the gauge current
    /// while no shard identifies. Run it on a task of its own.
    pub async fn run_refresh(&self, stop: impl Future<Output = ()>) {
        let mut stop = std::pin::pin!(stop);
        loop {
            let next = self.lock().starts.next_refresh();
            // A refresh under way is abandoned when `stop` completes too.
            let due = async {
                self.clock.sleep_until(next).await;
                self.refresh().await;
            };
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = due => {}
            }
        }
    }

    /// When the limit resets, if no start is left: a shard that has to
    /// identify waits until then.
    /// (Or, if the reset time already passed, when the count may be
    /// refreshed next, so a stale answer is not acted on in a loop.)
    pub(crate) fn exhausted_until(&self) -> Option<Mono> {
        let state = self.lock();
        (state.starts.remaining() == 0)
            .then(|| state.starts.resets_at().max(state.starts.next_refresh()))
    }

    /// Marks a shard as waiting to identify until the guard drops.
    pub(crate) fn waiting(self: &Arc<Self>) -> WaitingGuard {
        self.lock().waiting += 1;
        WaitingGuard(Arc::clone(self))
    }

    /// Takes a start for `shard`, which holds a [`waiting`](Self::waiting)
    /// guard and was let through by the identify queue.
    pub(crate) fn take(&self, shard: u32) -> Result<(), StartRefused> {
        let now = self.clock.mono();
        let (taken, remaining, reserve) = {
            let mut state = self.lock();
            let recent_other = state.last_start.is_some_and(|(other, at)| {
                other != shard && now.saturating_duration_since(at) < MASS_WINDOW
            });
            let mass = state.shard_total > 1 && (state.waiting > 1 || recent_other);
            let taken = state
                .starts
                .try_start(now, mass && !self.allow_mass_identify);
            if taken.is_ok() {
                state.last_start = Some((shard, now));
            }
            (taken, state.starts.remaining(), state.starts.reserve())
        };
        if taken.is_ok() {
            self.report(remaining);
            if remaining + 1 == reserve {
                tracing::warn!(
                    remaining,
                    reserve,
                    "the daily session start limit is down to its reserve; only single shards \
                     may identify until it resets"
                );
            }
        }
        taken
    }

    fn due(&self) -> bool {
        let state = self.lock();
        let now = self.clock.mono();
        state.starts.needs_refresh(now) || (state.forced && state.starts.may_refresh(now))
    }

    fn report(&self, remaining: u32) {
        if let Some(sink) = &self.metrics {
            sink.set(
                metrics::GATEWAY_SESSION_STARTS_REMAINING,
                &[],
                f64::from(remaining),
            );
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts a shard as waiting to identify while it lives.
#[derive(Debug)]
pub(crate) struct WaitingGuard(Arc<SessionStartGate>);

impl Drop for WaitingGuard {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.waiting = state.waiting.saturating_sub(1);
    }
}

/// A human-readable duration such as `3 h 12 min`, for messages about the
/// session start limit.
pub fn describe_wait(duration: Duration) -> String {
    let minutes = duration.as_secs().div_ceil(60);
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// The session starts kept for single shards of a bot running
/// `shard_total` shards, unless configured otherwise: `max(5, 2% of the
/// shard count)`, rounded up. A startup or a new generation of shards may
/// identify many shards at once only while the remaining starts cover
/// them plus this reserve.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::identify::default_reserve;
///
/// assert_eq!(default_reserve(16), 5);
/// assert_eq!(default_reserve(1000), 20);
/// ```
#[must_use]
pub fn default_reserve(shard_total: u32) -> u32 {
    shard_total.div_ceil(50).max(MIN_RESERVE)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_model::application::PrivateApplication;
    use rda_model::gateway::GatewayBot;
    use rda_model::user::UserPii;
    use rda_rt::test::TestClock;

    use super::*;
    use crate::rest::{RestError, RestErrorKind};

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    fn limit(remaining: i64) -> GatewayBotSessionStartLimit {
        let json = format!(
            r#"{{"total":1000,"remaining":{remaining},"reset_after":3600000,"max_concurrency":16}}"#
        );
        serde_json::from_str(&json).unwrap()
    }

    #[test]
    fn starts_are_counted_locally_and_the_reserve_is_kept_for_single_shards() {
        let mut starts = SessionStarts::new(&limit(7), at(0), 10);
        assert_eq!((starts.reserve(), starts.max_concurrency()), (5, 16));
        starts.try_start(at(1), true).unwrap();
        starts.try_start(at(1), true).unwrap();
        assert_eq!(starts.remaining(), 5);
        // 5 left, which is not below the reserve of 5.
        starts.try_start(at(1), true).unwrap();
        assert_eq!(
            starts.try_start(at(10), true),
            Err(StartRefused::ReserveReached {
                reset_after: Duration::from_secs(3590)
            })
        );
        for _ in 0..4 {
            starts.try_start(at(10), false).unwrap();
        }
        assert_eq!(
            starts.try_start(at(10), false),
            Err(StartRefused::Exhausted {
                reset_after: Duration::from_secs(3590)
            })
        );
    }

    #[test]
    fn the_reserve_grows_with_the_shard_count_and_refreshes_are_rare() {
        assert_eq!(SessionStarts::new(&limit(1000), at(0), 1000).reserve(), 20);
        let mut starts = SessionStarts::new(&limit(1000), at(0), 1);
        assert!(!starts.needs_refresh(at(599)));
        assert!(starts.needs_refresh(at(600)));
        assert_eq!(starts.next_refresh(), at(600));
        starts.update(&limit(999), at(600));
        assert!(!starts.needs_refresh(at(601)));
        assert!(starts.needs_refresh(at(600 + 3600)), "the limit reset");
    }

    #[test]
    fn a_reset_limit_is_not_asked_for_more_than_once_a_minute() {
        let json = r#"{"total":1000,"remaining":0,"reset_after":0,"max_concurrency":1}"#;
        let mut starts = SessionStarts::new(&serde_json::from_str(json).unwrap(), at(0), 1);
        assert!(!starts.needs_refresh(at(59)));
        assert_eq!(starts.next_refresh(), at(60));
        // No fresh answer: the limit reset, so the count goes back to the
        // total for another day.
        starts.refresh_failed(at(60));
        assert_eq!(starts.remaining(), 1000);
        assert_eq!(starts.resets_at(), at(60 + 24 * 3600));
        assert!(!starts.needs_refresh(at(119)));
    }

    #[test]
    fn a_mass_identify_is_refused_below_the_reserve_even_with_nothing_left() {
        let mut starts = SessionStarts::new(&limit(0), at(0), 10);
        assert!(matches!(
            starts.try_start(at(0), true),
            Err(StartRefused::ReserveReached { .. })
        ));
        assert!(matches!(
            starts.try_start(at(0), false),
            Err(StartRefused::Exhausted { .. })
        ));
        starts.set_shard_total(1000);
        assert_eq!(starts.reserve(), 20);
    }

    /// `GET /gateway/bot` answering with `remaining` (or failing when
    /// `None`), counting the calls.
    #[derive(Debug, Default)]
    struct Rest {
        calls: AtomicU32,
        remaining: Mutex<Option<i64>>,
    }

    impl GatewayRest for Rest {
        fn gateway_bot(&self) -> BoxFuture<'_, Result<GatewayBot, RestError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let remaining = *self.remaining.lock().unwrap();
            Box::pin(async move {
                // Let concurrent callers pile up behind this request.
                tokio::task::yield_now().await;
                let remaining =
                    remaining.ok_or_else(|| RestError::new(RestErrorKind::Other, None))?;
                let json = format!(
                    r#"{{"url":"wss://gateway.discord.gg","shards":2,"session_start_limit":
                    {{"total":1000,"remaining":{remaining},"reset_after":3600000,"max_concurrency":1}}}}"#
                );
                Ok(serde_json::from_str(&json).unwrap())
            })
        }

        fn current_user(&self) -> BoxFuture<'_, Result<UserPii, RestError>> {
            unreachable!()
        }

        fn current_application(&self) -> BoxFuture<'_, Result<PrivateApplication, RestError>> {
            unreachable!()
        }
    }

    fn gate(clock: &TestClock, remaining: i64, shards: u32) -> Arc<SessionStartGate> {
        let clock: Arc<dyn Clock> = Arc::new(clock.clone());
        Arc::new(SessionStartGate::new(&limit(remaining), clock, shards))
    }

    #[test]
    fn a_start_is_mass_while_another_shard_waits_or_just_identified() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let gate = gate(&clock, 5, 10);
        // Alone: the reserve (5) may be used.
        let first = gate.waiting();
        gate.take(0).unwrap();
        drop(first);
        assert_eq!(gate.remaining(), 4);
        // Shard 1 identifies right after shard 0: part of a mass identify.
        let second = gate.waiting();
        assert!(matches!(
            gate.take(1),
            Err(StartRefused::ReserveReached { .. })
        ));
        // Shard 0 again, with shard 1 still waiting.
        let again = gate.waiting();
        assert!(matches!(
            gate.take(0),
            Err(StartRefused::ReserveReached { .. })
        ));
        drop((second, again));
        assert_eq!(gate.remaining(), 4, "refused starts are not counted");
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_shard_uses_the_reserve_and_mass_can_be_allowed() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let gate = gate(&clock, 3, 10);
        clock.advance(MASS_WINDOW).await;
        let _alone = gate.waiting();
        gate.take(4).unwrap();
        assert_eq!(gate.remaining(), 2);

        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let withdrawn = SessionStartGate::new(&limit(3), Arc::clone(&shared), 10)
            .allow_mass_identify()
            .allow_mass_identify_if(false);
        assert!(!withdrawn.allow_mass_identify);
        let allowed =
            Arc::new(SessionStartGate::new(&limit(3), shared, 10).allow_mass_identify_if(true));
        let (_a, _b) = (allowed.waiting(), allowed.waiting());
        for shard in 0..3 {
            allowed.take(shard).unwrap();
        }
        assert!(matches!(
            allowed.take(3),
            Err(StartRefused::Exhausted { .. })
        ));
    }

    #[test]
    fn a_bot_with_one_shard_never_mass_identifies() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let gate = gate(&clock, 2, 1);
        let (_a, _b) = (gate.waiting(), gate.waiting());
        gate.take(0).unwrap();
        gate.take(0).unwrap();
        assert_eq!(gate.exhausted_until(), Some(gate.lock().starts.resets_at()));
    }

    #[tokio::test(start_paused = true)]
    async fn startup_needs_its_starts_plus_the_reserve() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let gate = gate(&clock, 20, 10);
        gate.check_mass(15).unwrap();
        let refused = gate.check_mass(16).unwrap_err();
        assert_eq!(
            refused,
            FatalReason::SessionStartsExhausted {
                reset_after: Duration::from_secs(3600)
            }
        );
        gate.check_mass(1).unwrap();
    }

    #[test]
    fn a_fixed_reserve_replaces_the_default_and_survives_resharding() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let gate = SessionStartGate::new(&limit(20), Arc::clone(&clock), 10).fixed_reserve(12);
        assert_eq!(gate.reserve(), 12);
        gate.check_mass(8).unwrap();
        assert!(gate.check_mass(9).is_err());
        gate.set_shard_total(5000);
        assert_eq!(gate.reserve(), 12, "resharding keeps a fixed reserve");

        let none = SessionStartGate::new(&limit(20), clock, 10).fixed_reserve(0);
        none.check_mass(20).unwrap();
        assert!(none.check_mass(21).is_err());

        let mut starts = SessionStarts::new(&limit(3), at(0), 10);
        starts.set_fixed_reserve(0);
        for _ in 0..3 {
            starts.try_start(at(1), true).unwrap();
        }
        assert!(matches!(
            starts.try_start(at(1), true),
            Err(StartRefused::Exhausted { .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_are_single_flight_and_follow_the_reset() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let rest = Arc::new(Rest::default());
        *rest.remaining.lock().unwrap() = Some(1000);
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let registry = Arc::new(rda_base::metrics::Registry::new());
        let gate = Arc::new(
            SessionStartGate::new(&limit(0), shared, 2)
                .rest(Arc::clone(&rest) as Arc<dyn GatewayRest>)
                .metrics(registry.clone()),
        );
        let gauge = || registry.value(metrics::GATEWAY_SESSION_STARTS_REMAINING, &[]);
        assert_eq!(gauge(), Some(0.0));
        // Fresh: nothing to refresh, and no start until the reset.
        gate.refresh().await;
        assert_eq!(rest.calls.load(Ordering::SeqCst), 0);
        assert_eq!(gate.resets_in(), Duration::from_secs(3600));

        clock.advance(Duration::from_secs(3600)).await;
        tokio::join!(gate.refresh(), gate.refresh(), gate.refresh());
        assert_eq!(rest.calls.load(Ordering::SeqCst), 1, "one request for all");
        assert_eq!((gate.remaining(), gauge()), (1000, Some(1000.0)));

        // A close that ended a shard asks again once a minute passed.
        gate.invalidate();
        gate.refresh().await;
        assert_eq!(rest.calls.load(Ordering::SeqCst), 1);
        clock.advance(MIN_REFRESH_INTERVAL).await;
        *rest.remaining.lock().unwrap() = None;
        gate.refresh().await;
        assert_eq!(rest.calls.load(Ordering::SeqCst), 2);
        assert_eq!(gate.remaining(), 1000, "a failed refresh keeps the count");
    }

    #[tokio::test(start_paused = true)]
    async fn processes_sharing_a_ledger_see_each_others_starts() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let store = Arc::new(rda_store::Memory::new(Arc::clone(&shared)));
        let rest = Arc::new(Rest::default());
        *rest.remaining.lock().unwrap() = Some(40);
        let one = SessionStartGate::new(&limit(100), Arc::clone(&shared), 10)
            .rest(Arc::clone(&rest) as Arc<dyn GatewayRest>)
            .ledger(SessionStartLedger::new(store.clone()));
        let two = SessionStartGate::new(&limit(100), Arc::clone(&shared), 10)
            .ledger(SessionStartLedger::new(store.clone()));
        // Nothing shared yet: both keep their own count.
        two.sync().await;
        assert_eq!(two.remaining(), 100);
        // One process reads Discord's count, which every process takes over.
        clock.advance(Duration::from_secs(3600)).await;
        one.refresh().await;
        two.sync().await;
        assert_eq!((one.remaining(), two.remaining()), (40, 40));
        // A start of either process is seen by the other.
        two.take(1).unwrap();
        two.spend_shared().await;
        one.sync().await;
        assert_eq!((one.remaining(), two.remaining()), (39, 39));
        one.check_mass(34).unwrap();
        assert!(one.check_mass(35).is_err(), "34 plus the reserve of 5");
        // A gate without a ledger is not affected.
        let alone = SessionStartGate::new(&limit(100), shared, 10);
        alone.sync().await;
        alone.spend_shared().await;
        assert_eq!(alone.remaining(), 100);
    }

    #[tokio::test(start_paused = true)]
    async fn the_refresh_task_keeps_the_count_current() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let rest = Arc::new(Rest::default());
        *rest.remaining.lock().unwrap() = Some(990);
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let gate = Arc::new(
            SessionStartGate::new(&limit(1000), shared, 2)
                .rest(Arc::clone(&rest) as Arc<dyn GatewayRest>),
        );
        let stop = tokio::sync::Notify::new();
        let run = gate.run_refresh(stop.notified());
        let check = async {
            clock.advance(REFRESH_EVERY - Duration::from_secs(1)).await;
            assert_eq!(rest.calls.load(Ordering::SeqCst), 0);
            clock.advance(Duration::from_secs(1)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert_eq!(gate.remaining(), 990);
            stop.notify_one();
        };
        tokio::join!(run, check);
    }

    #[test]
    fn waits_are_described_in_hours_and_minutes() {
        assert_eq!(describe_wait(Duration::from_secs(30)), "1 min");
        assert_eq!(describe_wait(Duration::from_secs(7200)), "2 h");
        assert_eq!(
            describe_wait(Duration::from_secs(3 * 3600 + 61)),
            "3 h 2 min"
        );
    }
}
