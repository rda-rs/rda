//! [`CatchUp`]: how a worker paces job starts while it is behind, and the
//! governor that applies it.

use std::time::Duration;

use rda_base::time::Mono;
use rda_http::client::Priority;

/// How a [`Worker`](super::Worker) behaves when it falls behind its queue,
/// for example after an outage, when thousands of jobs are overdue at
/// once: set it for all workers with [`Jobs::catch_up`](super::Jobs::catch_up)
/// or for one with [`Worker::catch_up`](super::Worker::catch_up).
///
/// A worker is *behind* when the oldest due job it claims has waited
/// longer than the [`lag`](Self::lag) threshold since it became due. It
/// then enters *catch-up mode*:
///
/// - Job starts go through a token bucket: at most
///   [`rate`](Self::rate) jobs per period, with bursts of up to
///   [`burst`](Self::burst) jobs. Without [`without_rest_budget`], the
///   rate is also held to half of the REST client's share of the global
///   rate limit for background requests (the share
///   [`Priority::Background`] gets when requests compete), since most jobs
///   call Discord: with the default limit of 50 requests per second that is
///   7.5 jobs per second.
/// - That can be too slow: more jobs come than that, or very many were due
///   at the same moment. When the delay has not become shorter after
///   another threshold's time, the pace doubles, again and again until it
///   does, and a warning says so. The requests of jobs still wait for those
///   that answer users, which go first when both compete. A
///   [`rate`](Self::rate) you set is never exceeded; then there is only the
///   warning.
/// - The worker claims a look-ahead [`window`](Self::window) of due jobs
///   and starts them [partition](super::Schedule::partition) by partition
///   in turn, highest effective priority first, so a partition with a
///   large backlog does not hold back the others.
///
/// It leaves catch-up mode once the oldest due job it holds has waited
/// less than half the threshold (or nothing is due), so it does not flap
/// at the boundary, and starts jobs as fast as its concurrency allows
/// again. The mode is reported by
/// [`Jobs::is_catching_up`](super::Jobs::is_catching_up), the
/// [`JOBS_CATCH_UP`](crate::metrics::JOBS_CATCH_UP) gauge, and an `info`
/// log line when it starts and ends.
///
/// [`without_rest_budget`]: Self::without_rest_budget
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda::jobs::CatchUp;
///
/// // Behind after 5 minutes; then at most 5 jobs per second.
/// let catch_up = CatchUp::new()
///     .lag(Duration::from_secs(300))
///     .rate(5, Duration::from_secs(1));
/// # let _ = catch_up;
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CatchUp {
    enabled: bool,
    lag: Option<Duration>,
    jobs: u32,
    per: Duration,
    /// Whether [`rate`](Self::rate) was called, so the pace is an order.
    fixed: bool,
    burst: u32,
    window: usize,
    follow_rest: bool,
}

impl CatchUp {
    /// The defaults: behind after twice the worker's
    /// [poll interval](super::Worker::poll_interval) (one minute with the
    /// default interval), then at most 20 jobs per second in bursts of up
    /// to 10, held to the REST budget for background work, with a
    /// look-ahead window of 64 jobs.
    pub const fn new() -> Self {
        Self {
            enabled: true,
            lag: None,
            jobs: 20,
            per: Duration::from_secs(1),
            fixed: false,
            burst: 10,
            window: 64,
            follow_rest: true,
        }
    }

    /// Never enters catch-up mode: the worker always starts due jobs as
    /// fast as its concurrency allows, in the order the store hands them
    /// out. Use it for queues whose jobs do not call Discord and must not
    /// be paced.
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::new()
        }
    }

    /// Enters catch-up mode when the oldest due job has waited longer than
    /// `threshold` (default: twice the worker's poll interval). Lag is
    /// measured on the store's clock, from the time a job became due (its
    /// run time, or the lapse of an earlier claim) to its claim. A
    /// threshold under one second is raised to that.
    #[must_use]
    pub const fn lag(mut self, threshold: Duration) -> Self {
        self.lag = Some(threshold);
        self
    }

    /// Starts at most `jobs` jobs per `per` in catch-up mode (default 20
    /// per second); `jobs` is at least 1 and `per` at least one
    /// millisecond. The rate is per worker, so per process and queue.
    ///
    /// A rate that is set is kept whatever happens: when more jobs come than
    /// that, the queue falls further behind, and the worker warns. Without
    /// one, the pace rises until the delay becomes shorter.
    #[must_use]
    pub const fn rate(mut self, jobs: u32, per: Duration) -> Self {
        self.jobs = if jobs == 0 { 1 } else { jobs };
        self.per = if per.is_zero() {
            Duration::from_millis(1)
        } else {
            per
        };
        self.fixed = true;
        self
    }

    /// Lets up to `jobs` jobs start at once in catch-up mode before the
    /// [rate](Self::rate) applies (default 10, at least 1).
    #[must_use]
    pub const fn burst(mut self, jobs: u32) -> Self {
        self.burst = if jobs == 0 { 1 } else { jobs };
        self
    }

    /// How many due jobs the worker claims ahead in catch-up mode to
    /// choose fairly between partitions (default 64, at least its free
    /// concurrency). A larger window spreads starts over more partitions
    /// when one partition's backlog is dense, at the cost of holding more
    /// claims: other workers cannot take the claimed jobs until this one
    /// starts them or its claims lapse. Claims in the window are renewed
    /// like those of running jobs, and put back without using an attempt
    /// when the worker stops.
    #[must_use]
    pub const fn window(mut self, jobs: usize) -> Self {
        self.window = jobs;
        self
    }

    /// Lets the catch-up run at its own rate, for jobs that make no REST
    /// requests. By default the rate is also held to half of the REST client's
    /// share of the global rate limit for background requests; see [`CatchUp`].
    #[must_use]
    pub const fn without_rest_budget(self) -> Self {
        self.without_rest_budget_if(true)
    }

    /// Leaves the REST budget out like
    /// [`without_rest_budget`](Self::without_rest_budget) if `condition` is true
    /// and follows it (the default) if it is false.
    #[must_use]
    pub const fn without_rest_budget_if(mut self, condition: bool) -> Self {
        self.follow_rest = !condition;
        self
    }
}

impl Default for CatchUp {
    fn default() -> Self {
        Self::new()
    }
}

/// A change of a [`Governor`]'s mode.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Started,
    /// The delay did not become shorter at the pace so far. Told once for each
    /// time the worker is behind; `faster` when the pace rises from now on.
    Losing {
        faster: bool,
    },
    Finished,
}

/// Applies a [`CatchUp`] for one worker: decides when it is behind and
/// paces job starts with a token bucket on the monotonic clock.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
pub(super) struct Governor {
    enabled: bool,
    threshold: Duration,
    /// The time one token takes to refill, at first and now.
    first_interval: Duration,
    interval: Duration,
    /// Whether the pace may rise above the first one.
    may_rise: bool,
    /// The lag at the last look at whether it shrinks, and when that was.
    mark: (Duration, Mono),
    /// Whether [`Change::Losing`] was told.
    told: bool,
    burst: u32,
    window: usize,
    active: bool,
    tokens: u32,
    /// The moment `tokens` was last brought up to date: whole intervals
    /// since then have not been added yet.
    stamp: Mono,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl Governor {
    /// A governor for `config` in a worker with `poll_interval`, whose
    /// REST client's share of the global limit is `rest_share` requests
    /// per second.
    pub(super) fn new(config: CatchUp, poll_interval: Duration, rest_share: u32) -> Self {
        let threshold = config
            .lag
            .unwrap_or(poll_interval.saturating_mul(2))
            .max(Duration::from_secs(1));
        let mut interval = config.per / config.jobs;
        if config.follow_rest {
            // Half of the background weight's part of the share: weights
            // add up to 100 (realtime 60, background 30, bulk 10).
            let per_second =
                u64::from(rest_share.max(1)) * u64::from(Priority::Background.weight());
            let nanos = 2 * 100 * 1_000_000_000 / per_second.max(1);
            interval = interval.max(Duration::from_nanos(nanos));
        }
        let interval = interval.max(Duration::from_nanos(1));
        Self {
            enabled: config.enabled,
            threshold,
            first_interval: interval,
            interval,
            may_rise: !config.fixed,
            mark: (Duration::ZERO, Mono::ZERO),
            told: false,
            burst: config.burst,
            window: config.window,
            active: false,
            tokens: config.burst,
            stamp: Mono::ZERO,
        }
    }

    /// Whether the worker is in catch-up mode.
    pub(super) fn is_active(&self) -> bool {
        self.active
    }

    /// The lag above which the worker is behind.
    pub(super) fn threshold(&self) -> Duration {
        self.threshold
    }

    /// Takes in the current `lag` of the oldest due job at `now`, and
    /// returns the change of mode it causes.
    pub(super) fn observe(&mut self, lag: Duration, now: Mono) -> Option<Change> {
        if !self.enabled {
            return None;
        }
        if !self.active && lag > self.threshold {
            self.active = true;
            self.tokens = self.burst;
            self.stamp = now;
            self.interval = self.first_interval;
            self.mark = (lag, now);
            self.told = false;
            return Some(Change::Started);
        }
        if self.active && lag < self.threshold / 2 {
            self.active = false;
            return Some(Change::Finished);
        }
        let (before, since) = self.mark;
        let passed = now.saturating_duration_since(since);
        if self.active && passed >= self.threshold {
            self.mark = (lag, now);
            // A lag that shrinks by less than a tenth of the time that
            // passes would take ten times as long as the outage did.
            if lag.saturating_add(passed / 10) > before {
                if self.may_rise {
                    self.interval = (self.interval / 2).max(Duration::from_nanos(1));
                }
                if !std::mem::replace(&mut self.told, true) {
                    return Some(Change::Losing {
                        faster: self.may_rise,
                    });
                }
            }
        }
        None
    }

    /// How many jobs the worker may hold claimed, running or not, when
    /// `free` more may run: `free` outside catch-up mode, the window in it.
    pub(super) fn window(&self, free: usize) -> usize {
        if self.active {
            free.max(self.window)
        } else {
            free
        }
    }

    /// Takes up to `want` tokens at `now` and returns how many jobs may
    /// start: all of them outside catch-up mode.
    pub(super) fn take(&mut self, want: usize, now: Mono) -> usize {
        if !self.active {
            return want;
        }
        self.refill(now);
        let taken = want.min(self.tokens as usize);
        // `taken` is at most `tokens`, a `u32`.
        self.tokens -= u32::try_from(taken).unwrap_or(self.tokens);
        taken
    }

    /// When the next token is available, if the bucket is empty.
    pub(super) fn next_token(&self) -> Mono {
        self.stamp.saturating_add(self.interval)
    }

    /// Adds the tokens refilled since the last update.
    fn refill(&mut self, now: Mono) {
        if self.tokens >= self.burst {
            self.stamp = now;
            return;
        }
        let elapsed = now.saturating_duration_since(self.stamp).as_nanos();
        let whole = elapsed / self.interval.as_nanos();
        let missing = u128::from(self.burst - self.tokens);
        if whole >= missing {
            self.tokens = self.burst;
            self.stamp = now;
        } else {
            // `whole` is below `missing`, which fits a `u32`.
            let whole = u32::try_from(whole).unwrap_or(0);
            self.tokens += whole;
            self.stamp = self
                .stamp
                .saturating_add(self.interval.saturating_mul(whole));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Mono {
        Mono::ZERO.saturating_add(Duration::from_millis(millis))
    }

    fn unpaced() -> CatchUp {
        CatchUp::new().without_rest_budget()
    }

    #[test]
    fn enters_above_the_threshold_and_leaves_below_half_of_it() {
        let mut governor = Governor::new(unpaced(), Duration::from_secs(30), 50);
        assert_eq!(governor.threshold(), Duration::from_secs(60));
        assert_eq!(governor.observe(Duration::from_secs(60), at(0)), None);
        assert_eq!(
            governor.observe(Duration::from_secs(61), at(0)),
            Some(Change::Started)
        );
        assert!(governor.is_active());
        assert_eq!(governor.observe(Duration::from_secs(45), at(0)), None);
        assert_eq!(
            governor.observe(Duration::from_secs(29), at(0)),
            Some(Change::Finished)
        );
        assert!(!governor.is_active());
        let mut off = Governor::new(CatchUp::disabled(), Duration::from_secs(30), 50);
        assert_eq!(off.observe(Duration::from_secs(3600), at(0)), None);
        assert_eq!(off.take(100, at(0)), 100);
    }

    #[test]
    fn the_window_looks_ahead_only_in_catch_up_mode() {
        let mut governor = Governor::new(unpaced().window(32), Duration::from_secs(30), 50);
        assert_eq!(governor.window(4), 4);
        governor.observe(Duration::from_secs(3600), at(0));
        assert_eq!(governor.window(4), 32);
        assert_eq!(governor.window(40), 40);
    }

    #[test]
    fn starts_are_paced_to_the_rate_after_a_burst() {
        let config = unpaced().rate(10, Duration::from_secs(1)).burst(3);
        let mut governor = Governor::new(config, Duration::from_secs(30), 50);
        assert_eq!(governor.take(100, at(0)), 100, "unpaced outside catch-up");
        governor.observe(Duration::from_secs(3600), at(0));
        assert_eq!(governor.take(100, at(0)), 3);
        assert_eq!(governor.take(100, at(50)), 0);
        assert_eq!(governor.next_token(), at(100));
        assert_eq!(governor.take(100, at(100)), 1);
        assert_eq!(governor.take(100, at(350)), 2);
        // Leftover time counts towards the next token.
        assert_eq!(governor.take(100, at(400)), 1);
        // Idle time refills up to the burst only.
        assert_eq!(governor.take(100, at(10_000)), 3);
        // Over any period, starts stay within rate × time + burst.
        let mut started = 0;
        for millis in (10_000..=20_000).step_by(7) {
            started += governor.take(100, at(millis));
        }
        assert!(started <= 100 + 3, "{started}");
        assert!(started >= 99, "{started}");
    }

    #[test]
    fn the_pace_rises_while_the_queue_does_not_get_shorter() {
        let secs = Duration::from_secs;
        let mut governor = Governor::new(CatchUp::new(), secs(30), 50);
        let first = governor.interval;
        governor.observe(secs(100), at(0));
        assert_eq!(governor.observe(secs(110), at(59_000)), None, "too early");
        assert_eq!(
            governor.observe(secs(110), at(60_000)),
            Some(Change::Losing { faster: true })
        );
        assert_eq!(governor.interval, first / 2);
        assert_eq!(governor.observe(secs(115), at(120_000)), None, "told");
        assert_eq!(governor.interval, first / 4);
        // It gains now, so this pace is enough.
        assert_eq!(governor.observe(secs(80), at(180_000)), None);
        assert_eq!(governor.interval, first / 4);
        assert_eq!(
            governor.observe(secs(20), at(200_000)),
            Some(Change::Finished)
        );
        governor.observe(secs(100), at(300_000));
        assert_eq!(governor.interval, first, "the next time starts slowly");
    }

    #[test]
    fn a_rate_that_was_set_is_kept() {
        let secs = Duration::from_secs;
        let config = unpaced().rate(5, secs(1));
        let mut governor = Governor::new(config, secs(30), 50);
        governor.observe(secs(100), at(0));
        assert_eq!(
            governor.observe(secs(160), at(60_000)),
            Some(Change::Losing { faster: false })
        );
        assert_eq!(governor.interval, Duration::from_millis(200));
    }

    #[test]
    fn the_rest_budget_caps_the_rate() {
        // 50 requests per second: background gets 30 % of them, half of
        // that is 7.5 per second, one start every 133 ms.
        let governor = Governor::new(CatchUp::new(), Duration::from_secs(30), 50);
        assert_eq!(governor.interval, Duration::from_nanos(133_333_333));
        // A larger limit leaves the configured rate in charge.
        let governor = Governor::new(CatchUp::new(), Duration::from_secs(30), 500);
        assert_eq!(governor.interval, Duration::from_millis(50));
        let governor = Governor::new(CatchUp::new().lag(Duration::ZERO), Duration::ZERO, 50);
        assert_eq!(governor.threshold(), Duration::from_secs(1));
    }
}
