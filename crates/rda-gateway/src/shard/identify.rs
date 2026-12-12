//! Local accounting of the daily session start limit.
//!
//! Every IDENTIFY uses one of the bot's daily session starts. Running out
//! makes Discord end all sessions and reset the bot token, so RDA counts
//! starts locally from the last `GET /gateway/bot` answer, refreshes that
//! answer rarely (one request for all shards), and keeps a reserve that only
//! single-shard reconnects may use: a mass re-identify after an outage must
//! not drain the limit.

use std::time::Duration;

use rda_base::time::Mono;
use rda_model::gateway::GatewayBotSessionStartLimit;

/// How often the limit is refreshed even when nothing happened.
const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);

/// The smallest reserve, whatever the shard count.
const MIN_RESERVE: u32 = 5;

/// Why a session start was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StartRefused {
    /// No session starts are left until the limit resets in `reset_after`.
    Exhausted {
        /// Time until the limit resets.
        reset_after: Duration,
    },
    /// Only the reserve is left, and this start is part of a multi-shard
    /// (mass) identify.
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
            reserve: reserve(shard_total),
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
    /// `max(5, 2% of the shard count)`.
    pub fn reserve(&self) -> u32 {
        self.reserve
    }

    /// Whether the count should be refreshed from `GET /gateway/bot`: the
    /// limit has reset, or ten minutes passed since the last fetch. Also
    /// refresh after a 4004 or 4010-4014 close.
    pub fn needs_refresh(&self, now: Mono) -> bool {
        now >= self.resets_at || now.saturating_duration_since(self.fetched_at) >= REFRESH_EVERY
    }

    /// Takes one session start at `now`. `mass` marks a start that is part
    /// of identifying several shards at once (startup, or recovering from an
    /// outage); those may not use the reserve.
    ///
    /// # Errors
    ///
    /// [`StartRefused`] when no start (or only the reserve) is left.
    pub fn try_start(&mut self, now: Mono, mass: bool) -> Result<(), StartRefused> {
        let reset_after = self.resets_at.saturating_duration_since(now);
        if self.remaining == 0 {
            return Err(StartRefused::Exhausted { reset_after });
        }
        if mass && self.remaining < self.reserve {
            return Err(StartRefused::ReserveReached { reset_after });
        }
        self.remaining -= 1;
        Ok(())
    }
}

fn reserve(shard_total: u32) -> u32 {
    shard_total.div_ceil(50).max(MIN_RESERVE)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        starts.update(&limit(999), at(600));
        assert!(!starts.needs_refresh(at(601)));
        assert!(starts.needs_refresh(at(600 + 3600)), "the limit reset");
    }
}
