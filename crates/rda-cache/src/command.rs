//! Cache commands: writes from outside the event stream (REST fills,
//! refreshes, removals and sweeps), executed by each guild's single writer.

use std::collections::VecDeque;
use std::sync::Arc;

use parking_lot::Mutex;
use rda_model::channel::{Channel, Thread, ThreadMember, Threads};
use rda_model::guild::{Guild, GuildChannel, GuildMember, GuildRole};
use rda_model::id::{ChannelId, GuildId, Id, RoleId};
use rda_model::voice::VoiceState;

use rda_base::time::Wall;

use crate::Cache;
use crate::guild::{CachedChannel, GuildCache};
use crate::preflight::AddsChannels;
use crate::sweep::Sweeper;

/// How many deleted IDs each guild remembers. A tombstone only has to
/// outlive the REST requests that were in flight when its entity was
/// deleted, so a bounded number is enough.
pub(crate) const TOMBSTONES_PER_GUILD: usize = 1024;

/// How many commands one shard's mailbox holds before
/// [`Cache::submit`](crate::Cache::submit) refuses more.
pub const MAILBOX_CAPACITY: usize = 4096;

/// How many commands [`Cache::run_commands`](crate::Cache::run_commands)
/// executes per call, so commands never hold up events for long.
pub const COMMANDS_PER_RUN: usize = 64;

/// An entity fetched over REST, to be added to the cache only if the cache
/// does not have it. The entities are boxed so commands stay small in the
/// mailbox.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CacheEntity {
    /// A guild channel.
    Channel(Box<GuildChannel>),
    /// A guild role.
    #[non_exhaustive]
    Role {
        /// The role's guild.
        guild_id: GuildId,
        /// The role.
        role: Box<GuildRole>,
    },
    /// A thread.
    Thread(Box<Thread>),
}

impl CacheEntity {
    /// The [`Role`](Self::Role) `role` of a guild.
    pub fn role(guild_id: GuildId, role: GuildRole) -> Self {
        Self::Role {
            guild_id,
            role: Box::new(role),
        }
    }

    /// The guild the entity belongs to.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::Channel(channel) => channel.guild_id,
            Self::Role { guild_id, .. } => *guild_id,
            Self::Thread(thread) => thread.guild_id,
        }
    }
}

/// A write to the cache from outside the event stream.
///
/// Gateway events are the source of truth; a command only fills gaps. It
/// is not executed by the caller but queued for the processing task of the
/// guild's shard (the guild's only writer), which runs commands between
/// events.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CacheCommand {
    /// Adds an entity fetched over REST, unless the cache already has it
    /// (a gateway event is newer than any REST response) or it was deleted
    /// recently (a stale response must not bring it back, since no later
    /// event would ever remove it). Ignored for a guild the cache does not
    /// know.
    FillIfAbsent(CacheEntity),
    /// Restores a guild from a fresh REST copy, if the guild is neither
    /// [`Ready`](crate::GuildCacheState::Ready) nor
    /// [`Partial`](crate::GuildCacheState::Partial) (the events of such a
    /// guild keep its structure newer than any REST response). A refresh
    /// that makes the guild `Partial` reports
    /// [`CommandOutcome::GuildRefilled`] through
    /// [`Cache::run_commands_with`](crate::Cache::run_commands_with).
    ///
    /// If no event changed the guild since the fetch began (its
    /// [`version`](crate::GuildCache::version) still equals the refresh's
    /// [`base_version`](GuildRefresh::base_version)), the structure
    /// (metadata, roles, emojis, stickers, channels), the active threads
    /// and the bot's membership are replaced, and the guild is `Partial`:
    /// permission checks answer for it again, but it is not `Ready` until
    /// its next `GUILD_CREATE`. Obfuscated channels are kept, since REST
    /// never returns channels the bot cannot see. Voice states, presences,
    /// stage instances, scheduled events and other members cannot be
    /// fetched over REST and stay as they were.
    ///
    /// If events did change the guild in between (or the base version is
    /// unknown), the REST copy is older than some of the cached data, so it
    /// only fills gaps: channels, roles and threads the cache lacks are
    /// added, and the metadata, emojis, stickers and bot member only if the
    /// cache has none. Nothing cached is replaced or removed, and the guild
    /// keeps its state: fetch it again for a full refresh.
    ///
    /// Either way, a channel, role or thread deleted recently is never
    /// added back: no later event would remove it again.
    Refresh(Box<GuildRefresh>),
    /// Removes the candidates a [`Sweeper`] found, after checking each one
    /// again. Queued by [`Cache::sweep`](crate::Cache::sweep).
    #[non_exhaustive]
    Sweep {
        /// The guild swept.
        guild_id: GuildId,
        /// The sweeper that found the candidates.
        sweeper: Sweeper,
        /// The time the sweep judges against.
        now: Wall,
        /// The candidate IDs (threads, events, stage instances or users,
        /// as the sweeper says). For
        /// [`Sweeper::ExpiredInvites`](crate::Sweeper::ExpiredInvites),
        /// whose invites have codes rather than IDs, only the count
        /// matters: the writer finds the expired invites again itself.
        ids: Vec<u64>,
    },
    /// Removes a guild the bot is no longer in, as a `GUILD_DELETE` for a
    /// guild the bot left does: the guild's data goes, its members release
    /// their users and its cached messages are forgotten. For a guild whose
    /// `GUILD_DELETE` was lost, when a REST request for it shows the bot is
    /// no longer a member (Discord answers `Unknown Guild`).
    ///
    /// Only if the guild's [`version`](crate::GuildCache::version) still
    /// equals `base_version`, read before that request was sent. A moved
    /// version means events changed the guild since, for example a
    /// `GUILD_CREATE` because the bot was added back, and the guild stays.
    /// A guild that was removed and added again in between is a new entry
    /// with a new version, so it stays too.
    ///
    /// Consumers of the event stream learn of a removal from the guild's
    /// `GUILD_DELETE`, which never came: a removal reports
    /// [`CommandOutcome::GuildRemoved`] through
    /// [`Cache::run_commands_with`](crate::Cache::run_commands_with), and
    /// the gateway pipeline dispatches a `GUILD_DELETE` for it in its place.
    #[non_exhaustive]
    RemoveGuild {
        /// The guild to remove.
        guild_id: GuildId,
        /// The guild's version read before the request that showed it
        /// gone.
        base_version: u64,
    },
}

impl CacheCommand {
    /// [`RemoveGuild`](Self::RemoveGuild): removes a guild the bot is no
    /// longer in, unless its version is no longer `base_version`.
    pub fn remove_guild(guild_id: GuildId, base_version: u64) -> Self {
        Self::RemoveGuild {
            guild_id,
            base_version,
        }
    }

    /// The guild the command writes to.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::FillIfAbsent(entity) => entity.guild_id(),
            Self::Sweep { guild_id, .. } => *guild_id,
            Self::Refresh(refresh) => refresh.guild.id,
            Self::RemoveGuild { guild_id, .. } => *guild_id,
        }
    }
}

/// A change made by a [`CacheCommand`] that consumers of the event stream
/// need to hear about, because the gateway event that would have told them
/// was lost. Reported by
/// [`Cache::run_commands_with`](crate::Cache::run_commands_with).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CommandOutcome {
    /// A [`CacheCommand::RemoveGuild`] removed the guild: the bot is no
    /// longer in it, but its `GUILD_DELETE` was lost. Whatever reacts to the
    /// bot leaving a guild (per-guild state, readiness, copies of the cache
    /// elsewhere) should react now as it would to that `GUILD_DELETE`.
    #[non_exhaustive]
    GuildRemoved {
        /// The removed guild.
        guild_id: GuildId,
        /// The guild's metadata as the cache last had it, if it had any
        /// (a guild known only from `READY` has none): what a
        /// `GUILD_DELETE` would carry as its old value.
        last_known: Option<Arc<Guild>>,
    },
    /// A [`CacheCommand::Refresh`] replaced the guild's data with a fresh
    /// REST copy and made it [`Partial`](crate::GuildCacheState::Partial), for
    /// example a guild whose `GUILD_CREATE` did not parse or was too large
    /// to receive. Whatever waits for the guild's `GUILD_CREATE` (such as
    /// readiness after `READY`) can count the guild as arrived now. A
    /// refresh that only filled gaps, or was skipped because the guild was
    /// `Ready` or `Partial` already, reports nothing.
    #[non_exhaustive]
    GuildRefilled {
        /// The refreshed guild.
        guild_id: GuildId,
    },
    /// The command panicked and was given up, almost always because of the
    /// bot's own code that ran in it: a member model or a filter of the
    /// [`CachePolicy`](crate::CachePolicy). The guild stays in the state it
    /// was in, and the commands after this one run as usual.
    #[non_exhaustive]
    Panicked {
        /// The guild the command was for.
        guild_id: GuildId,
    },
}

/// A guild's data fetched over REST: `GET /guilds/{id}`,
/// `GET /guilds/{id}/channels`, `GET /guilds/{id}/threads/active`, the
/// bot's own member (`GET /guilds/{id}/members/{bot id}`) and, when set
/// with [`with_current_voice_state`](Self::with_current_voice_state), the
/// bot's own voice state (`GET /guilds/{id}/voice-states/@me`). See
/// [`CacheCommand::Refresh`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GuildRefresh {
    /// The guild's metadata, roles, emojis and stickers.
    pub guild: Guild,
    /// The channels the bot can see.
    pub channels: Vec<Channel>,
    /// The active threads.
    pub threads: Vec<Thread>,
    /// The bot's memberships in those threads.
    pub thread_members: Vec<ThreadMember>,
    /// The bot's own membership, if it was fetched.
    pub current_member: Option<GuildMember>,
    /// The guild's [`version`](crate::GuildCache::version) read before the
    /// first request was sent; `None` if unknown, which the refresh treats
    /// as "events may have changed the guild since". Set it with
    /// [`with_base_version`](Self::with_base_version).
    pub base_version: Option<u64>,
    /// The bot's own voice state: `None` if it was not fetched,
    /// `Some(None)` if the bot is in no voice channel of the guild.
    pub(crate) current_voice_state: Option<Option<VoiceState>>,
}

impl GuildRefresh {
    /// A refresh from the responses of the guild, channel, thread and
    /// member requests.
    pub fn new(
        guild: Guild,
        channels: Vec<Channel>,
        threads: Threads,
        current_member: Option<GuildMember>,
    ) -> Self {
        Self {
            guild,
            channels,
            threads: threads.threads,
            thread_members: threads.members,
            current_member,
            base_version: None,
            current_voice_state: None,
        }
    }

    /// Records the bot's own voice state in the guild, fetched with
    /// `GET /guilds/{id}/voice-states/@me`: `Some(state)` when Discord
    /// returned one, `None` when it answered `Unknown Voice State`
    /// (code 10065) because the bot is in no voice channel there.
    ///
    /// The refresh then restores the bot's voice state with the rest of
    /// the guild: it is stored if the bot is in a voice channel and
    /// removed if not. Only a refresh that replaces the guild's data uses
    /// it: when events changed the guild while the requests were in flight
    /// (see [`with_base_version`](Self::with_base_version)), including the
    /// bot's own `VOICE_STATE_UPDATE`, the cache's copy is newer and the
    /// fetched state is ignored. Without this call the bot's voice state
    /// is left as the cache has it.
    // discord: developers/resources/voice.mdx, "Get Current User Voice
    // State"; developers/topics/opcodes-and-status-codes.mdx, 10065
    // "Unknown voice state".
    #[must_use]
    pub fn with_current_voice_state(mut self, state: Option<VoiceState>) -> Self {
        self.current_voice_state = Some(state);
        self
    }

    /// The bot's own voice state, if it was fetched (see
    /// [`with_current_voice_state`](Self::with_current_voice_state)):
    /// `Some(None)` when the bot is in no voice channel of the guild.
    pub fn current_voice_state(&self) -> Option<Option<&VoiceState>> {
        self.current_voice_state.as_ref().map(Option::as_ref)
    }

    /// Records `version`, the guild's
    /// [`GuildCache::version`](crate::GuildCache::version) read before the
    /// first request was sent. Without it the refresh only fills gaps and
    /// never makes the guild `Partial` (see [`CacheCommand::Refresh`]).
    #[must_use]
    pub fn with_base_version(mut self, version: u64) -> Self {
        self.base_version = Some(version);
        self
    }
}

/// Why [`Cache::submit`](crate::Cache::submit) refused a command; it holds
/// the command.
#[derive(Debug)]
#[non_exhaustive]
pub enum SubmitError {
    /// No `READY` was applied yet, so the cache does not know which shard
    /// writes the guild.
    NoSession(CacheCommand),
    /// The shard's mailbox is full ([`MAILBOX_CAPACITY`]): its processing
    /// task is behind. Try again later, or skip the fill.
    MailboxFull(CacheCommand),
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSession(_) => f.write_str(
                "the cache has not seen a READY yet, so it cannot route the command to a shard",
            ),
            Self::MailboxFull(_) => f.write_str(
                "the shard's cache command mailbox is full; its processing task is behind, try later",
            ),
        }
    }
}

impl std::error::Error for SubmitError {}

/// One shard's queue of commands.
#[derive(Debug, Default)]
pub(crate) struct Mailbox {
    commands: Mutex<VecDeque<CacheCommand>>,
}

impl Mailbox {
    pub(crate) fn push(&self, command: CacheCommand) -> Result<(), CacheCommand> {
        let mut commands = self.commands.lock();
        if commands.len() >= MAILBOX_CAPACITY {
            return Err(command);
        }
        commands.push_back(command);
        Ok(())
    }

    pub(crate) fn pop(&self) -> Option<CacheCommand> {
        self.commands.lock().pop_front()
    }
}

/// Recently deleted IDs of one guild (channels, threads and roles share the
/// snowflake space, so one set covers them all).
#[derive(Debug, Default)]
pub(crate) struct Tombstones {
    order: VecDeque<u64>,
    ids: hashbrown::HashSet<u64>,
}

impl Tombstones {
    pub(crate) fn insert<T>(&mut self, id: Id<T>) {
        if !self.ids.insert(id.get()) {
            return;
        }
        self.order.push_back(id.get());
        if self.order.len() > TOMBSTONES_PER_GUILD
            && let Some(oldest) = self.order.pop_front()
        {
            self.ids.remove(&oldest);
        }
    }

    pub(crate) fn contains<T>(&self, id: Id<T>) -> bool {
        self.ids.contains(&id.get())
    }
}

/// Executes `command` on `cache`, the guild it writes to.
pub(crate) fn execute(
    owner: &Cache,
    cache: &GuildCache,
    command: CacheCommand,
) -> Option<CommandOutcome> {
    match command {
        CacheCommand::FillIfAbsent(entity) => {
            let _added = AddsChannels(owner);
            fill_if_absent(cache, entity);
        }
        CacheCommand::Sweep {
            sweeper, now, ids, ..
        } => {
            let removed = sweeper.remove(owner, cache, now, &ids);
            owner.evictions.add(sweeper.resource(), removed);
        }
        CacheCommand::Refresh(refresh) => {
            let guild_id = refresh.guild.id;
            let _added = AddsChannels(owner);
            if owner.refresh(cache, *refresh) {
                return Some(CommandOutcome::GuildRefilled { guild_id });
            }
        }
        CacheCommand::RemoveGuild {
            guild_id,
            base_version,
        } => {
            // `cache` is the guild's current entry: this runs on its writer,
            // so nothing replaces it before the removal below.
            if cache.version() == base_version {
                let last_known = cache.structure().guild().cloned();
                owner.remove_guild(guild_id);
                return Some(CommandOutcome::GuildRemoved {
                    guild_id,
                    last_known,
                });
            }
        }
    }
    None
}

fn fill_if_absent(cache: &GuildCache, entity: CacheEntity) {
    match entity {
        CacheEntity::Channel(channel) => {
            let id: ChannelId = channel.id;
            if cache.is_tombstoned(id) || cache.structure().channel(id).is_some() {
                return;
            }
            cache.update(|structure| {
                structure
                    .channels
                    .insert(id, CachedChannel::from_channel(&channel));
            });
        }
        CacheEntity::Role { role, .. } => {
            let id: RoleId = role.id;
            if cache.is_tombstoned(id) || cache.structure().role(id).is_some() {
                return;
            }
            cache.update(|structure| {
                structure.roles.insert(id, Arc::new(*role));
            });
        }
        CacheEntity::Thread(thread) => {
            if cache.is_tombstoned(thread.id) {
                return;
            }
            // Its parent must be known and visible: the threads of hidden
            // channels are evicted on purpose.
            let parent_visible = thread.parent_id.is_some_and(|parent| {
                cache
                    .structure()
                    .channel(parent)
                    .is_some_and(|parent| parent.visible().is_some())
            });
            if !parent_visible {
                return;
            }
            let mut threads = cache.threads.write();
            threads
                .threads
                .entry(thread.id)
                .or_insert_with(|| Arc::new(*thread));
        }
    }
}
