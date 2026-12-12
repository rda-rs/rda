//! The invalid request counter behind the brakes.
//!
//! Cloudflare blocks an IP that makes too many invalid requests (401, 403 and
//! 429 except shared ones) in ten minutes. RDA counts its own invalid requests
//! in the same window and stops sending well before the limit.

// discord: discord-api-docs topics/rate-limits.mdx (Invalid Request Limit:
// 10,000 per 10 minutes; shared-scope 429s are not counted)

use std::time::Duration;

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

/// Invalid requests in a sliding ten-minute window.
#[derive(Debug)]
pub(crate) struct InvalidRequests {
    slots: [u32; SLOTS],
    /// The index (time / slot length) of the newest slot.
    newest: u64,
    limit: u32,
}

impl InvalidRequests {
    /// A counter for `limit` invalid requests per window.
    pub(crate) fn new(limit: u32) -> Self {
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

    /// Counts one invalid request at `now`.
    pub(crate) fn record(&mut self, now: Mono) {
        self.advance(now);
        let slot = usize::try_from(self.newest % SLOTS as u64).unwrap_or(0);
        self.slots[slot] = self.slots[slot].saturating_add(1);
    }

    /// Invalid requests in the window ending at `now`.
    pub(crate) fn count(&mut self, now: Mono) -> u32 {
        self.advance(now);
        self.slots
            .iter()
            .fold(0_u32, |sum, slot| sum.saturating_add(*slot))
    }

    /// The brake level at `now`.
    pub(crate) fn level(&mut self, now: Mono) -> BrakeLevel {
        let count = u64::from(self.count(now)) * 100;
        let limit = u64::from(self.limit);
        if count >= limit * 95 {
            BrakeLevel::Brake
        } else if count >= limit * 80 {
            BrakeLevel::Warning
        } else {
            BrakeLevel::Normal
        }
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
}
