//! An in-memory Discord cache with per-resource policies, sweepers and snapshots. It is synchronous and has no runtime dependency.
//!
//! The [`Cache`] is updated from gateway events with [`Cache::apply`] and keeps:
//!
//! - by default: guilds with their state and metadata, roles, channels
//!   (including channels Discord obfuscates because the bot cannot see
//!   them), emojis, stickers, stage instances, scheduled events, active
//!   threads with the bot's own thread memberships, the bot's own member
//!   and voice state, and the application's entitlements and
//!   subscriptions;
//! - as the [`CachePolicy`] asks: other members (as the [`MemberPolicy`]
//!   selects) with their users kept once for all guilds, voice states,
//!   presences, thread member lists, soundboard sounds, auto moderation
//!   rules, integrations, bans, invites and DM channels.
//!
//! Each kind of data is a [`CacheResource`]: turn one on or off with
//! [`CachePolicy::resource`] and tune its sweeper with
//! [`CachePolicy::sweep`].
//!
//! It computes permissions from that data. [`Sweeper`]s remove what no
//! event ever will (archived threads, offline presences, expired invites,
//! ...); [`Cache::sweepers`] lists the ones a policy needs, and
//! [`Cache::stats`] counts what is held per resource. With the `memstats`
//! feature, `CacheStats::bytes_by_resource` estimates the memory of each.
//!
//! Where the full models cost too much, a [`CacheModel`] keeps a slim
//! representation of your own instead, for example only the ID and roles
//! of every member ([`CachePolicy::member_model`]).
//!
//! # Reading and writing
//!
//! Reads never block on writes: a guild's structure is an immutable version
//! behind an atomic pointer, and a reader keeps the version it loaded for as
//! long as it likes. Threads and members are maps behind short locks that
//! are never held across a call into your code. Each guild has **one writer**, the processing task of
//! its shard, which applies events in the order Discord sent them; nothing
//! else writes. A structure write copies what it changes, for example
//! all roles for an event about one of them, which is cheap because those
//! change rarely.
//!
//! # Examples
//!
//! ```
//! use rda_cache::{Cache, GuildCacheState};
//! use rda_model::gateway::{DispatchEvent, EventKind};
//! use rda_model::id::GuildId;
//!
//! let cache = Cache::new();
//! let mut data = br#"{"id":"1","unavailable":true}"#.to_vec();
//! let event = DispatchEvent::from_json(EventKind::GuildCreate, &mut data).unwrap();
//! cache.apply(&event);
//! let guild = cache.guild(GuildId::new(1).unwrap()).unwrap();
//! assert_eq!(guild.state(), GuildCacheState::Unavailable);
//! ```
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod apply;
mod audience;
mod command;
mod dm;
mod entitlement;
mod event;
mod external;
mod guild;
mod lookup;
mod member;
#[cfg(feature = "memstats")]
mod memstats;
mod message;
mod model;
mod policy;
mod preflight;
mod resource;
mod role_choice;
mod shared;
#[cfg(feature = "snapshot")]
pub mod snapshot;
mod subscription;
mod sweep;
mod user;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rda_base::time::Wall;
use rda_model::guild::GuildRole;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::permissions::{ChannelPermissions, MemberView, UnknownReason};
use rda_model::str::Str;

pub use self::audience::SaidIn;
pub use self::command::{
    COMMANDS_PER_RUN, CacheCommand, CacheEntity, CommandOutcome, GuildRefresh, MAILBOX_CAPACITY,
    SubmitError,
};
pub use self::dm::CachedDmChannel;
pub use self::event::{CacheEvent, EventPosition, OldValue};
pub use self::external::{ExternalStore, ExternalStoreError};
pub use self::guild::{
    CachedChannel, GuildCache, GuildCacheState, GuildStructure, ObfuscatedChannel,
};
pub use self::member::{CachedMember, CachedThreadMember};
pub use self::message::{
    CachedAttachment, CachedMessage, CachedPoll, CachedReaction, Lru, MessagePolicy,
    PollAnswerCount,
};
pub use self::model::{CacheModel, ModelSource, ModelStats};
pub use self::policy::{CachePolicy, MemberPolicy};
pub use self::resource::{CacheResource, Sweep};
pub use self::role_choice::RoleBlock;
pub use self::sweep::{CacheStats, Sweeper};

/// A map with many writers. The keys are IDs that Discord assigns, which
/// nobody can choose to collide, so it hashes with the fast, randomly
/// seeded hasher of the other maps instead of the standard library's
/// SipHash.
type ConcurrentMap<K, V> = papaya::HashMap<K, V, hashbrown::DefaultHashBuilder>;

/// The in-memory cache. See the [crate docs](crate).
#[derive(Default)]
pub struct Cache {
    guilds: ConcurrentMap<GuildId, Arc<GuildCache>>,
    /// The bot's user ID from `READY`; 0 until then.
    current_user: AtomicU64,
    /// The shard count from `READY`; 0 until then.
    shard_total: AtomicU64,
    /// The last [`GuildCache::version`] handed out.
    versions: AtomicU64,
    /// How often [`Cache::mark_suspect`] marked a known guild, plus the
    /// calls of [`Cache::mark_for_refetch`].
    suspect_marks: AtomicU64,
    /// One command mailbox per shard.
    mailboxes: ConcurrentMap<u64, Arc<command::Mailbox>>,
    /// Users of cached members, shared by all guilds.
    users: user::Users,
    /// Changes of users that a presence update told before the member
    /// update.
    renames: user::Renames,
    /// Entitlements, shared by all shards.
    entitlements: entitlement::Entitlements,
    /// Subscriptions, shared by all shards.
    subscriptions: subscription::Subscriptions,
    /// DM channels, shared by all shards.
    dm_channels: dm::DmChannels,
    /// Messages, if the policy keeps them.
    messages: Option<message::Messages>,
    /// What the sweepers and the policy's limits removed, per resource.
    evictions: sweep::Evictions,
    policy: CachePolicy,
    /// Where `guild_of_channel` last found a channel; a hint checked on
    /// every use, so a stale entry only costs a scan.
    channel_guilds: ConcurrentMap<rda_model::id::ChannelId, preflight::ChannelHint>,
    /// How often channels or threads were added, counted after each change.
    channels_added: AtomicU64,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("guilds", &self.guilds.len())
            .field("current_user", &self.current_user_id())
            .finish_non_exhaustive()
    }
}

impl Cache {
    /// An empty cache with the default [`CachePolicy`].
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache that keeps what `policy` says.
    pub fn with_policy(policy: CachePolicy) -> Self {
        let evictions = sweep::Evictions::default();
        Self {
            messages: policy
                .messages
                .clone()
                .map(|messages| message::Messages::new(messages, evictions.clone())),
            evictions,
            policy,
            ..Self::default()
        }
    }

    /// What the cache keeps, as given to [`with_policy`](Self::with_policy).
    pub fn policy(&self) -> &CachePolicy {
        &self.policy
    }

    /// User `id`, if a cached member uses it. A user stays cached while at
    /// least one of its memberships is.
    pub fn user(&self, id: UserId) -> Option<Arc<rda_model::user::User>> {
        self.users.pin().get(&id).map(|entry| entry.user())
    }

    /// How many users the cache holds.
    pub fn user_count(&self) -> usize {
        self.users.len()
    }

    /// Guild `id`, if the cache knows it (in any state).
    pub fn guild(&self, id: GuildId) -> Option<Arc<GuildCache>> {
        self.guilds.pin().get(&id).cloned()
    }

    /// How many guilds the cache knows.
    pub fn guild_count(&self) -> usize {
        self.guilds.len()
    }

    /// Marks guild `guild` [`Suspect`](GuildCacheState::Suspect): its data
    /// may be torn, for example because applying an event to it failed.
    /// Permissions in it are `Unknown` until a `GUILD_CREATE` or a
    /// [`CacheCommand::Refresh`] replaces its data. Does nothing for a guild
    /// the cache does not know.
    pub fn mark_suspect(&self, guild: GuildId) {
        if let Some(cache) = self.guilds.pin().get(&guild) {
            cache.set_state(GuildCacheState::Suspect);
            self.suspect_marks.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Marks guild `guild` [`Suspect`](GuildCacheState::Suspect) because the
    /// payload that was to fill it was lost: its `GUILD_CREATE` did not
    /// parse, or was too large to keep. Unlike
    /// [`mark_suspect`](Self::mark_suspect), a guild the cache does not
    /// know yet (one the bot just joined) is added as an empty `Suspect`
    /// entry, so a task that repairs suspect guilds fetches it too.
    ///
    /// `Suspect` rather than `Stale`: a guild that is `Stale` or `Loading`
    /// after a `READY` waits for its `GUILD_CREATE`, which is on its way,
    /// whereas this guild's `GUILD_CREATE` has already come and gone. Its
    /// data is missing or from an earlier session until a
    /// [`CacheCommand::Refresh`] or a later `GUILD_CREATE` replaces it.
    /// Counts in [`suspect_marks`](Self::suspect_marks) either way.
    ///
    /// A refresh restores what REST can return (see
    /// [`CacheCommand::Refresh`]) and leaves the guild
    /// [`Partial`](GuildCacheState::Partial): voice states, presences,
    /// stage instances, scheduled events and members other than the bot
    /// stay as they were, which for a newly added guild means empty.
    pub fn mark_for_refetch(&self, guild: GuildId) {
        let guilds = self.guilds.pin();
        let cache = guilds.get_or_insert_with(guild, || {
            self.new_guild_entry(GuildStructure::empty(guild), GuildCacheState::Suspect)
        });
        cache.set_state(GuildCacheState::Suspect);
        self.suspect_marks.fetch_add(1, Ordering::AcqRel);
    }

    /// How many times [`mark_suspect`](Self::mark_suspect) has marked a
    /// guild the cache knows, plus the calls of
    /// [`mark_for_refetch`](Self::mark_for_refetch). The number only grows.
    ///
    /// For a task that repairs suspect guilds: it reads this cheaply on
    /// every tick and lists the guilds with
    /// [`guilds_in_state`](Self::guilds_in_state) only when the number
    /// moved, instead of scanning every guild each time.
    pub fn suspect_marks(&self) -> u64 {
        self.suspect_marks.load(Ordering::Acquire)
    }

    /// The IDs of the cached guilds that are in `state` right now, in no
    /// particular order. It looks at every cached guild, so call it
    /// sparingly on a cache with many guilds.
    pub fn guilds_in_state(&self, state: GuildCacheState) -> Vec<GuildId> {
        self.guilds
            .pin()
            .iter()
            .filter(|(_, cache)| cache.state() == state)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Queues `command` for the processing task of the shard that owns the
    /// command's guild, which executes it between events (see
    /// [`run_commands`](Self::run_commands)). Commands never write from the
    /// caller's task, so each guild keeps a single writer.
    ///
    /// # Errors
    ///
    /// [`SubmitError::NoSession`] before the first `READY`, and
    /// [`SubmitError::MailboxFull`] when the shard has
    /// [`MAILBOX_CAPACITY`] commands waiting. Both give the command back.
    pub fn submit(&self, command: CacheCommand) -> Result<(), SubmitError> {
        let total = self.shard_total.load(Ordering::Acquire);
        if total == 0 {
            return Err(SubmitError::NoSession(command));
        }
        // discord: developers/events/gateway.mdx, "Sharding"
        let shard = (command.guild_id().get() >> 22) % total;
        let mailboxes = self.mailboxes.pin();
        let mailbox = mailboxes.get_or_insert_with(shard, Arc::default);
        mailbox.push(command).map_err(SubmitError::MailboxFull)
    }

    /// Executes up to [`COMMANDS_PER_RUN`] queued commands of shard `shard`;
    /// returns how many ran.
    ///
    /// Only the shard's processing task calls this, between events: it is
    /// the writer of the shard's guilds. Commands for guilds the cache no
    /// longer knows are dropped.
    ///
    /// What the commands changed is not reported; an event pipeline that
    /// has to tell its consumers (a guild was removed) uses
    /// [`run_commands_with`](Self::run_commands_with).
    pub fn run_commands(&self, shard: u32) -> usize {
        self.run_commands_with(shard, |_| {})
    }

    /// Executes up to [`COMMANDS_PER_RUN`] queued commands of shard
    /// `shard`, as [`run_commands`](Self::run_commands) does, and hands
    /// every change that consumers of the event stream would otherwise
    /// only learn from a gateway event to `outcome`, right after the
    /// command made it: see [`CommandOutcome`]. Returns how many commands
    /// ran.
    ///
    /// A command that changed nothing (a skipped removal, for example)
    /// reports nothing. One that panicked, in a member model or a filter of
    /// the [`CachePolicy`], is given up and reported as
    /// [`CommandOutcome::Panicked`]; the others still run.
    pub fn run_commands_with(&self, shard: u32, mut outcome: impl FnMut(CommandOutcome)) -> usize {
        let Some(mailbox) = self.mailboxes.pin().get(&u64::from(shard)).cloned() else {
            return 0;
        };
        let mut ran = 0;
        while ran < COMMANDS_PER_RUN {
            let Some(command) = mailbox.pop() else {
                break;
            };
            ran += 1;
            let guild_id = command.guild_id();
            let Some(cache) = self.guild(guild_id) else {
                continue;
            };
            // A command writes each part of the guild whole, so one that
            // stops halfway leaves nothing torn: at most a refresh or a
            // sweep that is not finished, which a later one makes up for.
            let execute = AssertUnwindSafe(|| command::execute(self, &cache, command));
            match catch_unwind(execute) {
                Ok(Some(done)) => outcome(done),
                Ok(None) => {}
                Err(_) => outcome(CommandOutcome::Panicked { guild_id }),
            }
        }
        ran
    }

    /// The bot's user ID, once a `READY` was applied.
    pub fn current_user_id(&self) -> Option<UserId> {
        UserId::new(self.current_user.load(Ordering::Acquire))
    }

    /// The name of guild `guild`; `None` when the guild is not cached or its
    /// data has not arrived yet.
    ///
    /// Also right after a guild event: many of them carry only the guild's
    /// ID.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::GuildId;
    ///
    /// fn title(cache: &Cache, guild: GuildId) -> String {
    ///     let name = cache.guild_name(guild);
    ///     format!("Rules of {}", name.as_deref().unwrap_or("this server"))
    /// }
    /// # let guild = GuildId::new(1).unwrap();
    /// # assert_eq!(title(&Cache::new(), guild), "Rules of this server");
    /// ```
    pub fn guild_name(&self, guild: GuildId) -> Option<Str> {
        let structure = self.guild(guild)?.structure();
        Some(structure.guild()?.name.clone())
    }

    /// The bot's own membership in guild `guild`, if cached.
    pub fn current_member(&self, guild: GuildId) -> Option<Arc<CachedMember>> {
        self.guild(guild)?.member(self.current_user_id()?)
    }

    /// The bot's own role in guild `guild`, which Discord manages and
    /// nobody else can have: for example to tell an admin which role to move
    /// up. `None` when the bot has none there, or the guild is not cached.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::GuildId;
    ///
    /// fn hint(cache: &Cache, guild: GuildId) -> Option<String> {
    ///     let role = cache.current_bot_role(guild)?;
    ///     Some(format!("Move {} above the roles I should give.", role.mention()))
    /// }
    /// # let _ = hint;
    /// ```
    pub fn current_bot_role(&self, guild: GuildId) -> Option<Arc<GuildRole>> {
        let bot = self.current_user_id()?;
        self.guild(guild)?.structure().bot_role(bot).cloned()
    }

    /// Member `user` of guild `guild`, if cached: shorthand for
    /// [`guild`](Self::guild)`(guild)?.`[`member`](crate::GuildCache::member)`(user)`.
    ///
    /// Which members are kept is up to
    /// [`CachePolicy::members`]: by default only the bot's own
    /// membership, so this is `None` for everyone else unless the policy
    /// selects them. `None` also means the guild is not cached or the user
    /// is not (or no longer) a member; it never means "not a member" for
    /// sure. Fetch the member over REST when it must be known.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, CachePolicy, MemberPolicy};
    /// use rda_model::gateway::{DispatchEvent, EventKind};
    /// use rda_model::id::{GuildId, UserId};
    ///
    /// let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    /// let mut guild = br#"{"id":"1","unavailable":true}"#.to_vec();
    /// cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut guild).unwrap());
    /// let mut joined = br#"{"guild_id":"1","roles":[],"user":{"id":"2","username":"anna",
    ///     "discriminator":"0","global_name":null,"avatar":null},"nick":null,"avatar":null,
    ///     "premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,
    ///     "deaf":false,"mute":false,"flags":0}"#
    ///     .to_vec();
    /// cache.apply(&DispatchEvent::from_json(EventKind::GuildMemberAdd, &mut joined).unwrap());
    ///
    /// let (guild, user) = (GuildId::new(1).unwrap(), UserId::new(2).unwrap());
    /// assert_eq!(cache.member(guild, user).unwrap().user_id, user);
    /// assert!(cache.member(guild, UserId::new(3).unwrap()).is_none());
    /// ```
    pub fn member(&self, guild: GuildId, user: UserId) -> Option<Arc<CachedMember>> {
        self.guild(guild)?.member(user)
    }

    /// The permissions of `member` in channel or thread `channel` of guild
    /// `guild` at time `now` (which decides whether a timeout is over).
    ///
    /// The answer is `Unknown` rather than a guess when the cache cannot be
    /// sure: the guild is missing or neither [`Ready`](GuildCacheState::Ready)
    /// nor [`Partial`](GuildCacheState::Partial), the channel is obfuscated or missing, or a private thread's
    /// membership is not known (only the bot's own thread memberships are
    /// cached).
    pub fn permissions_in(
        &self,
        guild: GuildId,
        member: &MemberView<'_>,
        channel: ChannelId,
        now: impl Into<Wall>,
    ) -> ChannelPermissions {
        match self.guild(guild) {
            Some(cache) => {
                cache.permissions_in(member, channel, now.into(), self.current_user_id())
            }
            None => ChannelPermissions::Unknown(UnknownReason::GuildNotReady),
        }
    }

    /// The bot's own permissions in channel or thread `channel` of guild
    /// `guild`; `Unknown(MemberMissing)` if the bot's membership is not
    /// cached. See [`permissions_in`](Self::permissions_in).
    pub fn current_permissions_in(
        &self,
        guild: GuildId,
        channel: ChannelId,
        now: impl Into<Wall>,
    ) -> ChannelPermissions {
        let Some(cache) = self
            .guild(guild)
            .filter(|cache| cache.state().has_structure())
        else {
            return ChannelPermissions::Unknown(UnknownReason::GuildNotReady);
        };
        let current_user = self.current_user_id();
        let Some(member) = current_user.and_then(|user| cache.member(user)) else {
            return ChannelPermissions::Unknown(UnknownReason::MemberMissing);
        };
        // The voice channel the bot is in may be visible to it regardless.
        let voice = current_user
            .and_then(|user| cache.voice_state(user))
            .and_then(|state| state.channel_id);
        cache.permissions_in(
            &member.view().in_voice(voice),
            channel,
            now.into(),
            current_user,
        )
    }
}

#[cfg(test)]
mod tests;
