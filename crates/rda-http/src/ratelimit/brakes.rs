//! The invalid request counter behind the brakes, and [`SharedCounters`] for
//! processes that share one IP address.
//!
//! Cloudflare blocks an IP that makes too many invalid requests (401, 403 and
//! 429 except shared ones) in ten minutes. RDA counts its own invalid requests
//! in the same window and stops sending well before the limit.

// discord: discord-api-docs topics/rate-limits.mdx (Invalid Request Limit:
// 10,000 per 10 minutes; shared-scope 429s are not counted)

use std::fmt;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Mono;

/// Discord's limit of invalid requests per window.
pub const INVALID_REQUEST_LIMIT: u32 = 10_000;

/// The window the limit applies to.
const WINDOW: Duration = Duration::from_secs(600);

/// The window is counted in this many slots (ten seconds each).
const SLOTS: usize = 60;

/// How close the counter is to Discord's limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum BrakeLevel {
    /// Under 80 % of the limit.
    Normal,
    /// 80 % or more: warn and slow down background work.
    Warning,
    /// 95 % or more: only interaction responses are sent.
    Brake,
}

impl BrakeLevel {
    /// The level for `count` invalid requests in the window when `limit` are
    /// allowed: [`Brake`](Self::Brake) from 95 % of `limit`,
    /// [`Warning`](Self::Warning) from 80 %, [`Normal`](Self::Normal) below.
    ///
    /// A `limit` of zero is treated as one.
    ///
    /// ```
    /// use rda_http::ratelimit::BrakeLevel;
    ///
    /// assert_eq!(BrakeLevel::for_count(7_999, 10_000), BrakeLevel::Normal);
    /// assert_eq!(BrakeLevel::for_count(8_000, 10_000), BrakeLevel::Warning);
    /// assert_eq!(BrakeLevel::for_count(9_500, 10_000), BrakeLevel::Brake);
    /// ```
    pub fn for_count(count: u32, limit: u32) -> Self {
        let count = u64::from(count) * 100;
        let limit = u64::from(limit.max(1));
        if count >= limit * 95 {
            Self::Brake
        } else if count >= limit * 80 {
            Self::Warning
        } else {
            Self::Normal
        }
    }
}

/// Invalid requests (401, 403 and 429 except shared ones) in a sliding
/// ten-minute window, the window Discord's invalid request limit uses.
///
/// [`Http`](crate::client::Http) keeps one of these and refuses requests
/// itself when it nears the limit (see [`BrakeLevel`]). Use one directly
/// when sending requests some other way, for example in a REST proxy that
/// forwards requests of several clients from one IP address.
///
/// The window is counted in ten-second slots, so a request leaves it between
/// 590 and 600 seconds after it was made. Times are monotonic
/// ([`Mono`]); time going backwards is ignored.
///
/// ```
/// use std::time::Duration;
///
/// use rda_base::time::Mono;
/// use rda_http::ratelimit::{BrakeLevel, InvalidRequests};
///
/// let mut counter = InvalidRequests::new(10);
/// let now = Mono::ZERO + Duration::from_secs(1);
/// for _ in 0..8 {
///     counter.record(now);
/// }
/// assert_eq!(counter.count(now), 8);
/// assert_eq!(counter.level(now), BrakeLevel::Warning);
/// assert_eq!(counter.count(now + Duration::from_secs(600)), 0);
/// ```
#[derive(Debug)]
pub struct InvalidRequests {
    slots: [u32; SLOTS],
    /// The index (time / slot length) of the newest slot.
    newest: u64,
    limit: u32,
}

impl InvalidRequests {
    /// A counter for `limit` invalid requests per window (Discord's limit
    /// is [`INVALID_REQUEST_LIMIT`]; give a share of it when several
    /// counters stand for one IP address). A `limit` of zero is treated as
    /// one.
    pub fn new(limit: u32) -> Self {
        Self {
            slots: [0; SLOTS],
            newest: 0,
            limit: limit.max(1),
        }
    }

    fn slot_length() -> u64 {
        let nanos = WINDOW.as_nanos() / SLOTS as u128;
        u64::try_from(nanos).unwrap_or(u64::MAX)
    }

    /// Moves the window to `now`, clearing slots that fell out of it.
    fn advance(&mut self, now: Mono) {
        let index = now.as_nanos() / Self::slot_length();
        if index <= self.newest {
            return;
        }
        let stale = (index - self.newest).min(SLOTS as u64);
        for step in 1..=stale {
            let slot = (self.newest + step) % SLOTS as u64;
            self.slots[usize::try_from(slot).unwrap_or(0)] = 0;
        }
        self.newest = index;
    }

    /// The limit the [`level`](Self::level) is measured against.
    pub fn limit(&self) -> u32 {
        self.limit
    }

    /// Counts one invalid request at `now`.
    pub fn record(&mut self, now: Mono) {
        self.advance(now);
        let slot = usize::try_from(self.newest % SLOTS as u64).unwrap_or(0);
        self.slots[slot] = self.slots[slot].saturating_add(1);
    }

    /// Invalid requests in the window ending at `now`.
    pub fn count(&mut self, now: Mono) -> u32 {
        self.advance(now);
        self.slots
            .iter()
            .fold(0_u32, |sum, slot| sum.saturating_add(*slot))
    }

    /// The brake level at `now`.
    pub fn level(&mut self, now: Mono) -> BrakeLevel {
        BrakeLevel::for_count(self.count(now), self.limit)
    }
}

/// An invalid request counter shared by several processes that send from
/// one IP address.
///
/// Discord's invalid request limit counts per IP address, so processes
/// behind one address (several bot processes, or several REST proxies)
/// must add up their invalid requests to know how close the address is to
/// a Cloudflare ban. An implementation keeps one sliding ten-minute window
/// (the same window as [`InvalidRequests`]) in a store every process can
/// reach, such as Redis.
///
/// Callers keep their own [`InvalidRequests`] too and brake on the larger
/// of the two counts, so a slow or unreachable store never lets more
/// requests through than the local count would.
pub trait SharedCounters: MaybeSend + MaybeSync + 'static {
    /// Adds `count` invalid requests, made now, to the shared window and
    /// returns how many the window holds afterwards, across all processes.
    /// A `count` of zero only reads the total.
    ///
    /// The window must forget requests after ten minutes, as
    /// [`InvalidRequests`] does; slots of ten seconds or finer are precise
    /// enough.
    ///
    /// # Errors
    ///
    /// [`SharedCountersError`] when the store cannot be reached or answers
    /// with something unexpected. Callers then go on with their local count.
    fn add_invalid(&self, count: u32) -> BoxFuture<'_, Result<u32, SharedCountersError>>;
}

/// A [`SharedCounters`] store failed.
#[derive(Debug)]
pub struct SharedCountersError {
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl SharedCountersError {
    /// An error caused by `source`. Its message must not contain
    /// credentials, such as a password in a connection URL.
    pub fn new(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

impl fmt::Display for SharedCountersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the shared invalid request counter is unavailable ({}); \
             the local count is used meanwhile",
            self.source
        )
    }
}

impl std::error::Error for SharedCountersError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Mono {
        Mono::ZERO + Duration::from_secs(secs)
    }

    #[test]
    fn levels_follow_the_share_of_the_limit() {
        let mut counter = InvalidRequests::new(100);
        for _ in 0..79 {
            counter.record(at(1));
        }
        assert_eq!(counter.level(at(1)), BrakeLevel::Normal);
        counter.record(at(2));
        assert_eq!(counter.level(at(2)), BrakeLevel::Warning);
        for _ in 0..15 {
            counter.record(at(3));
        }
        assert_eq!(counter.level(at(3)), BrakeLevel::Brake);
    }

    #[test]
    fn old_requests_leave_the_window() {
        let mut counter = InvalidRequests::new(100);
        counter.record(at(0));
        counter.record(at(300));
        assert_eq!(counter.count(at(599)), 2);
        assert_eq!(counter.count(at(610)), 1, "the first slot left the window");
        assert_eq!(counter.count(at(5000)), 0);
    }

    /// A shared counter kept in memory, as a stand-in for a store.
    struct Memory(std::sync::Mutex<u32>);

    impl SharedCounters for Memory {
        fn add_invalid(&self, count: u32) -> BoxFuture<'_, Result<u32, SharedCountersError>> {
            let mut total = self.0.lock().unwrap();
            *total += count;
            let total = *total;
            Box::pin(async move { Ok(total) })
        }
    }

    #[tokio::test]
    async fn shared_counters_are_usable_as_trait_objects() {
        let shared: Box<dyn SharedCounters> = Box::new(Memory(std::sync::Mutex::new(0)));
        assert_eq!(shared.add_invalid(3).await.unwrap(), 3);
        assert_eq!(shared.add_invalid(0).await.unwrap(), 3);
    }

    #[test]
    fn shared_counter_errors_explain_the_fallback() {
        let error = SharedCountersError::new("connection refused");
        let message = error.to_string();
        assert!(message.contains("connection refused"), "{message}");
        assert!(message.contains("local count"), "{message}");
        assert!(std::error::Error::source(&error).is_some());
    }
}
