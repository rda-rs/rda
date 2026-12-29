//! How a bot's shards are divided and started: [`Sharding`], given to
//! [`ClientBuilder::sharding`].
//!
//! [`ClientBuilder::sharding`]: super::ClientBuilder::sharding

use std::fmt;
use std::sync::Arc;

use rda_store::identify::IdentifyQueue;

use crate::config::ShardRange;

/// How many shards the bot has, which of them this process runs, and how
/// they start; see [`ClientBuilder::sharding`](super::ClientBuilder::sharding).
///
/// Most bots need none of it: without a `Sharding` the client runs the
/// number of shards Discord recommends, all in one process, and reshards
/// when Discord asks for more. It is for bots that split their shards over
/// several processes, bots with large bot sharding, and bots that start very
/// often.
///
/// Start with [`range`](Self::range) to choose the shards in code, or with
/// [`new`](Self::new) to change only the rest.
///
/// # Examples
///
/// ```no_run
/// use rda::client::Sharding;
/// use rda::config::ShardRange;
/// use rda::prelude::*;
///
/// # async fn run(token: rda::model::secret::Token, ordinal: u32) -> rda::Result {
/// // 64 shards, 16 per process: process 2 runs shards 32..48.
/// let range = ShardRange::from_ordinal(ordinal, 16, 64)?;
/// Client::builder(token)
///     .sharding(Sharding::range(range).session_start_reserve(20))
///     .run()
///     .await
/// # }
/// ```
#[derive(Clone)]
#[must_use = "give it to `ClientBuilder::sharding`"]
pub struct Sharding {
    pub(super) range: Option<ShardRange>,
    pub(super) multiple: Option<u32>,
    /// Whether close code 4011 starts a new generation of shards.
    pub(super) reshards: bool,
    /// Whether a mass identify may use the session start reserve.
    pub(super) allow_mass_identify: bool,
    /// The session start reserve, when set instead of the default.
    pub(super) session_start_reserve: Option<u32>,
    /// Wins over the identify queue of the store.
    pub(super) identify_queue: Option<Arc<dyn IdentifyQueue>>,
}

impl Sharding {
    /// The shards of the client's
    /// [configuration](super::ClientBuilder::config) (its `shards` value),
    /// or without one as many as Discord recommends, all in this process.
    pub const fn new() -> Self {
        Self {
            range: None,
            multiple: None,
            reshards: true,
            allow_mass_identify: false,
            session_start_reserve: None,
            identify_queue: None,
        }
    }

    /// Runs only the shards in `range` (of `range.total()` shards), so that
    /// several processes together run all of the bot's shards; a full
    /// range runs every shard with a fixed shard count. It wins over the
    /// shards of a [configuration](super::ClientBuilder::config).
    ///
    /// The processes must pace IDENTIFY together: give them a
    /// [store](super::ClientBuilder::store) on Redis (`Store::redis`,
    /// feature `redis`), which brings a shared identify queue, or a shared
    /// [`identify_queue`](Self::identify_queue). Without either, each
    /// process paces only its own shards and may exceed Discord's identify
    /// limit when they start at the same time. With
    /// [`persist_sessions`] on a shared store,
    /// each shard's session lease also keeps two processes from running
    /// the same shard: the second waits until the first releases it.
    ///
    /// When the client starts it checks the range against the bot's
    /// `max_concurrency` and fails if it does not own whole identify
    /// buckets ([`ShardRange::is_aligned`]).
    ///
    /// Events without a guild (direct messages, entitlements) arrive on
    /// shard 0 only, so only the process running shard 0 receives them.
    ///
    #[cfg_attr(
        feature = "persist",
        doc = "[`persist_sessions`]: super::ClientBuilder::persist_sessions"
    )]
    #[cfg_attr(
        not(feature = "persist"),
        doc = "[`persist_sessions`]: crate#feature-flags"
    )]
    pub const fn range(range: ShardRange) -> Self {
        let mut sharding = Self::new();
        sharding.range = Some(range);
        sharding
    }

    /// Declares the shard number Discord assigned the bot when it moved it
    /// to large bot sharding (it is in the system DM and email about the
    /// move): the total shard count must be a multiple of it, or Discord
    /// closes every connection with close code 4010 (invalid shard).
    ///
    /// [`build`](super::ClientBuilder::build) refuses a [range](Self::range)
    /// (set here or in the configuration) whose total is not a multiple, and
    /// [`Client::run`](super::Client::run) refuses to start when the shard
    /// count Discord recommends is not one either, which means the declared
    /// number is wrong. A bot without large bot sharding does not need this.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::client::Sharding;
    /// use rda::config::ShardRange;
    ///
    /// # fn main() -> rda::Result {
    /// // Assigned 16: 128 shards are fine, 120 would be refused.
    /// let sharding = Sharding::range(ShardRange::new(0, 32, 128)?).multiple_of(16);
    /// # let _ = sharding;
    /// # Ok(()) }
    /// ```
    pub const fn multiple_of(mut self, assigned: u32) -> Self {
        self.multiple = Some(assigned);
        self
    }

    /// Stops the bot when Discord requires more shards, instead of
    /// resharding.
    ///
    /// Discord closes a shard with close code 4011 (sharding required)
    /// when the bot has grown into more guilds than its shard count
    /// allows. Without a [range](Self::range), the client by default starts
    /// a new generation of shards with the count Discord now recommends next
    /// to the running ones, and cuts over once every new shard is connected:
    ///
    /// - No event is lost: the old shards keep delivering until the cut-over,
    ///   and the processing of what they received finishes after it.
    /// - No event is handled twice: while both generations run, a dispatch
    ///   is handled once, from whichever generation delivered it first (by
    ///   its event name and payload, for 30 seconds after the cut-over).
    /// - Events of one guild may arrive from both generations around the
    ///   cut-over, so one can overtake an earlier one by the lag between the
    ///   two connections.
    /// - Commands (presence, member requests, voice) go to the new shards
    ///   after the cut-over; health reports and shard-affine jobs follow the
    ///   new shard count.
    ///
    /// The guilds of the shard that was closed receive no events until the
    /// new generation is connected. The new shards identify at the pace of
    /// the identify queue, so the cut-over of a large bot takes a while.
    ///
    /// With a range (shards split across processes) and a
    /// [store](super::ClientBuilder::store) the processes share (Redis,
    /// PostgreSQL), the processes reshard together instead: the one whose
    /// shard got 4011 asks for a new shard generation in the store, every
    /// process starts its range scaled to the new count with the new shards'
    /// events withheld from handlers, and all of them cut over once every new
    /// shard of every process is connected. Each keeps its old shards for
    /// five seconds after it saw the cut-over, so an event of that moment
    /// may reach the handlers of two processes. A process started later
    /// scales its configured range to the current generation by itself.
    /// Persisted sessions (`persist`) are kept per shard generation there:
    /// a restart resumes the sessions of the generation the bot runs.
    ///
    /// Persisted sessions work without a range too: after the cut-over the
    /// sessions of the new shards are the ones saved at shutdown (see the
    /// `persist` module).
    ///
    /// With a range and no shared store, 4011 is fatal:
    /// [`Client::run`](super::Client::run) returns an error, and the
    /// processes must be restarted with the new shard count. This setting
    /// gives that behaviour always; a client without a range then only
    /// needs a restart, which reads the count again, so `#[rda::main]`
    /// exits with code 75 (try again) instead of 78.
    pub const fn without_resharding(self) -> Self {
        self.without_resharding_if(true)
    }

    /// Turns resharding off like
    /// [`without_resharding`](Self::without_resharding) if `condition` is
    /// true and leaves it on (the default) if it is false.
    pub const fn without_resharding_if(mut self, condition: bool) -> Self {
        self.reshards = !condition;
        self
    }

    /// Lets the shards identify all at once even when that uses the
    /// reserve of the daily session start limit.
    ///
    /// Every IDENTIFY uses one of the bot's daily session starts
    /// (`session_start_limit` of `GET /gateway/bot`); running out makes
    /// Discord end every session and reset the bot token. The client counts
    /// the starts and keeps a reserve of `max(5, 2% of the shard count)`
    /// for single shards that have to identify again. Without this option,
    /// a startup, a new generation of shards or a recovery after an outage
    /// that would dig into the reserve stops the client with an error
    /// saying when the limit resets. Turn it on only when you know the
    /// limit will last, for example for one deployment right after it
    /// reset.
    pub const fn allow_mass_identify(self) -> Self {
        self.allow_mass_identify_if(true)
    }

    /// Lets the shards use the reserve like
    /// [`allow_mass_identify`](Self::allow_mass_identify) if `condition` is
    /// true and keeps the reserve (the default) if it is false. Use it
    /// when an operator decides for one deployment, for example through
    /// an environment variable.
    pub const fn allow_mass_identify_if(mut self, condition: bool) -> Self {
        self.allow_mass_identify = condition;
        self
    }

    /// Keeps `reserve` daily session starts for single shards instead of
    /// the default `max(5, 2% of the shard count)`.
    ///
    /// The reserve is what a startup, a new generation of shards or a
    /// recovery after an outage may not use (see
    /// [`allow_mass_identify`](Self::allow_mass_identify)); a single shard
    /// that has to identify again may. Raise it when several processes
    /// run shard ranges of one bot and may start at the same moment: each
    /// counts only its own starts until it reads the limit again. Lower it
    /// only for a small bot that restarts all its shards many times a day.
    /// A reserve of 0 lets every start be used, like
    /// [`allow_mass_identify`](Self::allow_mass_identify). The value stays
    /// when the client reshards.
    pub const fn session_start_reserve(mut self, reserve: u32) -> Self {
        self.session_start_reserve = Some(reserve);
        self
    }

    /// Paces IDENTIFY with `queue` instead of the shared queue of the
    /// [store](super::ClientBuilder::store) or the in-memory one. Use it to
    /// share one queue between processes through a backend of your own, or
    /// to give a [`RedisIdentifyQueue`] settings the store does not use.
    ///
    /// The queue grants one identify per bucket
    /// ([`IdentifyRequest::bucket`](rda_store::identify::IdentifyRequest::bucket))
    /// every five seconds; resumes skip it.
    ///
    /// [`RedisIdentifyQueue`]: https://docs.rs/rda-redis/latest/rda_redis/struct.RedisIdentifyQueue.html
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::client::Sharding;
    /// use rda::prelude::*;
    /// use rda::time::RealClock;
    /// use rda_store::identify::MemoryIdentifyQueue;
    ///
    /// # fn build(token: rda::model::secret::Token) {
    /// // Two clients of one bot in this process take turns.
    /// let queue = Arc::new(MemoryIdentifyQueue::new(Arc::new(RealClock::new())));
    /// let client = Client::builder(token)
    ///     .sharding(Sharding::new().identify_queue(queue))
    ///     .build();
    /// # }
    /// ```
    pub fn identify_queue(mut self, queue: Arc<dyn IdentifyQueue>) -> Self {
        self.identify_queue = Some(queue);
        self
    }
}

impl From<ShardRange> for Sharding {
    /// [`Sharding::range`].
    fn from(range: ShardRange) -> Self {
        Self::range(range)
    }
}

impl Default for Sharding {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Sharding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sharding")
            .field("range", &self.range)
            .field("multiple_of", &self.multiple)
            .field("reshards", &self.reshards)
            .field("allow_mass_identify", &self.allow_mass_identify)
            .field("session_start_reserve", &self.session_start_reserve)
            .field("identify_queue", &self.identify_queue.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_and_the_switches() {
        let plain = Sharding::new();
        assert!(plain.range.is_none() && plain.reshards && !plain.allow_mass_identify);
        let range = ShardRange::full(4).unwrap();
        let set = Sharding::range(range)
            .multiple_of(2)
            .without_resharding()
            .allow_mass_identify()
            .session_start_reserve(7);
        assert_eq!(set.range, Some(range));
        assert_eq!(
            (set.multiple, set.session_start_reserve),
            (Some(2), Some(7))
        );
        assert!(!set.reshards && set.allow_mass_identify);
        let undone = set
            .without_resharding_if(false)
            .allow_mass_identify_if(false);
        assert!(undone.reshards && !undone.allow_mass_identify);
        assert!(format!("{undone:?}").contains("reshards: true"));
    }
}
