//! The per-guild 403 breaker: pauses requests to a guild that keeps
//! answering `403 Forbidden`.
//!
//! Every 403 counts toward Discord's invalid request limit, whose overflow
//! gets the bot's IP banned by Cloudflare. A guild where the bot lost its
//! permissions (or one whose members trigger actions the bot may not do)
//! can produce a 403 per event; pausing that guild keeps the rest of the
//! bot clear of the brakes.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use rda_base::time::Mono;

/// How many 403s within [`WINDOW`] pause a guild.
const THRESHOLD: usize = 10;
/// How far back 403s are counted.
const WINDOW: Duration = Duration::from_secs(60);
/// How long a guild stays paused.
const PAUSE: Duration = Duration::from_secs(5 * 60);
/// Above this many tracked guilds, entries with nothing to remember are
/// dropped, so the map stays small however many guilds answer 403 once.
const PRUNE_ABOVE: usize = 256;

#[derive(Debug, Default)]
struct Entry {
    /// When the recent 403s arrived, oldest first.
    hits: VecDeque<Mono>,
    /// Paused until then.
    until: Option<Mono>,
}

impl Entry {
    fn forget_before(&mut self, now: Mono) {
        while self
            .hits
            .front()
            .is_some_and(|hit| now.saturating_duration_since(*hit) >= WINDOW)
        {
            self.hits.pop_front();
        }
        if self.until.is_some_and(|until| now >= until) {
            self.until = None;
        }
    }

    fn is_idle(&self) -> bool {
        self.hits.is_empty() && self.until.is_none()
    }
}

/// The 403s of each guild, keyed by guild ID.
#[derive(Debug, Default)]
pub(crate) struct ForbiddenGuilds(HashMap<u64, Entry>);

impl ForbiddenGuilds {
    /// How long requests to `guild` stay paused, or `None` when they may go.
    pub(crate) fn paused(&mut self, guild: u64, now: Mono) -> Option<Duration> {
        let entry = self.0.get_mut(&guild)?;
        entry.forget_before(now);
        let until = entry.until?;
        Some(until.saturating_duration_since(now))
    }

    /// Records a 403 from `guild`; returns whether this one paused it.
    pub(crate) fn record(&mut self, guild: u64, now: Mono) -> bool {
        if self.0.len() > PRUNE_ABOVE {
            self.0.retain(|_, entry| {
                entry.forget_before(now);
                !entry.is_idle()
            });
        }
        let entry = self.0.entry(guild).or_default();
        entry.forget_before(now);
        if entry.until.is_some() {
            return false;
        }
        entry.hits.push_back(now);
        if entry.hits.len() < THRESHOLD {
            return false;
        }
        entry.hits.clear();
        entry.until = Some(now.saturating_add(PAUSE));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Mono {
        Mono::from_nanos(seconds * 1_000_000_000)
    }

    #[test]
    fn ten_403s_in_a_minute_pause_the_guild_for_five_minutes() {
        let mut guilds = ForbiddenGuilds::default();
        for second in 0..9 {
            assert!(!guilds.record(1, at(second)));
        }
        assert_eq!(guilds.paused(1, at(9)), None);
        assert_eq!(guilds.paused(2, at(9)), None, "an unknown guild");
        assert!(guilds.record(1, at(9)));
        assert_eq!(guilds.paused(1, at(9)), Some(PAUSE));
        assert_eq!(guilds.paused(1, at(309)), None, "the pause ended");
        assert!(!guilds.record(1, at(309)), "counting starts over");
    }

    #[test]
    fn old_403s_and_other_guilds_do_not_count() {
        let mut guilds = ForbiddenGuilds::default();
        for second in 0..9 {
            guilds.record(1, at(second));
        }
        assert!(!guilds.record(2, at(10)), "another guild");
        assert!(
            !guilds.record(1, at(61)),
            "the first 403s are over a minute old"
        );
        assert_eq!(guilds.paused(1, at(61)), None);
    }

    #[test]
    fn idle_guilds_are_pruned() {
        let mut guilds = ForbiddenGuilds::default();
        for guild in 0..=PRUNE_ABOVE as u64 {
            guilds.record(guild, at(0));
        }
        guilds.record(9_999, at(120));
        assert_eq!(guilds.0.len(), 1, "only the guild just recorded");
    }
}
