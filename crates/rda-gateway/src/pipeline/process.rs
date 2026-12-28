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
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rda_base::time::Mono;
    use rda_rt::tokio::RealClock;

    use super::*;
    use crate::pipeline::budget::ByteBudget;
    use crate::pipeline::watermark::Watermark;

    #[test]
    fn frames_parse_into_events_raw_dispatches_or_parse_errors() {
        let known = parse(Bytes::from_static(
            br#"{"op":0,"s":3,"t":"GUILD_DELETE","d":{"id":"81384788765712384"}}"#,
        ));
        assert!(
            matches!(known, Payload::Event(DispatchEvent::GuildDelete(_))),
            "{known:?}"
        );
        let unknown = parse(Bytes::from_static(
            br#"{"op":0,"s":4,"t":"BRAND_NEW","d":{"x":1}}"#,
        ));
        assert!(
            matches!(&unknown, Payload::Unknown(raw) if raw.t == "BRAND_NEW" && raw.d == br#"{"x":1}"#.as_slice())
        );
        let broken = parse(Bytes::from_static(
            br#"{"op":0,"s":5,"t":"GUILD_DELETE","d":{"id":true}}"#,
        ));
        assert!(matches!(
            broken,
            Payload::ParseError(error) if error.kind == EventKind::GuildDelete && error.seq == Some(5)
        ));
        let unnumbered = parse(Bytes::from_static(
            br#"{"op":0,"s":null,"t":"GUILD_DELETE","d":{"id":true}}"#,
        ));
        assert!(matches!(
            unnumbered,
            Payload::ParseError(error) if error.seq.is_none()
        ));
    }

    #[test]
    fn lost_guild_creates_count_per_guild_until_one_arrives_whole() {
        use crate::shard::task::OversizedMessage;
        use rda_base::metrics::Registry;

        let registry = Arc::new(Registry::new());
        let stages = Stages::new().metrics(Arc::clone(&registry) as _);
        let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
        let counted = || {
            registry.value(
                rda_base::metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL,
                &["3"],
            )
        };
        let oversized = |event| {
            let notice = OversizedMessage {
                event: Some(event),
                guild_id: Some(guild),
                bytes: 40_000_000,
            };
            let _ = envelope(
                3,
                &stages,
                &RealClock::new(),
                ShardEvent::Oversized(notice),
                None,
            );
        };
        let frame = |kind: &str, data: &str| {
            parse(Bytes::from(format!(
                r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#
            )))
        };
        let whole = frame(
            "GUILD_CREATE",
            include_str!("../../../rda-model/tests/fixtures/guild_create.json"),
        );
        assert!(matches!(whole, Payload::Event(_)));

        // Only a GUILD_CREATE counts; a lost one that does not parse does.
        oversized(EventKind::GuildUpdate);
        assert_eq!(stages.lost_guilds.len(), 0);
        oversized(EventKind::GuildCreate);
        stages.track_guild_create(
            3,
            &frame("GUILD_CREATE", r#"{"id":"197038439483310086","roles":1}"#),
        );
        assert_eq!(counted(), None);
        oversized(EventKind::GuildCreate);
        assert_eq!(counted(), Some(1.0));
        oversized(EventKind::GuildCreate);
        assert_eq!(counted(), Some(1.0), "counted once per run of losses");

        // One that arrives whole starts over and drops the entry.
        stages.track_guild_create(3, &whole);
        assert_eq!(stages.lost_guilds.len(), 0);
        for _ in 0..3 {
            oversized(EventKind::GuildCreate);
        }
        assert_eq!(counted(), Some(2.0));

        // An outage keeps the count; the bot leaving drops it.
        stages.track_guild_create(
            3,
            &frame(
                "GUILD_DELETE",
                r#"{"id":"197038439483310086","unavailable":true}"#,
            ),
        );
        assert_eq!(stages.lost_guilds.len(), 1);
        stages.track_guild_create(3, &frame("GUILD_DELETE", r#"{"id":"197038439483310086"}"#));
        assert_eq!(stages.lost_guilds.len(), 0);
    }

    #[test]
    fn shared_lost_guild_creates_follow_the_guild_across_shards() {
        use crate::shard::task::OversizedMessage;
        use rda_base::metrics::Registry;

        let registry = Arc::new(Registry::new());
        let counts = Arc::new(LostGuildCreates::new());
        // Two shards, as before and after a reshard moved the guild.
        let shard = || {
            Stages::new()
                .metrics(Arc::clone(&registry) as _)
                .lost_guild_creates(Arc::clone(&counts))
        };
        let (before, after) = (shard(), shard());
        let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
        let oversized = |number: u32, stages: &Stages| {
            let notice = OversizedMessage {
                event: Some(EventKind::GuildCreate),
                guild_id: Some(guild),
                bytes: 40_000_000,
            };
            let _ = envelope(
                number,
                stages,
                &RealClock::new(),
                ShardEvent::Oversized(notice),
                None,
            );
        };
        oversized(1, &before);
        oversized(1, &before);
        oversized(5, &after);
        assert_eq!(counts.len(), 1);
        assert_eq!(
            registry.value(
                rda_base::metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL,
                &["5"],
            ),
            Some(1.0),
            "the third loss is the third, whichever shard saw it"
        );
    }

    #[test]
    fn an_event_that_panics_twice_is_quarantined_and_once_is_retried() {
        let mut watermark = Watermark::new(64);
        let frame = Bytes::from_static(br#"{"op":0,"s":7,"t":"GUILD_DELETE","d":{"id":"1"}}"#);
        let attempts = Arc::new(AtomicUsize::new(0));
        let stages = |fail_times: usize| {
            let attempts = Arc::clone(&attempts);
            Stages {
                probe: Some(Arc::new(move |_: &Payload| {
                    if attempts.fetch_add(1, Ordering::SeqCst) < fail_times {
                        panic!("poison");
                    }
                })),
                ..Stages::new()
            }
        };

        let token = watermark.issue(7, Mono::ZERO);
        let flaky = stages(1);
        let (payload, _) = process(0, &flaky, frame.clone(), token.as_ref(), None);
        assert!(matches!(
            payload,
            Payload::Event(DispatchEvent::GuildDelete(_))
        ));
        assert_eq!(flaky.quarantined().total(), 0);

        attempts.store(0, Ordering::SeqCst);
        let poison = stages(usize::MAX);
        let (payload, _) = process(3, &poison, frame.clone(), token.as_ref(), None);
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "tried twice, not more");
        let epoch = token.as_ref().unwrap().epoch();
        let expected = QuarantineRecord {
            shard: 3,
            position: Some((epoch, 7)),
            kind: Some(EventKind::GuildDelete),
        };
        assert!(matches!(
            payload,
            Payload::Lifecycle(Lifecycle::Quarantined(record)) if record == expected
        ));
        assert_eq!(poison.quarantined().records(), [expected]);
    }

    /// Takes at most `room` events at a time, recording sequence numbers.
    struct Limited {
        room: AtomicUsize,
        taken: Mutex<Vec<Option<u64>>>,
        abandon_calls: AtomicUsize,
    }

    impl Dispatch for Limited {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            if self.room.load(Ordering::SeqCst) == 0 {
                return Err(Overflow(envelope));
            }
            self.room.fetch_sub(1, Ordering::SeqCst);
            self.taken.lock().unwrap().push(envelope.seq);
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            self.abandon_calls.fetch_add(1, Ordering::SeqCst);
            0
        }
    }

    #[test]
    fn a_parsed_event_is_charged_with_its_struct() {
        use rda_model::gateway::MessageCreate;

        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let message = include_str!("../../../rda-model/tests/fixtures/message.json");
        let frame = format!(r#"{{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{message}}}"#);
        let size = frame.len() + size_of::<MessageCreate>();
        let parsed = envelope(
            0,
            &Stages::new(),
            &RealClock::new(),
            ShardEvent::Dispatch {
                charge: budget.try_charge(frame.len()).unwrap(),
                seq: None,
                frame: Bytes::from(frame),
                received_at: Mono::ZERO,
                trace: None,
            },
            None,
        );
        assert!(matches!(
            parsed.payload,
            Payload::Event(DispatchEvent::MessageCreate(_))
        ));
        let kib = u32::try_from(size.div_ceil(1024)).unwrap();
        assert_eq!(parsed.charge.as_ref().unwrap().kib(), kib);
        assert_eq!(budget.usage_kib().0, kib);
        drop(parsed);
        assert_eq!(budget.usage_kib().0, 0);
    }

    #[tokio::test]
    async fn events_are_dispatched_in_order_and_retried_after_an_overflow() {
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let mut watermark = Watermark::new(64);
        let (sender, receiver) = mpsc::channel(8);
        for seq in 1..=3 {
            let frame = format!(r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1"}}}}"#);
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: watermark.issue(seq, Mono::ZERO),
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                    trace: None,
                })
                .await
                .unwrap();
        }
        let dispatch = Arc::new(Limited {
            room: AtomicUsize::new(2),
            taken: Mutex::default(),
            abandon_calls: AtomicUsize::new(0),
        });
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new(),
            Arc::new(RealClock::new()),
            cancel.clone(),
        ));
        while dispatch.taken.lock().unwrap().len() < 2
            || dispatch.abandon_calls.load(Ordering::SeqCst) == 0
        {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2)]);
        // The dispatcher frees room: the held event goes through.
        dispatch.room.store(1, Ordering::SeqCst);
        while dispatch.taken.lock().unwrap().len() < 3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2), Some(3)]);
        // Dropped envelopes completed their sequence numbers and charges.
        assert_eq!(watermark.advance(Mono::ZERO), 3);
        assert_eq!(budget.usage_kib().0, 0);
        drop(sender);
        task.await.unwrap();
    }

    /// A `GUILD_DELETE` frame with sequence number `seq`; padded past the
    /// parse pool threshold if `large`, with an unparsable ID if `broken`.
    fn guild_delete(seq: u64, large: bool, broken: bool) -> String {
        let id = if broken { "true" } else { r#""1""# };
        let padding = if large {
            "x".repeat(LARGE_PAYLOAD_BYTES)
        } else {
            String::new()
        };
        format!(
            r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":{id},"padding":"{padding}"}}}}"#
        )
    }

    /// Records each dispatched event: its sequence number and payload kind.
    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<(Option<u64>, &'static str)>>,
    }

    impl Recorder {
        async fn wait_for(&self, count: usize) -> Vec<(Option<u64>, &'static str)> {
            while self.seen.lock().unwrap().len() < count {
                RealClock::new().sleep(Duration::from_millis(1)).await;
            }
            self.seen.lock().unwrap().clone()
        }
    }

    impl Dispatch for Recorder {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            let kind = match envelope.payload {
                Payload::Event(DispatchEvent::GuildDelete(_)) => "event",
                Payload::ParseError(_) => "parse error",
                _ => "other",
            };
            self.seen.lock().unwrap().push((envelope.seq, kind));
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            0
        }
    }

    /// Runs a processing task with `pool` over `frames` until they are all
    /// dispatched; `pause` runs once the frames are queued.
    async fn run_frames(
        pool: ParsePool,
        frames: Vec<String>,
        pause: impl AsyncFnOnce(&Recorder),
    ) -> Vec<(Option<u64>, &'static str)> {
        let budget = ByteBudget::new(16 * 1024 * 1024)
            .unwrap()
            .shard(16 * 1024 * 1024, 0)
            .unwrap();
        let mut watermark = Watermark::new(64);
        let (sender, receiver) = mpsc::channel(8);
        let count = frames.len();
        let dispatch = Arc::new(Recorder::default());
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new().parse_pool(pool),
            Arc::new(RealClock::new()),
            Cancellation::new(),
        ));
        for (seq, frame) in (1..).zip(frames) {
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: watermark.issue(seq, Mono::ZERO),
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                    trace: None,
                })
                .await
                .unwrap();
        }
        pause(&dispatch).await;
        let seen = dispatch.wait_for(count).await;
        drop(sender);
        task.await.unwrap();
        assert_eq!(watermark.advance(Mono::ZERO), count as u64);
        assert_eq!(budget.usage_kib().0, 0, "every charge was released");
        seen
    }

    #[tokio::test]
    async fn large_frames_go_to_the_pool_and_events_stay_in_order() {
        let pool = ParsePool::with_threads(NonZeroUsize::MIN, Arc::new(RealClock::new())).unwrap();
        // Hold the pool's only thread, so the large frames wait.
        let (release, gate) = std::sync::mpsc::channel::<()>();
        pool.run(move || {
            let _ = gate.recv();
        });
        let frames = vec![
            guild_delete(1, true, false),
            guild_delete(2, false, false),
            // Waits for the pool's permit, which the first frame holds.
            guild_delete(3, true, false),
            guild_delete(4, false, false),
        ];
        let seen = run_frames(pool.clone(), frames, async |dispatch: &Recorder| {
            RealClock::new().sleep(Duration::from_millis(50)).await;
            // The small frames were not dispatched ahead of the large one.
            assert!(dispatch.seen.lock().unwrap().is_empty());
            release.send(()).unwrap();
        })
        .await;
        let expected: Vec<_> = (1..=4).map(|seq| (Some(seq), "event")).collect();
        assert_eq!(seen, expected);
        let stats = pool.stats();
        assert_eq!((stats.parsed, stats.panics, stats.waits), (2, 0, 2));
        assert!(stats.wait_max >= Duration::from_millis(40), "{stats:?}");
        assert!(stats.wait_total >= stats.wait_max);
    }

    #[tokio::test]
    async fn a_large_frame_that_does_not_parse_is_a_parse_error_in_order() {
        let pool = ParsePool::with_threads(NonZeroUsize::MIN, Arc::new(RealClock::new())).unwrap();
        let frames = vec![guild_delete(1, true, true), guild_delete(2, false, false)];
        let seen = run_frames(pool.clone(), frames, async |_: &Recorder| {}).await;
        assert_eq!(seen, [(Some(1), "parse error"), (Some(2), "event")]);
        assert_eq!(pool.stats().parsed, 1);
    }

    #[tokio::test]
    async fn after_shutdown_large_frames_are_parsed_on_the_task() {
        let pool =
            ParsePool::with_threads(NonZeroUsize::new(2).unwrap(), Arc::new(RealClock::new()))
                .unwrap();
        assert_eq!(pool.stats().threads, 2);
        pool.shutdown().await;
        assert_eq!(pool.stats().threads, 0, "every thread exited");
        pool.shutdown().await;
        let frames = vec![guild_delete(1, true, false), guild_delete(2, false, false)];
        let seen = run_frames(pool.clone(), frames, async |_: &Recorder| {}).await;
        assert_eq!(seen, [(Some(1), "event"), (Some(2), "event")]);
        assert_eq!(pool.stats().parsed, 0);
    }

    #[test]
    fn a_parse_that_panicked_on_the_pool_counts_as_the_first_attempt() {
        let mut watermark = Watermark::new(64);
        let token = watermark.issue(9, Mono::ZERO);
        let frame = Bytes::from(guild_delete(9, false, false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let poison = Stages {
            probe: Some(Arc::new(move |_: &Payload| {
                counter.fetch_add(1, Ordering::SeqCst);
                panic!("poison");
            })),
            ..Stages::new()
        };
        let (payload, _) = process(1, &poison, frame.clone(), token.as_ref(), Some(None));
        assert_eq!(attempts.load(Ordering::SeqCst), 1, "one retry on the task");
        assert!(matches!(
            payload,
            Payload::Lifecycle(Lifecycle::Quarantined(_))
        ));
        assert_eq!(poison.quarantined().total(), 1);

        // Without the panic, the retry on the task parses the frame.
        let (payload, _) = process(1, &Stages::new(), frame, token.as_ref(), Some(None));
        assert!(matches!(
            payload,
            Payload::Event(DispatchEvent::GuildDelete(_))
        ));
    }

    #[test]
    fn what_parsing_tolerated_is_counted_in_the_stages_sink() {
        use rda_base::metrics::{self, Registry};

        let registry = Arc::new(Registry::new());
        let stages = Stages::new().metrics(Arc::clone(&registry) as _);
        let mut guild: serde_json::Value = serde_json::from_str(include_str!(
            "../../../rda-model/tests/fixtures/guild_create.json"
        ))
        .unwrap();
        guild["channels"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": false, "type": 0}));
        guild["members"][0].as_object_mut().unwrap().remove("deaf");
        let frame = Bytes::from(format!(
            r#"{{"op":0,"s":1,"t":"GUILD_CREATE","d":{guild}}}"#
        ));

        // Parsed on the task, and on the pool.
        let (payload, _) = process(1, &stages, frame.clone(), None, None);
        let Payload::Event(DispatchEvent::GuildCreate(created)) = payload else {
            panic!("expected GUILD_CREATE, got {payload:?}");
        };
        let rda_model::gateway::GuildCreate::Available(created) = *created else {
            panic!("expected an available guild");
        };
        assert_eq!(created.channels.len(), 2, "the bad channel is left out");
        let mut report = DecodeReport::new();
        let pooled = parse_reported(frame, &mut report);
        let _ = process(1, &stages, Bytes::new(), None, Some(Some((pooled, report))));

        let dropped = registry.value(
            metrics::MODEL_ELEMENTS_DEGRADED_TOTAL,
            &["Channel", "dropped"],
        );
        let missing = registry.value(metrics::MODEL_MISSING_FIELD_TOTAL, &["GuildMember", "deaf"]);
        assert_eq!((dropped, missing), (Some(2.0), Some(2.0)));
    }

    /// Records whether the cache knew the guild when each event arrived.
    #[cfg(feature = "cache")]
    struct SeesCache {
        cache: Arc<rda_cache::Cache>,
        /// Per event: whether the guild was cached, and whether the
        /// payload was a cache event.
        seen: Mutex<Vec<(bool, bool)>>,
    }

    #[cfg(feature = "cache")]
    impl Dispatch for SeesCache {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            let hidden = matches!(
                &envelope.payload,
                Payload::Cache(rda_cache::CacheEvent::ChannelHidden { .. })
            );
            let known = self
                .cache
                .guild(rda_model::id::GuildId::new(1).unwrap())
                .is_some();
            self.seen.lock().unwrap().push((known, hidden));
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            0
        }
    }

    #[cfg(feature = "cache")]
    #[test]
    fn updates_carry_the_value_they_replaced() {
        let stages = Stages::new().cache(Arc::new(rda_cache::Cache::new()));
        let frame = |kind: &str, data: &str| {
            Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
        };
        let channel = |name: &str| {
            format!(
                r#"{{"id":"2","guild_id":"1","type":0,"name":"{name}","position":0,"flags":0}}"#
            )
        };
        for (kind, data) in [
            (
                "GUILD_CREATE",
                r#"{"id":"1","unavailable":true}"#.to_owned(),
            ),
            ("CHANNEL_CREATE", channel("first")),
        ] {
            let (_, old) = stages.run(parse(frame(kind, &data)), None);
            assert!(old.is_none(), "{kind} replaces nothing");
        }
        let (payload, old) = stages.run(parse(frame("CHANNEL_UPDATE", &channel("second"))), None);
        assert!(matches!(
            payload,
            Payload::Event(DispatchEvent::ChannelUpdate(_))
        ));
        let Some(rda_cache::OldValue::Channel(old)) = old else {
            panic!("expected the old channel, got {old:?}");
        };
        assert_eq!(&*old.name, "first");
    }

    #[cfg(feature = "cache")]
    #[test]
    fn a_dropped_guild_create_marks_its_guild_for_a_refetch() {
        use crate::shard::task::OversizedMessage;

        let cache = Arc::new(rda_cache::Cache::new());
        let stages = Stages::new().cache(Arc::clone(&cache));
        let guild = rda_model::id::GuildId::new(4).unwrap();
        let dropped = |event, guild_id| OversizedMessage {
            event,
            guild_id,
            bytes: 9000,
        };
        for notice in [
            dropped(None, None),
            dropped(Some(EventKind::GuildUpdate), Some(guild)),
        ] {
            let envelope = envelope(
                0,
                &stages,
                &RealClock::new(),
                ShardEvent::Oversized(notice),
                None,
            );
            assert!(matches!(
                envelope.payload,
                Payload::Lifecycle(Lifecycle::Oversized(seen)) if seen == notice
            ));
        }
        assert_eq!(cache.guild_count(), 0, "only a GUILD_CREATE is fetched");
        let notice = dropped(Some(EventKind::GuildCreate), Some(guild));
        let _ = envelope(
            0,
            &stages,
            &RealClock::new(),
            ShardEvent::Oversized(notice),
            None,
        );
        assert_eq!(
            cache.guild(guild).map(|cached| cached.state()),
            Some(rda_cache::GuildCacheState::Suspect)
        );
    }

    #[cfg(feature = "cache")]
    #[test]
    fn events_that_do_not_parse_mark_their_guild_for_a_refresh() {
        use rda_cache::GuildCacheState;

        let cache = Arc::new(rda_cache::Cache::new());
        let stages = Stages::new().cache(Arc::clone(&cache));
        let frame = |kind: &str, data: &str| {
            Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
        };
        let state = |id: u64| {
            cache
                .guild(rda_model::id::GuildId::new(id).unwrap())
                .map(|guild| guild.state())
        };
        let _ = stages.run(
            parse(frame("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#)),
            None,
        );
        assert_eq!(state(1), Some(GuildCacheState::Unavailable));
        // Events that say nothing about the guild's own data leave it alone.
        for (kind, data) in [
            ("MESSAGE_CREATE", r#"{"id":"2","guild_id":"1","content":7}"#),
            ("TYPING_START", r#"{"guild_id":"1","timestamp":"now"}"#),
            ("PRESENCE_UPDATE", r#"{"guild_id":"1","user":7}"#),
        ] {
            let (payload, _) = stages.run(parse(frame(kind, data)), None);
            assert!(matches!(payload, Payload::ParseError(_)), "{kind}");
        }
        assert_eq!(state(1), Some(GuildCacheState::Unavailable));
        assert_eq!(cache.suspect_marks(), 0);
        // A channel with a type of the wrong kind: the event is lost, so
        // the guild's channels may be out of date.
        let (payload, _) = stages.run(
            parse(frame(
                "CHANNEL_UPDATE",
                r#"{"id":"2","guild_id":"1","type":"text"}"#,
            )),
            None,
        );
        assert!(matches!(&payload, Payload::ParseError(failed)
            if failed.guild_id() == rda_model::id::GuildId::new(1)));
        assert_eq!(state(1), Some(GuildCacheState::Suspect));
        assert_eq!(cache.suspect_marks(), 1);
        // A guild the cache does not know gains nothing from a lost update.
        let _ = stages.run(
            parse(frame("CHANNEL_UPDATE", r#"{"id":"2","guild_id":"3"}"#)),
            None,
        );
        assert_eq!(state(3), None);
        // A lost GUILD_CREATE adds the guild, so it is fetched over REST.
        let _ = stages.run(
            parse(frame("GUILD_CREATE", r#"{"id":"4","roles":"none"}"#)),
            None,
        );
        assert_eq!(state(4), Some(GuildCacheState::Suspect));
        assert_eq!(cache.suspect_marks(), 2);
    }

    /// Shards that wait to replace others, of which guild 1 has one that
    /// serves.
    #[cfg(feature = "cache")]
    struct Replacement(Mutex<StandbyState>);

    #[cfg(feature = "cache")]
    impl Standby for Replacement {
        fn state(&self) -> StandbyState {
            *self.0.lock().unwrap()
        }

        fn is_served(&self, guild: rda_model::id::GuildId) -> bool {
            guild.get() == 1
        }
    }

    #[cfg(feature = "cache")]
    #[test]
    fn waiting_shards_leave_the_guilds_of_the_serving_ones_alone() {
        use rda_cache::{EventPosition, GuildCacheState};

        let cache = Arc::new(rda_cache::Cache::new());
        let serving = Stages::new().cache(Arc::clone(&cache));
        let standby = Arc::new(Replacement(Mutex::new(StandbyState::Waiting)));
        let waiting = serving.clone().standby(Arc::clone(&standby) as _);
        let guild = |id: u64| rda_model::id::GuildId::new(id).unwrap();
        // The positions of a new generation are above every earlier one.
        let run = |stages: &Stages, (epoch, seq): (u64, u64), kind: &str, data: String| {
            let frame = Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#));
            let token = SeqToken::external(1, 1, || {}).ordered_at(epoch, seq);
            let payload = parse(frame);
            assert!(matches!(payload, Payload::Event(_)), "{kind}: {payload:?}");
            let _ = stages.run(payload, Some(&token));
        };
        let create = |id: u64, name: &str| {
            include_str!("../../../rda-model/tests/fixtures/guild_create.json")
                .replacen("197038439483310086", &id.to_string(), 1)
                .replacen("Discord Testers", name, 1)
        };
        let name = |id: u64| {
            cache.guild(guild(id)).and_then(|cached| {
                cached
                    .structure()
                    .guild()
                    .map(|guild| guild.name.to_string())
            })
        };

        run(&serving, (1, 1), "GUILD_CREATE", create(1, "Served"));
        run(&waiting, (100, 1), "GUILD_CREATE", create(1, "Replaced"));
        run(&waiting, (100, 2), "GUILD_CREATE", create(2, "Added"));
        assert_eq!(name(1).as_deref(), Some("Served"));
        assert_eq!(name(2).as_deref(), Some("Added"));
        // Other events count, but leave no position behind: the serving
        // shard's next event is none the cache has seen.
        let role = |id: u64| {
            format!(
                r#"{{"guild_id":"1","role":{{"id":"{id}","name":"r","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}}}"#
            )
        };
        let has_role = |id: u64| {
            let id = rda_model::id::RoleId::new(id).unwrap();
            cache
                .guild(guild(1))
                .unwrap()
                .structure()
                .role(id)
                .is_some()
        };
        run(&waiting, (100, 3), "GUILD_ROLE_CREATE", role(11));
        assert!(has_role(11));
        assert_eq!(
            cache.guild(guild(1)).unwrap().applied(),
            Some(EventPosition::new(1, 1))
        );
        run(&serving, (1, 2), "GUILD_ROLE_CREATE", role(12));
        assert!(has_role(12));

        // Given up: what is still on its way changes nothing.
        *standby.0.lock().unwrap() = StandbyState::Discarded;
        run(&waiting, (100, 4), "GUILD_ROLE_CREATE", role(13));
        run(&waiting, (100, 5), "GUILD_CREATE", create(3, "Late"));
        assert!(!has_role(13));
        assert_eq!(name(3), None);

        // Taken over: applied like any shard's events, with positions.
        *standby.0.lock().unwrap() = StandbyState::Serving;
        run(&waiting, (100, 6), "GUILD_CREATE", create(1, "Replaced"));
        assert_eq!(name(1).as_deref(), Some("Replaced"));
        let replaced = cache.guild(guild(1)).unwrap();
        assert_eq!(replaced.applied(), Some(EventPosition::new(100, 6)));
        assert_eq!(replaced.state(), GuildCacheState::Ready);
    }

    #[cfg(feature = "cache")]
    #[test]
    fn external_tokens_order_the_cache_only_with_a_position_and_skip_ready() {
        let cache = Arc::new(rda_cache::Cache::new());
        let stages = Stages::new().cache(Arc::clone(&cache));
        let frame = |kind: &str, data: &str| {
            Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
        };
        let external = |position: Option<(u64, u64)>| {
            let token = SeqToken::external(1, 1, || {});
            match position {
                Some((major, minor)) => token.ordered_at(major, minor),
                None => token,
            }
        };
        let guild = rda_model::id::GuildId::new(1).unwrap();
        let create = frame("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#);
        let _ = stages.run(parse(create), Some(&external(Some((10, 0)))));
        let applied = cache.guild(guild).unwrap().applied();
        assert_eq!(applied, Some(rda_cache::EventPosition::new(10, 0)));
        // An earlier stream position is a repeat; no position, no check.
        let delete = frame("GUILD_DELETE", r#"{"id":"1"}"#);
        let _ = stages.run(parse(delete.clone()), Some(&external(Some((9, 5)))));
        assert!(cache.guild(guild).is_some(), "repeat skipped");
        let _ = stages.run(parse(delete), Some(&external(None)));
        assert!(cache.guild(guild).is_none());
        // A READY from elsewhere adds no guilds; the control lists do.
        let ready = frame(
            "READY",
            r#"{"v":10,"user":{"id":"42","username":"b","discriminator":"0","avatar":null,"global_name":null},"guilds":[{"id":"7","unavailable":true}],"session_id":"s","resume_gateway_url":"wss://x","shard":[0,1],"application":{"id":"42","flags":0}}"#,
        );
        let (payload, _) = stages.run(parse(ready), Some(&external(Some((11, 0)))));
        assert!(matches!(payload, Payload::Event(DispatchEvent::Ready(_))));
        assert_eq!(cache.guild_count(), 0);
    }

    #[cfg(all(feature = "cache", feature = "unstable-event-source"))]
    #[tokio::test]
    async fn control_envelopes_update_the_cache_and_are_not_dispatched() {
        use crate::source::control::ShardGuilds;
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let (sender, receiver) = mpsc::channel(8);
        let create = Bytes::from_static(
            br#"{"op":0,"s":1,"t":"GUILD_CREATE","d":{"id":"1","unavailable":true}}"#,
        );
        let ready =
            br#"{"op":0,"s":1,"t":"READY","d":{"user":{"id":"42"},"guilds":[],"shard":[0,1]}}"#;
        let control = ShardGuilds::from_ready(ready, 0, 1, 1).unwrap()[0].frame();
        for frame in [create, control] {
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: Some(SeqToken::external(1, 1, || {})),
                    frame,
                    received_at: Mono::ZERO,
                    trace: None,
                })
                .await
                .unwrap();
        }
        drop(sender);
        let cache = Arc::new(rda_cache::Cache::new());
        let dispatch = Arc::new(SeesCache {
            cache: cache.clone(),
            seen: Mutex::default(),
        });
        run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new().cache(cache.clone()),
            Arc::new(RealClock::new()),
            Cancellation::new(),
        )
        .await;
        assert_eq!(dispatch.seen.lock().unwrap().len(), 1, "only GUILD_CREATE");
        assert_eq!(cache.guild_count(), 0, "the empty list removed the guild");
        assert_eq!(cache.current_user_id().map(|id| id.get()), Some(42));
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn the_cache_is_updated_before_the_event_is_dispatched() {
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let (sender, receiver) = mpsc::channel(8);
        for (seq, (kind, data)) in [
            ("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#),
            (
                "CHANNEL_UPDATE",
                r#"{"id":"2","guild_id":"1","type":0,"name":"","position":0,"flags":131072}"#,
            ),
            ("GUILD_DELETE", r#"{"id":"1"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let frame = format!(r#"{{"op":0,"s":{seq},"t":"{kind}","d":{data}}}"#);
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: None,
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                    trace: None,
                })
                .await
                .unwrap();
        }
        drop(sender);
        let cache = Arc::new(rda_cache::Cache::new());
        let dispatch = Arc::new(SeesCache {
            cache: cache.clone(),
            seen: Mutex::default(),
        });
        run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new().cache(cache.clone()),
            Arc::new(RealClock::new()),
            Cancellation::new(),
        )
        .await;
        // Created before the first handler ran, removed before the last;
        // the hidden channel's update arrives as a cache event.
        assert_eq!(
            *dispatch.seen.lock().unwrap(),
            [(true, false), (true, true), (false, false)]
        );
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn an_idle_task_runs_cache_commands() {
        let cache = Arc::new(rda_cache::Cache::new());
        let mut ready = br#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::Ready, &mut ready).unwrap());
        let mut create = br#"{"id":"5","unavailable":true}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
        let mut channel =
            br#"{"id":"6","guild_id":"5","type":0,"name":"c","position":0,"flags":0}"#.to_vec();
        let DispatchEvent::ChannelCreate(channel) =
            DispatchEvent::from_json(EventKind::ChannelCreate, &mut channel).unwrap()
        else {
            unreachable!()
        };
        let rda_model::channel::Channel::Guild(channel) = *channel else {
            unreachable!()
        };
        cache
            .submit(rda_cache::CacheCommand::FillIfAbsent(
                rda_cache::CacheEntity::Channel(Box::new(channel)),
            ))
            .unwrap();

        let (_sender, receiver) = mpsc::channel(1);
        let dispatch = Arc::new(Limited {
            room: AtomicUsize::new(0),
            taken: Mutex::default(),
            abandon_calls: AtomicUsize::new(0),
        });
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch,
            Stages::new().cache(cache.clone()),
            Arc::new(rda_rt::test::TestClock::new(
                rda_base::time::Wall::from_unix_millis(0),
            )),
            cancel.clone(),
        ));
        let guild = cache
            .guild(rda_model::id::GuildId::new(5).unwrap())
            .unwrap();
        let channel_id = rda_model::id::ChannelId::new(6).unwrap();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(guild.structure().channel(channel_id).is_some());
        cancel.cancel();
        task.await.unwrap();
    }

    /// Keeps every dispatched envelope.
    #[cfg(feature = "cache")]
    #[derive(Default)]
    struct Keeps {
        envelopes: Mutex<Vec<Envelope>>,
    }

    #[cfg(feature = "cache")]
    impl Dispatch for Keeps {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            self.envelopes.lock().unwrap().push(envelope);
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            0
        }
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn a_guild_a_command_removed_is_announced_as_a_guild_delete() {
        let cache = Arc::new(rda_cache::Cache::new());
        let mut ready = br#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::Ready, &mut ready).unwrap());
        let mut create =
            include_bytes!("../../../rda-model/tests/fixtures/guild_create.json").to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
        let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
        let base_version = cache.guild(guild).unwrap().version();
        // A REST request showed the bot is no longer in the guild.
        cache
            .submit(rda_cache::CacheCommand::remove_guild(guild, base_version))
            .unwrap();

        let (_sender, receiver) = mpsc::channel(1);
        let dispatch = Arc::new(Keeps::default());
        let cancel = Cancellation::new();
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new().cache(cache.clone()),
            Arc::new(clock.clone()),
            cancel.clone(),
        ));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(cache.guild(guild).is_none());
        {
            let envelopes = dispatch.envelopes.lock().unwrap();
            let [envelope] = &envelopes[..] else {
                panic!("one announcement expected: {envelopes:?}");
            };
            assert_eq!((envelope.shard, envelope.seq), (0, None));
            let Payload::Event(DispatchEvent::GuildDelete(deleted)) = &envelope.payload else {
                panic!("not a GUILD_DELETE: {:?}", envelope.payload);
            };
            assert_eq!((deleted.id, deleted.unavailable), (guild, None));
            assert!(
                matches!(&envelope.old, Some(rda_cache::OldValue::Guild(old)) if old.name == "Discord Testers")
            );
        }
        // A removal that is skipped (the bot was added back since the
        // request) announces nothing.
        let mut create =
            include_bytes!("../../../rda-model/tests/fixtures/guild_create.json").to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
        cache
            .submit(rda_cache::CacheCommand::remove_guild(guild, base_version))
            .unwrap();
        clock.advance(COMMAND_TICK).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(cache.guild(guild).is_some());
        assert_eq!(dispatch.envelopes.lock().unwrap().len(), 1);
        cancel.cancel();
        task.await.unwrap();
    }
}
