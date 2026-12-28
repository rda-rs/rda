//! Counting the `GUILD_CREATE`s of a guild that were lost, so a guild
//! whose `GUILD_CREATE` never arrives whole is reported loudly once
//! instead of quietly refetched on every session.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! A `GUILD_CREATE` too large for the shard's message limit, or one that
//! does not parse, is lost; with the cache the guild is fetched over REST
//! instead, every time. That keeps the bot working, but a guild that is
//! always too large (or a payload shape RDA cannot read) would otherwise
//! go unnoticed: [`LOUD_AFTER`] losses in a row log one error and count
//! in `rda_gateway_guild_oversized_repeated_total{shard}`.
//!
//! One [`LostGuildCreates`] belongs to one bot: every shard's processing
//! task counts into it (see
//! [`Stages::lost_guild_creates`](crate::pipeline::process::Stages::lost_guild_creates)),
//! so a guild that moves to another shard when the bot is resharded keeps
//! its count. A gateway proxy, which publishes events instead of running
//! the processing stages, counts into one with [`LostGuildCreates::lost`]
//! and [`LostGuildCreates::forget`] itself.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use rda_base::metrics::{self, MetricsSink};
use rda_model::id::GuildId;

/// The loss of a guild's `GUILD_CREATE`, counted in a row, at which it is
/// logged as an error.
pub const LOUD_AFTER: u32 = 3;

/// Why a guild's `GUILD_CREATE` was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Loss {
    /// It was larger than the shard's message limit and was dropped.
    Oversized,
    /// It did not parse.
    Unparsed,
}

impl Loss {
    fn describe(self) -> &'static str {
        match self {
            Self::Oversized => "larger than the shard's message limit",
            Self::Unparsed => "did not parse",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::Oversized => {
                "raise the shard's message limit (`ShardOptions::max_message`) so it can arrive whole"
            }
            Self::Unparsed => {
                "the payload has a shape RDA cannot read; report it with the logged parse error"
            }
        }
    }
}

/// How many `GUILD_CREATE`s in a row each guild of a bot lost.
///
/// Holds an entry only for a guild whose last `GUILD_CREATE` was lost: a
/// `GUILD_CREATE` that arrives whole removes it, and so does the bot
/// leaving the guild, so it never outgrows the bot's guilds. Share one
/// (in an [`Arc`](std::sync::Arc)) between all shards of a process, and
/// keep it across reshards, so a guild's count does not start over when
/// it moves to another shard or a new generation of shards.
///
/// The counts live in memory and are never shared between processes:
/// after a restart every guild starts at zero again.
#[derive(Debug, Default)]
pub struct LostGuildCreates {
    counts: Mutex<HashMap<GuildId, u32>>,
}

impl LostGuildCreates {
    /// No guild has lost a `GUILD_CREATE` yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a lost `GUILD_CREATE` of guild `guild` on shard `shard`,
    /// `bytes` long; returns how many were lost in a row. The
    /// [`LOUD_AFTER`]th logs an error and counts in `metrics`, later ones
    /// log a warning. `shard` only labels the log lines and the metric:
    /// the count is per guild, whatever shard reported it.
    pub fn lost(
        &self,
        shard: u32,
        guild: GuildId,
        loss: Loss,
        bytes: usize,
        metrics: Option<&dyn MetricsSink>,
    ) -> u32 {
        let count = {
            let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
            let count = counts.entry(guild).or_insert(0);
            *count = count.saturating_add(1);
            *count
        };
        let guild_id = guild.get();
        match count.cmp(&LOUD_AFTER) {
            std::cmp::Ordering::Less => tracing::debug!(
                shard,
                guild = guild_id,
                event = "GUILD_CREATE",
                bytes,
                times = count,
                "a guild's GUILD_CREATE was lost ({}); it is fetched over REST instead",
                loss.describe()
            ),
            std::cmp::Ordering::Equal => {
                tracing::error!(
                    shard,
                    guild = guild_id,
                    event = "GUILD_CREATE",
                    bytes,
                    times = count,
                    "the GUILD_CREATE of guild {guild_id} ({bytes} bytes) was lost {count} times in a row: it {}. The guild is fetched over REST each time, which restores its structure but not its members, voice states or presences; {}",
                    loss.describe(),
                    loss.advice()
                );
                if let Some(metrics) = metrics {
                    metrics.increment(
                        metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL,
                        &[&shard.to_string()],
                    );
                }
            }
            std::cmp::Ordering::Greater => tracing::warn!(
                shard,
                guild = guild_id,
                event = "GUILD_CREATE",
                bytes,
                times = count,
                "the GUILD_CREATE of guild {guild_id} was lost again ({}); it is fetched over REST instead",
                loss.describe()
            ),
        }
        count
    }

    /// Guild `guild`'s `GUILD_CREATE` arrived whole, or the bot left the
    /// guild: its count starts over.
    pub fn forget(&self, guild: GuildId) {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&guild);
    }

    /// How many guilds have lost their last `GUILD_CREATE`.
    pub fn len(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether no guild has lost its last `GUILD_CREATE`.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rda_base::metrics::Registry;
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Level, Metadata, Subscriber};

    use super::*;

    /// Counts the events logged at `error` and at `warn`.
    #[derive(Clone, Default)]
    struct Levels {
        errors: Arc<AtomicUsize>,
        warnings: Arc<AtomicUsize>,
    }

    impl Subscriber for Levels {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            match *event.metadata().level() {
                Level::ERROR => self.errors.fetch_add(1, Ordering::Relaxed),
                Level::WARN => self.warnings.fetch_add(1, Ordering::Relaxed),
                _ => 0,
            };
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    fn guild(id: u64) -> GuildId {
        GuildId::new(id).unwrap()
    }

    #[test]
    fn the_third_loss_in_a_row_is_an_error_counted_once() {
        let levels = Levels::default();
        let _guard = crate::test_logs::set_default(levels.clone());
        let registry = Registry::new();
        let counted = || registry.value(metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL, &["2"]);
        let lost = LostGuildCreates::default();
        let loss = |guild: GuildId, kind| lost.lost(2, guild, kind, 40_000_000, Some(&registry));

        assert_eq!(loss(guild(1), Loss::Oversized), 1);
        assert_eq!(loss(guild(1), Loss::Unparsed), 2);
        // Another guild counts on its own.
        assert_eq!(loss(guild(9), Loss::Oversized), 1);
        assert_eq!(levels.errors.load(Ordering::Relaxed), 0);
        assert_eq!(counted(), None);

        assert_eq!(loss(guild(1), Loss::Oversized), 3);
        assert_eq!(levels.errors.load(Ordering::Relaxed), 1);
        assert_eq!(counted(), Some(1.0));

        // Later losses warn and are not counted again.
        assert_eq!(loss(guild(1), Loss::Oversized), 4);
        assert_eq!(loss(guild(1), Loss::Oversized), 5);
        assert_eq!(levels.errors.load(Ordering::Relaxed), 1);
        assert_eq!(levels.warnings.load(Ordering::Relaxed), 2);
        assert_eq!(counted(), Some(1.0));
        assert_eq!(lost.len(), 2);

        // A whole GUILD_CREATE starts over, and the entry goes.
        lost.forget(guild(1));
        assert_eq!(lost.len(), 1);
        assert_eq!(loss(guild(1), Loss::Oversized), 1);
        assert_eq!(loss(guild(1), Loss::Oversized), 2);
        assert_eq!(loss(guild(1), Loss::Oversized), 3);
        assert_eq!(levels.errors.load(Ordering::Relaxed), 2);
        assert_eq!(counted(), Some(2.0));
    }
}
