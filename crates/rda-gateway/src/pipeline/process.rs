//! The processing task of one shard: parses the frames the shard task
//! received, runs them through its [`Stages`] (with the `cache` feature:
//! applying them to the cache) and hands them to the [`Dispatch`]
//! implementation, in order.
//!
//! The task never waits on the dispatcher. When it overflows, the task first
//! asks it to abandon its most backed-up key; if there is still no room it
//! keeps the event and retries shortly, without taking more frames from the
//! shard. The frames then pile up against the byte budget, and the shard
//! task applies backpressure (closing its connection with a resume) until
//! the dispatcher catches up.
//!
//! With a [`ParsePool`] in its stages, the task parses frames of at least
//! [`LARGE_PAYLOAD_BYTES`] on the pool. Events that arrive meanwhile wait in
//! a reorder buffer, so the stages and the dispatcher still see every event
//! strictly in the order the shard received it.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::{Clock, Mono};
use rda_model::decode::DecodeReport;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_rt::tokio::Cancellation;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, TryAcquireError, mpsc, oneshot};

use crate::dispatch::{
    Dispatch, DispatchParseError, Envelope, Lifecycle, Overflow, Payload, RawDispatch, Shared,
};
use crate::pipeline::lost_guilds::{Loss, LostGuildCreates};
use crate::pipeline::parse_pool::{LARGE_PAYLOAD_BYTES, ParsePool, Parsed};
use crate::pipeline::quarantine::{QuarantineLog, QuarantineRecord};
use crate::pipeline::watermark::SeqToken;
use crate::shard::peek::peek;
use crate::shard::task::ShardEvent;

/// How long to wait before offering an overflowed event again.
const RETRY_AFTER_OVERFLOW: Duration = Duration::from_millis(10);

/// How often an idle processing task looks for queued cache commands.
const COMMAND_TICK: Duration = Duration::from_millis(250);

/// How many events may wait behind a large payload still being parsed
/// before the task stops taking frames. The frames are charged to the byte
/// budget as well; this only bounds the buffer's length.
const REORDER_CAPACITY: usize = 256;

/// Where shards stand that were started to replace others, as their
/// [`Standby`] tells it.
#[cfg(feature = "cache")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StandbyState {
    /// The shards serve: their events reach the cache like those of any
    /// other shard.
    Serving,
    /// The shards wait to take over, while others may still serve the same
    /// guilds. Their events fill the cache only where nothing else does; see
    /// [`Stages::standby`].
    Waiting,
    /// The shards were given up: what they still deliver leaves the cache
    /// alone.
    Discarded,
}

/// Tells the [`Stages`] of shards started to replace others when they take
/// over; see [`Stages::standby`].
#[cfg(feature = "cache")]
pub trait Standby: Send + Sync {
    /// Where the shards stand now; asked once per event.
    fn state(&self) -> StandbyState;

    /// Whether a connected shard of this process serves `guild` now, so that
    /// the cache is kept up to date without the waiting shards. Asked only
    /// while they are [`Waiting`](StandbyState::Waiting).
    fn is_served(&self, guild: rda_model::id::GuildId) -> bool;
}

/// A test hook run on each payload before the stages.
#[cfg(test)]
type Probe = dyn Fn(&Payload) + Send + Sync;

/// What the processing task does with each event before handing it to the
/// dispatcher.
///
/// Each stage runs exactly once per event, in the order the shard received
/// them, so a handler always sees the state its event produced: with a
/// cache, the cache already contains the channel a `CHANNEL_CREATE` handler
/// is told about.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Stages {
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
    quarantine: Arc<QuarantineLog>,
    parse_pool: Option<ParsePool>,
    /// While set, events apply to the cache without their positions.
    unordered: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Set for shards that may have to wait before they serve.
    #[cfg(feature = "cache")]
    standby: Option<Arc<dyn Standby>>,
    /// The sink of the pipeline's own metrics.
    metrics: Option<Arc<dyn rda_base::metrics::MetricsSink>>,
    /// Lost `GUILD_CREATE`s in a row, per guild; shared by clones.
    lost_guilds: Arc<LostGuildCreates>,
    /// Test hook: runs before the other stages.
    #[cfg(test)]
    probe: Option<Arc<Probe>>,
}

impl std::fmt::Debug for Stages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Stages");
        #[cfg(feature = "cache")]
        debug.field("cache", &self.cache.is_some());
        debug.field("quarantine", &self.quarantine);
        debug.field("parse_pool", &self.parse_pool);
        #[cfg(feature = "cache")]
        debug.field(
            "standby",
            &self.standby.as_ref().map(|standby| standby.state()),
        );
        debug.field("metrics", &self.metrics.is_some());
        debug.finish()
    }
}

impl Stages {
    /// No stages: events go straight to the dispatcher.
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies every event to `cache` before dispatching it.
    ///
    /// The processing task is then the cache's only writer for the guilds
    /// of its shard. When the cache answers an event with a
    /// [`CacheEvent`](rda_cache::CacheEvent) (a channel became hidden or
    /// visible), that is dispatched as [`Payload::Cache`] instead of the
    /// event, with the event's sequence number and budget charge.
    ///
    /// The task also executes the shard's queued
    /// [cache commands](rda_cache::Cache::submit) between events, and every
    /// 250 ms while no events arrive. If applying an event panics (a bug), the event's guild
    /// is marked [`Suspect`](rda_cache::GuildCacheState::Suspect) because
    /// its data may be torn, and the event is processed once more; a second
    /// panic [quarantines](crate::pipeline::quarantine) it.
    ///
    /// When a queued [`CacheCommand::RemoveGuild`](rda_cache::CacheCommand::RemoveGuild)
    /// removes a guild (the bot is no longer in it, but its `GUILD_DELETE`
    /// was lost), the task dispatches a `GUILD_DELETE` for that guild in
    /// its place, right after the command ran and before the next event:
    /// `unavailable` unset, no sequence number (`Envelope::seq` is `None`)
    /// and the removed guild as the old value. Everything downstream that
    /// reacts to the bot leaving a guild (per-guild state, readiness, event
    /// handlers that keep copies of the cache) then sees the removal as if
    /// Discord had sent it. The cache itself is not touched again.
    ///
    /// When a queued [`CacheCommand::Refresh`](rda_cache::CacheCommand::Refresh)
    /// restores a guild and makes it `Partial` (its `GUILD_CREATE` did not
    /// parse or was too large, and the guild was fetched over REST), the
    /// task dispatches a [`Lifecycle::GuildRefilled`] notice for it the
    /// same way, so whatever waits for the guild's `GUILD_CREATE` (the
    /// client's readiness) counts it as arrived.
    ///
    /// A known event that does not parse never reaches the cache, so the
    /// cache misses whatever it changed. If that can be the structure, the
    /// members or the voice states of its guild
    /// ([`DispatchParseError::guild_id`]), the guild is marked `Suspect` as
    /// well (a lost message or presence leaves it as it is); for a
    /// `GUILD_CREATE`, which was to fill the guild, with
    /// [`Cache::mark_for_refetch`](rda_cache::Cache::mark_for_refetch), so
    /// even a guild the cache did not know yet is fetched over REST.
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn cache(mut self, cache: Arc<rda_cache::Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Records [quarantined](crate::pipeline::quarantine) events in `log`
    /// instead of a log of this `Stages` alone. Give every shard's stages the
    /// same log to see all poison events in one place.
    #[must_use]
    pub fn quarantine_log(mut self, log: Arc<QuarantineLog>) -> Self {
        self.quarantine = log;
        self
    }

    /// The log [quarantined](crate::pipeline::quarantine) events are
    /// recorded in.
    pub fn quarantined(&self) -> &Arc<QuarantineLog> {
        &self.quarantine
    }

    /// Parses frames of at least [`LARGE_PAYLOAD_BYTES`] on `pool` instead
    /// of on the processing task. Give every shard's stages the same pool.
    ///
    /// The order of events does not change: an event that arrives while a
    /// large one is still being parsed waits for it, so the cache and the
    /// dispatcher see every event in the order the shard received it. While
    /// all of the pool's threads are busy, the task waits for one before it
    /// takes more frames. If the pool has [shut down](ParsePool::shutdown),
    /// the task parses large frames itself.
    ///
    /// Without a pool, every frame is parsed on the processing task. That
    /// is also the right choice in tests that pause tokio's clock: work on
    /// the pool's threads is invisible to the paused clock, which may then
    /// advance and fire timeouts while a parse is still running.
    #[must_use]
    pub fn parse_pool(mut self, pool: ParsePool) -> Self {
        self.parse_pool = Some(pool);
        self
    }

    /// While `flag` is set, applies events to the cache in the order they
    /// arrive instead of by their `(epoch, seq)` positions, so the cache
    /// skips no event as a repeat. For two generations of shards running
    /// side by side while a bot is resharded, whose positions cannot be
    /// compared: give both generations' stages the flag of their shared
    /// [`Overlap`](crate::shard::overlap::Overlap).
    #[must_use]
    pub fn unordered_while(mut self, flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.unordered = Some(flag);
        self
    }

    /// Fills the cache with care while `standby` says that these shards
    /// [wait](StandbyState::Waiting) to replace others, which go on serving
    /// their guilds until every process of the bot can switch.
    ///
    /// While they wait:
    ///
    /// - events change the cache in the order they arrive and leave no
    ///   `(epoch, seq)` position behind, so the cache does not take the
    ///   events of the serving shards for older repeats;
    /// - `READY` adds the guilds that no connected shard of this process
    ///   [serves](Standby::is_served), and leaves the others and the routing
    ///   of [cache commands](rda_cache::Cache::submit) as they are. Tell the
    ///   cache the new shard count with
    ///   [`Cache::set_shard_total`](rda_cache::Cache::set_shard_total) when
    ///   the shards take over;
    /// - the `GUILD_CREATE` of a guild that is served and complete is not
    ///   applied: it may bring only a part of the guild's members, and the
    ///   cache has all of them;
    /// - no cache commands run: the serving shards run them.
    ///
    /// Once the shards are [discarded](StandbyState::Discarded), nothing
    /// they still deliver reaches the cache. The guilds they added are the
    /// caller's to remove, with
    /// [`Cache::remove_guilds`](rda_cache::Cache::remove_guilds).
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn standby(mut self, standby: Arc<dyn Standby>) -> Self {
        self.standby = Some(standby);
        self
    }

    /// Where the shards of these stages stand; serving unless a
    /// [`Standby`] says otherwise.
    #[cfg(feature = "cache")]
    fn standing(&self) -> StandbyState {
        self.standby
            .as_ref()
            .map_or(StandbyState::Serving, |standby| standby.state())
    }

    /// Whether `event`, from shards that wait to take over, is dealt with
    /// already or changes nothing in `cache` that a serving shard does not
    /// keep current.
    #[cfg(feature = "cache")]
    fn settled(&self, cache: &rda_cache::Cache, event: &DispatchEvent) -> bool {
        use rda_cache::GuildCacheState;

        let Some(standby) = &self.standby else {
            return false;
        };
        match event {
            DispatchEvent::Ready(ready) => {
                let guilds: Vec<_> = ready.guilds.iter().map(|guild| guild.id).collect();
                let shard = ready
                    .shard
                    .map_or((0, 1), |[number, total]| (number, total));
                cache.expect_shard_guilds(shard, &guilds, |guild| !standby.is_served(guild));
                true
            }
            DispatchEvent::GuildCreate(guild) => {
                let guild = guild.id();
                standby.is_served(guild)
                    && cache.guild(guild).is_some_and(|cached| {
                        matches!(
                            cached.state(),
                            GuildCacheState::Ready | GuildCacheState::Partial
                        )
                    })
            }
            _ => false,
        }
    }

    /// Reports the pipeline's own metrics to `sink`, such as
    /// `rda_gateway_guild_oversized_repeated_total{shard}`.
    ///
    /// # Lost `GUILD_CREATE`s
    ///
    /// The stages count, per guild, the `GUILD_CREATE`s that were lost in
    /// a row: dropped for being larger than the shard's message limit
    /// ([`Lifecycle::Oversized`]) or not parsed
    /// ([`Payload::ParseError`]). With the cache, such a guild is fetched
    /// over REST every time (see `Stages::cache`, with the `cache` feature). The first two losses
    /// are logged at `debug`; the third logs one `error` naming the shard,
    /// the guild, the event and its size, and counts once in
    /// `rda_gateway_guild_oversized_repeated_total{shard}`; later ones
    /// log a `warn` each. A `GUILD_CREATE` of the guild that arrives whole
    /// starts the count over, as does a `GUILD_DELETE` for a guild the bot
    /// left, so the counts never hold more than the bot's guilds. The
    /// counts belong to this `Stages` and its clones unless
    /// [`Stages::lost_guild_creates`] gives it the bot's shared counts;
    /// they are never shared between processes.
    #[must_use]
    pub fn metrics(mut self, sink: Arc<dyn rda_base::metrics::MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// Counts the lost `GUILD_CREATE`s (see [`Stages::metrics`]) in
    /// `counts` instead of in counts of its own.
    ///
    /// Give every shard of a bot the same counts, and keep them when the
    /// bot is resharded: a guild's count then follows the guild, not the
    /// shard, and does not start over when a new generation of shards
    /// takes over. The bot client does this for its shards.
    #[must_use]
    pub fn lost_guild_creates(mut self, counts: Arc<LostGuildCreates>) -> Self {
        self.lost_guilds = counts;
        self
    }

    /// Counts `event`'s effect on the lost `GUILD_CREATE`s of shard
    /// `shard` (see [`Stages::metrics`]): a lost one counts, one that
    /// arrived whole or the bot leaving the guild starts the count over.
    fn track_guild_create(&self, shard: u32, payload: &Payload) {
        match payload {
            Payload::ParseError(failed) if failed.kind == EventKind::GuildCreate => {
                if let Some(guild) = failed.guild_id() {
                    self.lost_guilds.lost(
                        shard,
                        guild,
                        Loss::Unparsed,
                        failed.raw.len(),
                        self.metrics.as_deref(),
                    );
                }
            }
            Payload::Event(DispatchEvent::GuildCreate(guild)) => {
                if let rda_model::gateway::GuildCreate::Available(guild) = &**guild {
                    self.lost_guilds.forget(guild.id);
                }
            }
            // discord: developers/events/gateway-events.mdx, "Guild
            // Delete": `unavailable` unset means the bot left the guild.
            Payload::Event(DispatchEvent::GuildDelete(guild)) if guild.unavailable.is_none() => {
                self.lost_guilds.forget(guild.id);
            }
            Payload::Lifecycle(Lifecycle::Oversized(dropped)) => {
                if let (Some(EventKind::GuildCreate), Some(guild)) =
                    (dropped.event, dropped.guild_id)
                {
                    self.lost_guilds.lost(
                        shard,
                        guild,
                        Loss::Oversized,
                        dropped.bytes,
                        self.metrics.as_deref(),
                    );
                }
            }
            _ => {}
        }
    }

    /// Counts a channel the bot can now see, or no longer.
    #[cfg(feature = "cache")]
    fn count_visibility(&self, event: &rda_cache::CacheEvent) {
        let direction = match event {
            rda_cache::CacheEvent::ChannelRevealed { .. } => "revealed",
            rda_cache::CacheEvent::ChannelHidden { .. } => "hidden",
            _ => return,
        };
        if let Some(sink) = &self.metrics {
            sink.increment(
                rda_base::metrics::CHANNEL_VISIBILITY_CHANGES_TOTAL,
                &[direction],
            );
        }
    }

    /// Runs the queued cache commands of `shard`; returns how many ran.
    /// The events that announce what the commands changed (see
    /// `Stages::cache`, with the `cache` feature) are appended to `announce`.
    fn run_commands(
        &self,
        shard: u32,
        clock: &dyn Clock,
        announce: &mut VecDeque<Envelope>,
    ) -> usize {
        #[cfg(feature = "cache")]
        if let Some(cache) = &self.cache
            && self.standing() == StandbyState::Serving
        {
            return cache.run_commands_with(shard, |outcome| {
                match &outcome {
                    rda_cache::CommandOutcome::GuildRemoved { guild_id, .. } => {
                        self.lost_guilds.forget(*guild_id);
                    }
                    rda_cache::CommandOutcome::Panicked { guild_id, .. } => tracing::error!(
                        shard,
                        guild = guild_id.get(),
                        "a change to the cached guild panicked and was given up; check the \
                         member models and the filters of the cache policy"
                    ),
                    _ => {}
                }
                if let Some(envelope) = announcement(shard, clock, outcome) {
                    announce.push_back(envelope);
                }
            });
        }
        let _ = (shard, clock, announce);
        0
    }

    /// Runs `payload`, whose sequence token is `seq`, through the stages;
    /// returns what to dispatch and the cached value the event replaces or
    /// removes.
    fn run(&self, payload: Payload, seq: Option<&SeqToken>) -> (Payload, Old) {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe(&payload);
        }
        #[cfg(all(feature = "cache", feature = "unstable-event-source"))]
        if let (Some(cache), Payload::Unknown(raw)) = (&self.cache, &payload)
            && raw.t == crate::source::control::SHARD_GUILDS
        {
            if let Some(list) = crate::source::control::ShardGuilds::from_data(&raw.d) {
                let at = seq
                    .and_then(SeqToken::cache_position)
                    .map(|(major, minor)| rda_cache::EventPosition::new(major, minor));
                let shard = (list.shard, list.total);
                cache.sync_shard_guilds(list.user_id, shard, &list.guilds, at, |guild| {
                    list.covers(guild)
                });
            }
            return (payload, Old::default());
        }
        #[cfg(feature = "cache")]
        let standing = self.standing();
        #[cfg(feature = "cache")]
        if standing == StandbyState::Discarded {
            return (payload, Old::default());
        }
        #[cfg(feature = "cache")]
        if let (Some(cache), Payload::ParseError(failed)) = (&self.cache, &payload) {
            mark_unparsed(cache, failed);
            return (payload, Old::default());
        }
        #[cfg(feature = "cache")]
        if let (Some(cache), Payload::Event(event)) = (&self.cache, &payload) {
            // An external source's READY is applied by its control
            // envelopes, partition by partition (see `source::control`):
            // the whole guild list would add guilds of other consumers.
            if matches!(event, DispatchEvent::Ready(_))
                && seq.is_some_and(|token| !token.is_watermarked())
            {
                return (payload, Old::default());
            }
            let waiting = standing == StandbyState::Waiting;
            if waiting && self.settled(cache, event) {
                return (payload, Old::default());
            }
            // A shard's own positions order its events; an external
            // source's only when it gives an order of its own.
            let unordered = waiting
                || self
                    .unordered
                    .as_ref()
                    .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
            let at = seq
                .and_then(SeqToken::cache_position)
                .filter(|_| !unordered)
                .map(|(epoch, seq)| rda_cache::EventPosition::new(epoch, seq));
            // Read first: applying replaces it.
            let old = cache.old_value(event, at);
            // A guild's applied position makes a repeated event a no-op.
            let apply = || match at {
                Some(at) => cache.apply_at(event, at),
                None => cache.apply(event),
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(apply)) {
                Ok(Some(replacement)) => {
                    self.count_visibility(&replacement);
                    return (Payload::Cache(replacement), old);
                }
                Ok(None) => return (payload, old),
                Err(panic) => {
                    // The guild's data may be torn whatever happens next.
                    if let Some(guild) = event.guild_id() {
                        cache.mark_suspect(guild);
                    }
                    std::panic::resume_unwind(panic);
                }
            }
        }
        let _ = seq;
        (payload, Old::default())
    }
}

/// The event that tells the consumers of shard `shard` about `outcome`, a
/// change a cache command made: a `GUILD_DELETE` for a removed guild, a
/// [`Lifecycle::GuildRefilled`] for a guild restored over REST.
#[cfg(feature = "cache")]
fn announcement(
    shard: u32,
    clock: &dyn Clock,
    outcome: rda_cache::CommandOutcome,
) -> Option<Envelope> {
    let (guild_id, last_known) = match outcome {
        rda_cache::CommandOutcome::GuildRemoved {
            guild_id,
            last_known,
            ..
        } => (guild_id, last_known),
        rda_cache::CommandOutcome::GuildRefilled { guild_id, .. } => {
            let notice = Payload::Lifecycle(Lifecycle::GuildRefilled { guild_id });
            return Some(Envelope::new(shard, clock.mono(), notice));
        }
        _ => return None,
    };
    // discord: developers/events/gateway-events.mdx, "Guild Delete": an
    // unavailable guild object whose `unavailable` is not set means the bot
    // was removed from the guild.
    let mut json = format!(r#"{{"id":"{}"}}"#, guild_id.get()).into_bytes();
    let event = DispatchEvent::from_json(EventKind::GuildDelete, &mut json).ok()?;
    let mut envelope = Envelope::new(shard, clock.mono(), Payload::Event(event));
    envelope.old = last_known.map(rda_cache::OldValue::Guild);
    Some(envelope)
}

/// Marks the guild of the event `failed`, which did not parse, for a
/// repair, if the cache may have missed a change to the guild's structure,
/// its members or its voice states. A `GUILD_CREATE` was to replace the
/// guild's data whole, so its guild is fetched even if the cache did not
/// know it. Other events (messages, reactions, typing, presences, audit
/// log entries) say nothing about that data: a lost one leaves the guild
/// as it is.
#[cfg(feature = "cache")]
pub fn mark_unparsed(cache: &rda_cache::Cache, failed: &DispatchParseError) {
    let Some(guild) = failed.guild_id() else {
        return;
    };
    if !changes_guild(failed.kind) {
        return;
    }
    // The parse error itself is reported where it is dispatched.
    tracing::debug!(
        guild = guild.get(),
        event = failed.kind.name(),
        "an event did not parse; its guild is marked for a refresh"
    );
    if failed.kind == EventKind::GuildCreate {
        cache.mark_for_refetch(guild);
    } else {
        cache.mark_suspect(guild);
    }
}

/// Whether a lost event of `kind` can leave the cached structure, members
/// or voice states of its guild wrong. Soundboard sounds, auto moderation
/// rules and integrations are left out: they are cached only on request,
/// permissions do not depend on them, and a refresh does not bring them.
#[cfg(feature = "cache")]
fn changes_guild(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::GuildCreate
            | EventKind::GuildUpdate
            | EventKind::GuildDelete
            | EventKind::ChannelCreate
            | EventKind::ChannelUpdate
            | EventKind::ChannelDelete
            | EventKind::GuildRoleCreate
            | EventKind::GuildRoleUpdate
            | EventKind::GuildRoleDelete
            | EventKind::GuildEmojisUpdate
            | EventKind::GuildStickersUpdate
            | EventKind::ThreadCreate
            | EventKind::ThreadUpdate
            | EventKind::ThreadDelete
            | EventKind::ThreadListSync
            | EventKind::ThreadMemberUpdate
            | EventKind::ThreadMembersUpdate
            | EventKind::StageInstanceCreate
            | EventKind::StageInstanceUpdate
            | EventKind::StageInstanceDelete
            | EventKind::GuildScheduledEventCreate
            | EventKind::GuildScheduledEventUpdate
            | EventKind::GuildScheduledEventDelete
            | EventKind::GuildMemberAdd
            | EventKind::GuildMemberUpdate
            | EventKind::GuildMemberRemove
            | EventKind::GuildMembersChunk
            | EventKind::VoiceStateUpdate
    )
}

/// The value an update replaced or a delete removed: carried only with
/// the cache.
#[cfg(feature = "cache")]
type Old = Option<rda_cache::OldValue>;
#[cfg(not(feature = "cache"))]
type Old = ();

/// Runs the processing task of shard `shard` until `events` closes or
/// `cancel` fires.
///
/// Cancelling means the process shuts down: the events not yet handed to
/// the dispatcher (buffered here or still in `events`) are dropped
/// [unfinished](SeqToken::leave_unfinished), so the watermark stays
/// before them and a session resumed after a restart replays them.
pub async fn run(
    shard: u32,
    mut events: mpsc::Receiver<ShardEvent>,
    dispatch: Arc<dyn Dispatch>,
    stages: Stages,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) {
    let mut pending: Option<Envelope> = None;
    let mut buffer = Reorder::new(stages.parse_pool.clone(), Arc::clone(&clock));
    drive(
        shard,
        &mut events,
        &*dispatch,
        &stages,
        &clock,
        &cancel,
        &mut pending,
        &mut buffer,
    )
    .await;
    if cancel.is_cancelled() {
        if let Some(envelope) = pending {
            envelope.leave_unfinished();
        }
        buffer.leave_unfinished();
        events.close();
        while let Ok(event) = events.try_recv() {
            event.leave_unfinished();
        }
    }
}

/// The body of [`run`]; returns when `events` closed and everything was
/// dispatched, or when `cancel` fired (leaving the rest where it is).
#[allow(clippy::too_many_arguments)]
async fn drive(
    shard: u32,
    events: &mut mpsc::Receiver<ShardEvent>,
    dispatch: &dyn Dispatch,
    stages: &Stages,
    clock: &Arc<dyn Clock>,
    cancel: &Cancellation,
    pending: &mut Option<Envelope>,
    buffer: &mut Reorder,
) {
    let mut closed = false;
    // Events announcing what cache commands changed. They carry no
    // sequence number or charge, so a shutdown simply drops them.
    let mut announce = VecDeque::new();
    loop {
        if let Some(envelope) = pending.take() {
            if let Err(Overflow(envelope)) = offer(dispatch, envelope) {
                *pending = Some(envelope);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    () = clock.sleep(RETRY_AFTER_OVERFLOW) => {}
                }
            }
            continue;
        }
        // What a cache command changed is announced before the next event.
        if let Some(envelope) = announce.pop_front() {
            *pending = Some(envelope);
            continue;
        }
        // The stages and the dispatcher take events strictly in order.
        if let Some((event, parsed)) = buffer.pop_ready() {
            let envelope = envelope(shard, stages, &**clock, event, parsed);
            // A control envelope of an external source is applied; it is
            // no event for the handlers. Dropping it completes it.
            #[cfg(feature = "unstable-event-source")]
            if matches!(&envelope.payload, Payload::Unknown(raw)
                if raw.t == crate::source::control::SHARD_GUILDS)
            {
                continue;
            }
            *pending = Some(envelope);
            continue;
        }
        if closed && buffer.is_idle() {
            return;
        }
        // Cache commands run between events, a bounded number at a time.
        if stages.run_commands(shard, &**clock, &mut announce) > 0 {
            tokio::task::yield_now().await;
            if !announce.is_empty() {
                continue;
            }
        }
        let take_frames = !closed && buffer.has_room();
        let idle = buffer.is_idle();
        let (head, admission) = buffer.waits();
        let wake = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            parsed = wait(head) => Wake::Parsed(parsed.ok()),
            permit = wait(admission) => Wake::Permit(permit.ok()),
            event = events.recv(), if take_frames => Wake::Event(event),
            () = clock.sleep(COMMAND_TICK), if idle => continue,
        };
        match wake {
            Wake::Parsed(parsed) => buffer.parsed(parsed),
            Wake::Permit(permit) => buffer.admit_with(permit),
            Wake::Event(Some(event)) => buffer.admit(event),
            Wake::Event(None) => closed = true,
        }
    }
}

/// What woke the processing task.
enum Wake {
    /// The pool finished the frame at the front of the buffer; `None` if
    /// its result was lost.
    Parsed(Option<Parsed>),
    /// A pool permit for the waiting large frame; `None` if the pool shut
    /// down.
    Permit(Option<OwnedSemaphorePermit>),
    /// A frame from the shard, or `None` once the shard task is gone.
    Event(Option<ShardEvent>),
}

/// Awaits `future` if there is one, and never otherwise.
async fn wait<F: Future + Unpin>(future: Option<&mut F>) -> F::Output {
    match future {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

/// A pending acquisition of a pool permit.
type Acquire = Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>;

/// An event in the reorder buffer.
enum Slot {
    /// Processed on the task once it reaches the front.
    Queued(ShardEvent),
    /// A large frame being parsed on the pool.
    Parsing {
        event: ShardEvent,
        result: oneshot::Receiver<Parsed>,
    },
    /// A large frame the pool has parsed; `None` if the result was lost,
    /// in which case the task parses the frame itself.
    Parsed {
        event: ShardEvent,
        parsed: Option<Parsed>,
    },
}

/// The events of one shard between the shard task and the stages, in the
/// order the shard received them.
struct Reorder {
    pool: Option<ParsePool>,
    clock: Arc<dyn Clock>,
    slots: VecDeque<Slot>,
    /// A large frame waiting for a pool permit, with when it was taken. No
    /// further frames are taken until it has one, which keeps the order.
    admitting: Option<(ShardEvent, Mono, Acquire)>,
}

impl Reorder {
    fn new(pool: Option<ParsePool>, clock: Arc<dyn Clock>) -> Self {
        Self {
            pool,
            clock,
            slots: VecDeque::new(),
            admitting: None,
        }
    }

    /// Drops every buffered event unfinished (see [`run`]).
    fn leave_unfinished(&mut self) {
        if let Some((event, ..)) = self.admitting.take() {
            event.leave_unfinished();
        }
        for slot in self.slots.drain(..) {
            match slot {
                Slot::Queued(event) | Slot::Parsing { event, .. } | Slot::Parsed { event, .. } => {
                    event.leave_unfinished();
                }
            }
        }
    }

    /// Whether no event is buffered or waiting for a permit.
    fn is_idle(&self) -> bool {
        self.slots.is_empty() && self.admitting.is_none()
    }

    /// Whether the task may take another frame.
    fn has_room(&self) -> bool {
        self.admitting.is_none() && self.slots.len() < REORDER_CAPACITY
    }

    /// Removes the front event if it can be processed now, with its pooled
    /// parse result if it has one.
    fn pop_ready(&mut self) -> Option<(ShardEvent, Option<Parsed>)> {
        match self.slots.front()? {
            Slot::Parsing { .. } => None,
            Slot::Queued(_) | Slot::Parsed { .. } => match self.slots.pop_front()? {
                Slot::Queued(event) => Some((event, None)),
                Slot::Parsed { event, parsed } => Some((event, parsed)),
                Slot::Parsing { .. } => unreachable!("checked above"),
            },
        }
    }

    /// What the task waits on besides new frames: the parse at the front of
    /// the buffer and the permit for a waiting large frame.
    fn waits(&mut self) -> (Option<&mut oneshot::Receiver<Parsed>>, Option<&mut Acquire>) {
        let head = match self.slots.front_mut() {
            Some(Slot::Parsing { result, .. }) => Some(result),
            _ => None,
        };
        let admission = self.admitting.as_mut().map(|(_, _, acquire)| acquire);
        (head, admission)
    }

    /// Records the result of the parse at the front of the buffer.
    fn parsed(&mut self, parsed: Option<Parsed>) {
        if let Some(Slot::Parsing { .. }) = self.slots.front()
            && let Some(Slot::Parsing { event, .. }) = self.slots.pop_front()
        {
            self.slots.push_front(Slot::Parsed { event, parsed });
        }
    }

    /// Takes a frame from the shard: a large one goes to the pool when
    /// there is one, everything else waits for its turn.
    fn admit(&mut self, event: ShardEvent) {
        let pool = match (&self.pool, &event) {
            (Some(pool), ShardEvent::Dispatch { frame, .. })
                if frame.len() >= LARGE_PAYLOAD_BYTES =>
            {
                pool
            }
            _ => {
                self.slots.push_back(Slot::Queued(event));
                return;
            }
        };
        let admitted_at = self.clock.mono();
        let permits = pool.permits();
        match permits.clone().try_acquire_owned() {
            Ok(permit) => self.submit(event, permit, admitted_at),
            Err(TryAcquireError::NoPermits) => {
                self.admitting = Some((event, admitted_at, Box::pin(permits.acquire_owned())));
            }
            Err(TryAcquireError::Closed) => self.slots.push_back(Slot::Queued(event)),
        }
    }

    /// Hands the frame that waited for a permit to the pool, or queues it
    /// to be parsed on the task if the pool shut down meanwhile.
    fn admit_with(&mut self, permit: Option<OwnedSemaphorePermit>) {
        let Some((event, admitted_at, _)) = self.admitting.take() else {
            return;
        };
        match permit {
            Some(permit) => self.submit(event, permit, admitted_at),
            None => self.slots.push_back(Slot::Queued(event)),
        }
    }

    fn submit(&mut self, event: ShardEvent, permit: OwnedSemaphorePermit, admitted_at: Mono) {
        let (Some(pool), ShardEvent::Dispatch { frame, .. }) = (&self.pool, &event) else {
            self.slots.push_back(Slot::Queued(event));
            return;
        };
        let slot = match pool.parse(frame.clone(), permit, admitted_at) {
            Ok(result) => Slot::Parsing { event, result },
            Err(_) => Slot::Queued(event),
        };
        self.slots.push_back(slot);
    }
}

/// Offers `envelope`, abandoning the heaviest key once on overflow.
#[allow(clippy::result_large_err)] // as `Dispatch::try_dispatch`
fn offer(dispatch: &dyn Dispatch, envelope: Envelope) -> Result<(), Overflow> {
    match dispatch.try_dispatch(envelope) {
        Err(Overflow(envelope)) if dispatch.abandon_heaviest_key() > 0 => {
            dispatch.try_dispatch(envelope)
        }
        result => result,
    }
}

/// Turns a shard event into an envelope, parsing dispatches (unless the
/// pool already did: `parsed`) and running them through `stages`.
fn envelope(
    shard: u32,
    stages: &Stages,
    clock: &dyn Clock,
    event: ShardEvent,
    parsed: Option<Parsed>,
) -> Envelope {
    match event {
        ShardEvent::Dispatch {
            frame,
            mut charge,
            seq,
            received_at,
            trace,
        } => {
            let frame_size = frame.len();
            #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
            let (payload, old) = process(shard, stages, frame, seq.as_ref(), parsed);
            stages.track_guild_create(shard, &payload);
            charge.raise_to(frame_size + payload.struct_size());
            Envelope {
                shard,
                seq: seq.as_ref().map(|token| token.seq()),
                received_at,
                payload,
                seq_token: seq,
                charge: Some(charge),
                trace,
                #[cfg(feature = "cache")]
                old,
                shared: Shared::default(),
                joined: false,
            }
        }
        ShardEvent::Disconnected {
            code,
            will_reconnect,
        } => Envelope {
            shard,
            seq: None,
            received_at: clock.mono(),
            payload: Payload::Lifecycle(Lifecycle::Disconnected {
                code,
                will_reconnect,
            }),
            seq_token: None,
            charge: None,
            trace: None,
            #[cfg(feature = "cache")]
            old: None,
            shared: Shared::default(),
            joined: false,
        },
        ShardEvent::SessionInvalidated => Envelope::new(
            shard,
            clock.mono(),
            Payload::Lifecycle(Lifecycle::SessionInvalidated),
        ),
        ShardEvent::Oversized(dropped) => {
            let payload = Payload::Lifecycle(Lifecycle::Oversized(dropped));
            stages.track_guild_create(shard, &payload);
            #[cfg(feature = "cache")]
            if let (Some(cache), Some(EventKind::GuildCreate), Some(guild)) =
                (&stages.cache, dropped.event, dropped.guild_id)
            {
                // The guild's data was never applied.
                cache.mark_for_refetch(guild);
            }
            Envelope {
                shard,
                seq: None,
                received_at: clock.mono(),
                payload,
                seq_token: None,
                charge: None,
                trace: None,
                #[cfg(feature = "cache")]
                old: None,
                shared: Shared::default(),
                joined: false,
            }
        }
        ShardEvent::ReconnectBudgetExhausted { retry_after } => Envelope {
            shard,
            seq: None,
            received_at: clock.mono(),
            payload: Payload::Lifecycle(Lifecycle::ReconnectBudgetExhausted { retry_after }),
            seq_token: None,
            charge: None,
            trace: None,
            #[cfg(feature = "cache")]
            old: None,
            shared: Shared::default(),
            joined: false,
        },
    }
}

/// Parses `frame` and runs it through `stages` behind a panic boundary,
/// trying once more after a panic; after a second panic the event is
/// quarantined and a [`Lifecycle::Quarantined`] notice is returned instead.
///
/// `parsed` is the parse pool's result for the frame, if the pool parsed
/// it. A parse that panicked on the pool counts as the first attempt, so
/// the second one parses on the task.
fn process(
    shard: u32,
    stages: &Stages,
    frame: Bytes,
    seq: Option<&SeqToken>,
    parsed: Option<Parsed>,
) -> (Payload, Old) {
    let mut parsed = parsed;
    for _ in 0..2 {
        let payload = match parsed.take() {
            // The pool's parse panicked: that was the first attempt.
            Some(None) => continue,
            Some(Some(payload)) => Some(payload),
            None => None,
        };
        // The stages hold no state a panic could leave half-written except
        // the cache, which marks the guild Suspect before the panic leaves
        // it.
        let attempt = || {
            let (payload, report) = payload.unwrap_or_else(|| {
                let mut report = DecodeReport::new();
                (parse_reported(frame.clone(), &mut report), report)
            });
            let processed = stages.run(payload, seq);
            // Counted once the event made it through: a panic retries it.
            if let Some(sink) = &stages.metrics {
                report.record(&**sink);
            }
            processed
        };
        if let Ok(processed) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(attempt)) {
            return processed;
        }
    }
    let kind = peek(&frame).ok().and_then(|envelope| {
        let name = envelope.event_name(&frame)?;
        EventKind::from_name(std::str::from_utf8(name).ok()?)
    });
    let record = QuarantineRecord {
        shard,
        position: seq.map(|token| (token.epoch(), token.seq())),
        kind,
    };
    tracing::error!(
        shard,
        event = ?kind,
        "an event made the pipeline panic twice and was quarantined"
    );
    stages.quarantine.push(record);
    if let Some(sink) = &stages.metrics {
        sink.increment(rda_base::metrics::EVENTS_QUARANTINED_TOTAL, &[]);
    }
    (
        Payload::Lifecycle(Lifecycle::Quarantined(record)),
        Old::default(),
    )
}

/// Parses a dispatch frame: a known event into its type, an unknown one
/// raw, and a known one that does not parse as a parse error.
pub fn parse(frame: Bytes) -> Payload {
    parse_reported(frame, &mut DecodeReport::new())
}

/// Parses a dispatch frame like [`parse`], adding what the parse of a known
/// event tolerated (fields read as their default, list elements left out,
/// unknown values) to `report`; see [`rda_model::decode`]. The stages'
/// [metrics sink](Stages::metrics) receives these counts for every event
/// the processing task parses.
pub fn parse_reported(frame: Bytes, report: &mut DecodeReport) -> Payload {
    let envelope = match peek(&frame) {
        Ok(envelope) => envelope,
        // The shard task peeked this frame already; this cannot fail.
        Err(_) => {
            return Payload::Unknown(Box::new(RawDispatch {
                t: String::new(),
                d: frame,
            }));
        }
    };
    let name = envelope
        .event_name(&frame)
        .and_then(|name| std::str::from_utf8(name).ok())
        .unwrap_or_default();
    let Some(kind) = EventKind::from_name(name) else {
        return Payload::Unknown(Box::new(RawDispatch {
            t: name.to_owned(),
            d: envelope
                .data
                .clone()
                .map_or_else(Bytes::new, |range| frame.slice(range)),
        }));
    };
    // Read in place: a `Bytes` slice of the frame is only needed to keep
    // the payload of an unknown event, and the first slice of a frame
    // costs an allocation.
    let data = envelope
        .data
        .clone()
        .and_then(|range| frame.get(range))
        .unwrap_or_default();
    match DispatchEvent::from_json_reported(kind, data, report) {
        Ok(event) => Payload::Event(event),
        Err(error) => Payload::ParseError(Box::new(DispatchParseError {
            kind,
            seq: envelope.seq,
            raw: frame,
            error,
        })),
    }
}

#[cfg(test)]
mod tests;
