//! A cached guild: its state and its structure (metadata, roles, channels).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use arc_swap::ArcSwap;
use hashbrown::HashMap;
use parking_lot::RwLock;
use rda_base::time::Wall;
use rda_model::automod::AutoModerationRule;
use rda_model::channel::{ChannelType, StageInstance, Thread};
use rda_model::gateway::{GatewayIntegration, InviteCreate, Presence};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildRole, GuildSticker, SoundboardSound};
use rda_model::id::{
    AutoModerationRuleId, ChannelId, EmojiId, GuildId, IntegrationId, RoleId, ScheduledEventId,
    SoundboardSoundId, StageInstanceId, StickerId, UserId,
};
use rda_model::permissions::{
    ChannelPermissions, ChannelView, GuildView, MemberView, Permissions, RoleView, UnknownReason,
    VisibleChannel, permissions_in,
};
use rda_model::scheduled_event::AnyScheduledEvent;
use rda_model::str::Str;
use rda_model::user::User;
use rda_model::voice::VoiceState;

use crate::command::Tombstones;
use crate::event::EventPosition;
use crate::member::{CachedMember, CachedThreadMember};
use crate::shared::SharedMap;

/// How complete and current a cached guild is.
///
/// Only [`Ready`](Self::Ready) data is complete. [`Partial`](Self::Partial)
/// data has the guild's structure (metadata, roles, emojis, stickers,
/// channels), its active threads and the bot's own member, which is all
/// that permission checks need, but not the rest of what a `GUILD_CREATE`
/// carries. In every other state, permission checks against the cache
/// treat the guild as unknown. [`has_structure`](Self::has_structure)
/// tells the two groups apart.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GuildCacheState {
    /// Listed in `READY`; its `GUILD_CREATE` has not arrived yet.
    Loading,
    /// Complete and current.
    Ready,
    /// From an earlier session: a new `READY` listed it, and its new
    /// `GUILD_CREATE` (which replaces it) has not arrived yet.
    Stale,
    /// Something may have left the data torn (a failed cache update), or
    /// the `GUILD_CREATE` that was to fill it was lost (it did not parse,
    /// or was too large to receive); it is refreshed.
    Suspect,
    /// Discord cannot send the guild right now (an outage).
    Unavailable,
    /// Restored from a REST copy ([`CacheCommand::Refresh`]) instead of
    /// a `GUILD_CREATE`, usually because its `GUILD_CREATE` did not parse
    /// or was too large to receive.
    ///
    /// **Present and current** (gateway events keep it so, as for a
    /// `Ready` guild): the guild's metadata, roles, emojis, stickers and
    /// channels (including the obfuscated ones the cache already had),
    /// its active threads and the threads the bot is in, the bot's own
    /// member and, when the refresh fetched it (as
    /// `rda::helpers::refresh_guild` does), the bot's own voice state.
    /// Permission checks
    /// ([`Cache::permissions_in`](crate::Cache::permissions_in), the
    /// preflight checks) answer for a `Partial` guild as for a `Ready`
    /// one.
    ///
    /// **Unknown:** other members, other users' voice states, presences, stage
    /// instances and scheduled events. REST has no bulk endpoint for
    /// voice states or presences, and listing members needs the
    /// privileged `GUILD_MEMBERS` intent and a request per thousand
    /// members, so a refresh fetches none of them. What the cache has of
    /// them is only what gateway events brought since (a member who joined
    /// or changed, a voice state that changed), or what it kept from
    /// before the guild was refreshed; a missing entry says nothing about
    /// the guild. Member chunks requested over the gateway (opcode 8)
    /// fill members and presences in as for any guild, but do not change
    /// the state.
    ///
    /// **Becoming `Ready`:** the guild's next `GUILD_CREATE` that parses
    /// and fits the shard's message limit (on a new session, or when the
    /// bot rejoins) replaces the data whole and makes it `Ready`. The
    /// client does not fetch a `Partial` guild again by itself: its
    /// structure is kept current by events, and fetching more cannot
    /// fill what is unknown.
    ///
    /// [`CacheCommand::Refresh`]: crate::CacheCommand::Refresh
    Partial,
}

impl GuildCacheState {
    /// Whether the guild's structure (metadata, roles, emojis, stickers,
    /// channels), its active threads and the bot's own member are
    /// complete and current: `true` for [`Ready`](Self::Ready) and
    /// [`Partial`](Self::Partial), `false` in every other state.
    ///
    /// This is what permission checks need. Code that also needs the
    /// guild's members, voice states, presences, stage instances or
    /// scheduled events to be complete checks for `Ready` instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildCacheState;
    ///
    /// assert!(GuildCacheState::Ready.has_structure());
    /// assert!(GuildCacheState::Partial.has_structure());
    /// assert!(!GuildCacheState::Suspect.has_structure());
    /// ```
    pub const fn has_structure(self) -> bool {
        matches!(self, Self::Ready | Self::Partial)
    }

    /// How many states there are: one past the largest
    /// [`to_u8`](Self::to_u8).
    pub(crate) const COUNT: usize = 6;

    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            Self::Loading => 0,
            Self::Ready => 1,
            Self::Stale => 2,
            Self::Suspect => 3,
            Self::Unavailable => 4,
            Self::Partial => 5,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Loading,
            1 => Self::Ready,
            2 => Self::Stale,
            3 => Self::Suspect,
            5 => Self::Partial,
            _ => Self::Unavailable,
        }
    }
}

/// A channel the bot cannot see: Discord sends only these fields for real
/// and obfuscates the rest, so the rest is not kept.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObfuscatedChannel {
    /// The channel's ID.
    pub id: ChannelId,
    /// The channel type.
    pub kind: ChannelType,
    /// The sorting position.
    pub position: i64,
    /// The parent category.
    pub parent_id: Option<ChannelId>,
}

/// A cached guild channel.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CachedChannel {
    /// A channel the bot can see, with all its data.
    Visible(Arc<GuildChannel>),
    /// A channel the bot cannot see. Its permissions in the cache are
    /// always unknown.
    Obfuscated(ObfuscatedChannel),
}

impl CachedChannel {
    /// Caches `channel`, keeping only the reliable fields if Discord
    /// obfuscated it.
    pub(crate) fn from_channel(channel: &GuildChannel) -> Self {
        if channel.is_obfuscated() {
            Self::Obfuscated(ObfuscatedChannel {
                id: channel.id,
                kind: channel.kind,
                position: channel.position,
                parent_id: channel.parent_id,
            })
        } else {
            Self::Visible(Arc::new(channel.clone()))
        }
    }

    /// The channel's ID.
    pub fn id(&self) -> ChannelId {
        match self {
            Self::Visible(channel) => channel.id,
            Self::Obfuscated(channel) => channel.id,
        }
    }

    /// The channel's mention, `<#id>`: a link to the channel. It works
    /// for an [obfuscated](Self::Obfuscated) channel too, though users
    /// who cannot see the channel cannot open it.
    pub fn mention(&self) -> rda_model::format::Mention {
        self.id().mention()
    }

    /// The channel type.
    pub fn kind(&self) -> ChannelType {
        match self {
            Self::Visible(channel) => channel.kind,
            Self::Obfuscated(channel) => channel.kind,
        }
    }

    /// The sorting position (reliable even for obfuscated channels).
    pub fn position(&self) -> i64 {
        match self {
            Self::Visible(channel) => channel.position,
            Self::Obfuscated(channel) => channel.position,
        }
    }

    /// The parent category (reliable even for obfuscated channels).
    pub fn parent_id(&self) -> Option<ChannelId> {
        match self {
            Self::Visible(channel) => channel.parent_id,
            Self::Obfuscated(channel) => channel.parent_id,
        }
    }

    /// The channel's data, if the bot can see it.
    pub fn visible(&self) -> Option<&Arc<GuildChannel>> {
        match self {
            Self::Visible(channel) => Some(channel),
            Self::Obfuscated(_) => None,
        }
    }
}

/// The rarely changing part of a cached guild, as one consistent version:
/// metadata, roles, channels, emojis, stickers, stage instances, scheduled
/// events and, if the [`CachePolicy`](crate::CachePolicy) asks for them,
/// soundboard sounds, auto moderation rules and integrations.
///
/// A [`GuildCache`] swaps in a new version on every change, so a structure a
/// reader holds never changes under it, and a permission computed from it
/// reads roles and overwrites from the same moment.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GuildStructure {
    /// The guild's ID.
    pub id: GuildId,
    pub(crate) guild: Option<Arc<Guild>>,
    pub(crate) roles: SharedMap<RoleId, Arc<GuildRole>>,
    pub(crate) channels: SharedMap<ChannelId, CachedChannel>,
    pub(crate) emojis: SharedMap<EmojiId, Arc<Emoji>>,
    pub(crate) stickers: SharedMap<StickerId, Arc<GuildSticker>>,
    pub(crate) stage_instances: HashMap<StageInstanceId, Arc<StageInstance>>,
    pub(crate) scheduled_events: HashMap<ScheduledEventId, Arc<AnyScheduledEvent>>,
    pub(crate) soundboard_sounds: HashMap<SoundboardSoundId, Arc<SoundboardSound>>,
    pub(crate) automod_rules: HashMap<AutoModerationRuleId, Arc<AutoModerationRule>>,
    pub(crate) integrations: HashMap<IntegrationId, Arc<GatewayIntegration>>,
}

impl GuildStructure {
    /// An empty structure, for a guild whose data has not arrived.
    pub(crate) fn empty(id: GuildId) -> Self {
        Self {
            id,
            guild: None,
            roles: SharedMap::default(),
            channels: SharedMap::default(),
            emojis: SharedMap::default(),
            stickers: SharedMap::default(),
            stage_instances: HashMap::new(),
            scheduled_events: HashMap::new(),
            soundboard_sounds: HashMap::new(),
            automod_rules: HashMap::new(),
            integrations: HashMap::new(),
        }
    }

    /// Takes the metadata of `guild`, moving its roles, emojis and stickers
    /// into their own maps. Stickers are optional in a guild object: without
    /// them (`None`), the cached ones stay.
    pub(crate) fn set_guild(&mut self, mut guild: Guild) {
        self.roles = std::mem::take(&mut guild.roles)
            .into_iter()
            .map(|role| (role.id, Arc::new(role)))
            .collect();
        self.emojis = std::mem::take(&mut guild.emojis)
            .into_iter()
            .map(|emoji| (emoji.id, Arc::new(emoji)))
            .collect();
        if let Some(stickers) = guild.stickers.take() {
            self.stickers = stickers
                .into_iter()
                .map(|sticker| (sticker.id, Arc::new(sticker)))
                .collect();
        }
        self.guild = Some(Arc::new(guild));
    }

    /// The guild's metadata (name, icon, features, settings, ...), once its
    /// data arrived. Its `roles` and `emojis` lists are empty and its
    /// `stickers` are `None`: those live in their own maps ([`role`](Self::role),
    /// [`emoji`](Self::emoji), [`sticker`](Self::sticker)).
    /// [`to_guild`](Self::to_guild) gives the guild with them filled in.
    pub fn guild(&self) -> Option<&Arc<Guild>> {
        self.guild.as_ref()
    }

    /// The guild as one [`Guild`] object, as Discord sends it: the
    /// metadata of [`guild`](Self::guild) with its `roles`, `emojis` and
    /// `stickers` filled in from their maps, so it matches a guild fetched
    /// over REST. `None` until the guild's data arrived.
    ///
    /// This clones every role, emoji and sticker; to look one up, use
    /// [`role`](Self::role), [`emoji`](Self::emoji) or
    /// [`sticker`](Self::sticker) instead. Roles are sorted by position
    /// (lowest first, then by ID), emojis and stickers by ID.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    ///
    /// fn role_count(guild: &GuildStructure) -> usize {
    ///     guild.to_guild().map_or(0, |guild| guild.roles.len())
    /// }
    /// # let _ = role_count;
    /// ```
    pub fn to_guild(&self) -> Option<Guild> {
        let mut guild = Guild::clone(self.guild.as_ref()?);
        let mut roles: Vec<GuildRole> = self
            .roles
            .values()
            .map(|role| GuildRole::clone(role))
            .collect();
        roles.sort_by_key(|role| (role.position, role.id));
        let mut emojis: Vec<Emoji> = self
            .emojis
            .values()
            .map(|emoji| Emoji::clone(emoji))
            .collect();
        emojis.sort_by_key(|emoji| emoji.id);
        let mut stickers: Vec<GuildSticker> = self
            .stickers
            .values()
            .map(|sticker| GuildSticker::clone(sticker))
            .collect();
        stickers.sort_by_key(|sticker| sticker.id);
        guild.roles = roles;
        guild.emojis = emojis;
        guild.stickers = Some(stickers);
        Some(guild)
    }

    /// The guild's name; empty until its data arrived.
    pub fn name(&self) -> &str {
        self.guild.as_ref().map_or("", |guild| &guild.name)
    }

    /// The guild owner's user ID; `None` until the guild's data arrived.
    pub fn owner_id(&self) -> Option<UserId> {
        self.guild.as_ref().map(|guild| guild.owner_id)
    }

    /// Custom emoji `id` of the guild, if it has it.
    pub fn emoji(&self, id: EmojiId) -> Option<&Arc<Emoji>> {
        self.emojis.get(&id)
    }

    /// The guild's custom emojis, in no particular order.
    pub fn emojis(&self) -> impl Iterator<Item = &Arc<Emoji>> {
        self.emojis.values()
    }

    /// Sticker `id` of the guild, if it has it.
    pub fn sticker(&self, id: StickerId) -> Option<&Arc<GuildSticker>> {
        self.stickers.get(&id)
    }

    /// The guild's stickers, in no particular order.
    pub fn stickers(&self) -> impl Iterator<Item = &Arc<GuildSticker>> {
        self.stickers.values()
    }

    /// Live stage instance `id`, if the guild has it.
    pub fn stage_instance(&self, id: StageInstanceId) -> Option<&Arc<StageInstance>> {
        self.stage_instances.get(&id)
    }

    /// The guild's live stage instances, in no particular order.
    pub fn stage_instances(&self) -> impl Iterator<Item = &Arc<StageInstance>> {
        self.stage_instances.values()
    }

    /// Scheduled event `id`, if the guild has it. Events of a kind this
    /// version of RDA does not know are not cached.
    pub fn scheduled_event(&self, id: ScheduledEventId) -> Option<&Arc<AnyScheduledEvent>> {
        self.scheduled_events.get(&id)
    }

    /// The guild's scheduled events, in no particular order.
    pub fn scheduled_events(&self) -> impl Iterator<Item = &Arc<AnyScheduledEvent>> {
        self.scheduled_events.values()
    }

    /// Soundboard sound `id` of the guild, if cached. Soundboard sounds are
    /// cached only with
    /// [`CachePolicy::soundboard_sounds`](crate::CachePolicy::soundboard_sounds)
    /// on; otherwise this is always `None`.
    pub fn soundboard_sound(&self, id: SoundboardSoundId) -> Option<&Arc<SoundboardSound>> {
        self.soundboard_sounds.get(&id)
    }

    /// The guild's cached soundboard sounds, in no particular order (none
    /// unless [`CachePolicy::soundboard_sounds`](crate::CachePolicy::soundboard_sounds)
    /// is on).
    pub fn soundboard_sounds(&self) -> impl Iterator<Item = &Arc<SoundboardSound>> {
        self.soundboard_sounds.values()
    }

    /// Auto moderation rule `id` of the guild, if cached.
    ///
    /// Rules are cached only with
    /// [`CachePolicy::automod_rules`](crate::CachePolicy::automod_rules)
    /// on, and only from their create and update events: `GUILD_CREATE`
    /// does not list them, so a rule that has not changed since the bot
    /// connected is not here. List them over REST for a complete answer.
    /// Rules with a trigger type this version of RDA does not know are not
    /// cached.
    pub fn automod_rule(&self, id: AutoModerationRuleId) -> Option<&Arc<AutoModerationRule>> {
        self.automod_rules.get(&id)
    }

    /// The guild's cached auto moderation rules, in no particular order.
    /// See [`automod_rule`](Self::automod_rule) for which ones are here.
    pub fn automod_rules(&self) -> impl Iterator<Item = &Arc<AutoModerationRule>> {
        self.automod_rules.values()
    }

    /// Integration `id` of the guild, if cached.
    ///
    /// Integrations are cached only with
    /// [`CachePolicy::integrations`](crate::CachePolicy::integrations) on,
    /// and only from `INTEGRATION_CREATE` and `INTEGRATION_UPDATE`:
    /// `GUILD_CREATE` does not list them, so an integration that has not
    /// changed since the bot connected is not here. Integrations of a type
    /// this version of RDA does not know are not cached.
    pub fn integration(&self, id: IntegrationId) -> Option<&Arc<GatewayIntegration>> {
        self.integrations.get(&id)
    }

    /// The guild's cached integrations, in no particular order. See
    /// [`integration`](Self::integration) for which ones are here.
    pub fn integrations(&self) -> impl Iterator<Item = &Arc<GatewayIntegration>> {
        self.integrations.values()
    }

    /// Role `id`, if the guild has it.
    pub fn role(&self, id: RoleId) -> Option<&Arc<GuildRole>> {
        self.roles.get(&id)
    }

    /// The guild's roles, in no particular order.
    pub fn roles(&self) -> impl Iterator<Item = &Arc<GuildRole>> {
        self.roles.values()
    }

    /// The guild's `@everyone` role, once the guild's data arrived. Every
    /// member has it without it being listed in their roles.
    pub fn everyone_role(&self) -> Option<&Arc<GuildRole>> {
        self.roles.get(&self.id.everyone_role())
    }

    /// The first role named exactly `name` (case-sensitive), if the guild
    /// has one. Role names are not unique; when several roles share the
    /// name, the highest of them is returned (see
    /// [`highest_role`](Self::highest_role) for the order).
    ///
    /// Prefer role IDs in configuration: an admin can rename a role at any
    /// time. A name lookup suits setup commands and messages that show a
    /// role by name.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    ///
    /// fn muted_role(guild: &GuildStructure) -> Option<rda_model::id::RoleId> {
    ///     guild.role_named("Muted").map(|role| role.id)
    /// }
    /// # let _ = muted_role;
    /// ```
    pub fn role_named(&self, name: &str) -> Option<&Arc<GuildRole>> {
        self.roles
            .values()
            .filter(|role| role.name.as_ref() == name)
            .max_by_key(|role| self.rank(role))
    }

    /// The role that belongs to bot `bot`, which Discord manages; `None` for
    /// a bot without one. For the bot's own, see
    /// [`Cache::current_bot_role`](crate::Cache::current_bot_role).
    ///
    /// This looks at every role of the guild.
    // discord: developers/topics/permissions.mdx, "Role Tags Structure".
    pub fn bot_role(&self, bot: UserId) -> Option<&Arc<GuildRole>> {
        self.roles.values().find(|role| role.bot_id() == Some(bot))
    }

    /// The role Discord gives to the members who boost the guild; `None`
    /// when the guild has none.
    ///
    /// This looks at every role of the guild.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{CachedMember, GuildStructure};
    ///
    /// fn boosts(guild: &GuildStructure, member: &CachedMember) -> bool {
    ///     guild
    ///         .booster_role()
    ///         .is_some_and(|role| member.roles.contains(&role.id))
    /// }
    /// # let _ = boosts;
    /// ```
    pub fn booster_role(&self) -> Option<&Arc<GuildRole>> {
        self.roles.values().find(|role| role.is_booster_role())
    }

    /// The highest of a member's `roles`, as Discord orders roles for the
    /// role hierarchy: by position, the greatest first; among roles with
    /// the same position, the one with the lower ID ranks higher. The
    /// `@everyone` role, which every member has, counts too, so a member
    /// without roles gets `@everyone`.
    ///
    /// IDs the cache does not know (usually roles deleted since the member
    /// was cached) are skipped. `None` only when none of the roles, and not
    /// `@everyone` either, is cached: before the guild's data arrived.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::id::RoleId;
    ///
    /// /// The name of the role Discord shows a member under.
    /// fn top_role_name<'g>(guild: &'g GuildStructure, roles: &[RoleId]) -> &'g str {
    ///     guild.highest_role(roles).map_or("", |role| role.name.as_ref())
    /// }
    /// # let _ = top_role_name;
    /// ```
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy" (the
    // highest role has the greatest position, @everyone starts at 0) and
    // "Role Object" (roles with the same position are sorted by ID; the
    // lower ID ranks higher, as the clients order them).
    pub fn highest_role(&self, roles: &[RoleId]) -> Option<&Arc<GuildRole>> {
        roles
            .iter()
            .filter_map(|id| self.roles.get(id))
            .chain(self.everyone_role())
            .max_by_key(|role| self.rank(role))
    }

    /// Whether a member with `roles` outranks a member with `other_roles`:
    /// their highest role (see [`highest_role`](Self::highest_role)) is
    /// strictly above the other's. Members whose highest roles are the
    /// same do not outrank each other.
    ///
    /// This compares roles only; the guild owner outranks everyone
    /// whatever their roles, which
    /// [`member_outranks`](Self::member_outranks) takes into account. Role
    /// IDs the cache does not know are skipped, so an empty or unknown
    /// list ranks as `@everyone`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::id::RoleId;
    ///
    /// fn may_manage(guild: &GuildStructure, moderator: &[RoleId], target: &[RoleId]) -> bool {
    ///     guild.outranks(moderator, target)
    /// }
    /// # let _ = may_manage;
    /// ```
    pub fn outranks(&self, roles: &[RoleId], other_roles: &[RoleId]) -> bool {
        self.top_rank(roles) > self.top_rank(other_roles)
    }

    /// Whether member `user` with `roles` outranks member `other` with
    /// `other_roles`, as Discord's role hierarchy decides moderation: the
    /// guild owner outranks everyone and is outranked by nobody; for
    /// everyone else, the highest role decides (see
    /// [`outranks`](Self::outranks)). Nobody outranks themselves.
    ///
    /// The owner is known once the guild's data arrived; before that,
    /// roles alone decide.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::id::{RoleId, UserId};
    ///
    /// /// Whether `moderator` may kick `target`, by the role hierarchy.
    /// fn may_kick(
    ///     guild: &GuildStructure,
    ///     moderator: (UserId, &[RoleId]),
    ///     target: (UserId, &[RoleId]),
    /// ) -> bool {
    ///     guild.member_outranks(moderator.0, moderator.1, target.0, target.1)
    /// }
    /// # let _ = may_kick;
    /// ```
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy";
    // developers/resources/guild.mdx, "Guild Object" (`owner_id`).
    pub fn member_outranks(
        &self,
        user: UserId,
        roles: &[RoleId],
        other: UserId,
        other_roles: &[RoleId],
    ) -> bool {
        if user == other {
            return false;
        }
        match self.owner_id() {
            Some(owner) if owner == other => false,
            Some(owner) if owner == user => true,
            _ => self.outranks(roles, other_roles),
        }
    }

    /// The hierarchy rank of `role`: any role above `@everyone`, then the
    /// greater position, then the lower ID.
    pub(crate) fn rank(&self, role: &GuildRole) -> (bool, i64, std::cmp::Reverse<RoleId>) {
        (
            !role.is_everyone(self.id),
            role.position,
            std::cmp::Reverse(role.id),
        )
    }

    /// The rank of the highest of `roles` and `@everyone`; `@everyone` at
    /// position 0 when not even it is cached.
    fn top_rank(&self, roles: &[RoleId]) -> (bool, i64, std::cmp::Reverse<RoleId>) {
        self.highest_role(roles).map_or(
            (false, 0, std::cmp::Reverse(self.id.everyone_role())),
            |role| self.rank(role),
        )
    }

    /// Channel `id` (visible or obfuscated), if the guild has it. Threads are
    /// not channels here.
    ///
    /// A channel is as its last channel event described it, with the
    /// `last_pin_timestamp` of the last `CHANNEL_PINS_UPDATE`. Discord sends
    /// no channel event for a message, so `last_message_id` is older than the
    /// channel's newest message: note the time of each message event
    /// yourself, or fetch the channel, to find out whether it is quiet.
    // discord: developers/events/gateway-events.mdx, "Channel Update"
    // ("This is not sent when the field `last_message_id` is altered").
    pub fn channel(&self, id: ChannelId) -> Option<&CachedChannel> {
        self.channels.get(&id)
    }

    /// Whether channel `id` has exactly the permission overwrites of its
    /// category, which the client shows as "synced". `None` when that cannot
    /// be told: the channel is not in the guild or in no category, or the
    /// bot cannot see one of the two. Threads are not channels here.
    ///
    /// The helper `sync_overwrites` of the `rda` crate makes it so.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    ///
    /// fn out_of_sync(guild: &GuildStructure) -> usize {
    ///     let channels = guild.channels();
    ///     channels.filter(|channel| guild.is_in_sync(channel.id()) == Some(false)).count()
    /// }
    /// # let _ = out_of_sync;
    /// ```
    pub fn is_in_sync(&self, id: ChannelId) -> Option<bool> {
        let channel = self.channel(id)?;
        let category = self.channel(channel.parent_id()?)?;
        Some(channel.visible()?.has_same_overwrites(category.visible()?))
    }

    /// The channels of the category `category`, or those outside every
    /// category for `None`, in the order the client shows them: text-like
    /// channels before voice and stage channels, each by position. The
    /// categories themselves are among those outside, after the others.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::id::ChannelId;
    ///
    /// fn names(guild: &GuildStructure, category: ChannelId) -> Vec<&str> {
    ///     let channels = guild.channels_in(Some(category));
    ///     let visible = channels.iter().filter_map(|channel| channel.visible());
    ///     visible.map(|channel| channel.name.as_str()).collect()
    /// }
    /// # let _ = names;
    /// ```
    pub fn channels_in(&self, category: Option<ChannelId>) -> Vec<&CachedChannel> {
        // The client groups channels by what they are before it looks at
        // the position; equal positions are ordered by ID.
        let group = |channel: &CachedChannel| match channel.kind() {
            ChannelType::GuildCategory => 2,
            ChannelType::GuildVoice | ChannelType::GuildStageVoice => 1,
            _ => 0,
        };
        let mut channels: Vec<_> = self
            .channels
            .values()
            .filter(|channel| channel.parent_id() == category)
            .collect();
        channels.sort_by_key(|channel| (group(channel), channel.position(), channel.id()));
        channels
    }

    /// The guild's channels, in no particular order;
    /// [`channels_in`](Self::channels_in) gives those of a category in order.
    pub fn channels(&self) -> impl Iterator<Item = &CachedChannel> {
        self.channels.values()
    }
}

/// Channels only: threads live outside the structure, so through this view
/// a thread is not known. [`Cache::permissions_in`](crate::Cache::permissions_in)
/// covers threads too.
impl GuildView for GuildStructure {
    fn id(&self) -> GuildId {
        self.id
    }

    fn owner_id(&self) -> Option<UserId> {
        GuildStructure::owner_id(self)
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.roles.get(&role).map(|role| role.permissions)
    }

    fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
        let role = self.roles.get(&role)?;
        Some(RoleView::new(role.id, role.position, &role.name))
    }

    /// Roles come complete with the guild's data and follow their events.
    fn has_all_roles(&self) -> bool {
        self.guild.is_some()
    }

    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        Some(match self.channels.get(&channel)? {
            CachedChannel::Visible(channel) => ChannelView::Visible(VisibleChannel::new(
                channel.kind,
                channel.permission_overwrites.as_deref().unwrap_or_default(),
            )),
            CachedChannel::Obfuscated(_) => ChannelView::Obfuscated,
        })
    }
}

/// A guild's active threads and the ones the bot joined.
#[derive(Debug, Default)]
pub(crate) struct Threads {
    pub(crate) threads: HashMap<ChannelId, Arc<Thread>>,
    /// Threads the bot is a member of. Kept apart from the thread objects
    /// because `THREAD_UPDATE` does not say whether the bot joined.
    pub(crate) joined: hashbrown::HashSet<ChannelId>,
    /// The members of each thread, if the policy keeps them.
    pub(crate) members: HashMap<ChannelId, ThreadMembers>,
}

/// The members of one thread, by user.
pub(crate) type ThreadMembers = HashMap<UserId, CachedThreadMember>;

impl Threads {
    pub(crate) fn remove(&mut self, id: ChannelId) {
        self.threads.remove(&id);
        self.joined.remove(&id);
        self.members.remove(&id);
    }

    /// Removes the threads of parent channel `parent`, returning their IDs.
    pub(crate) fn remove_children(&mut self, parent: ChannelId) -> Vec<ChannelId> {
        let children: Vec<ChannelId> = self
            .threads
            .values()
            .filter(|thread| thread.parent_id == Some(parent))
            .map(|thread| thread.id)
            .collect();
        for &id in &children {
            self.remove(id);
        }
        children
    }
}

/// What the permission computation needs of one thread, copied out of the
/// thread map so no lock is held while computing.
#[derive(Copy, Clone, Debug)]
struct ThreadInfo {
    id: ChannelId,
    kind: ChannelType,
    parent_id: Option<ChannelId>,
    locked: bool,
    joined: bool,
}

/// A guild structure plus at most one thread, as one [`GuildView`].
pub(crate) struct PermissionView<'a> {
    structure: &'a GuildStructure,
    thread: Option<ThreadInfo>,
    current_user: Option<UserId>,
    guild: &'a GuildCache,
}

impl GuildView for PermissionView<'_> {
    fn id(&self) -> GuildId {
        self.structure.id
    }

    fn owner_id(&self) -> Option<UserId> {
        self.structure.owner_id()
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.structure.role_permissions(role)
    }

    fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
        GuildView::role(self.structure, role)
    }

    fn has_all_roles(&self) -> bool {
        self.structure.has_all_roles()
    }

    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        match self.thread {
            Some(thread) if thread.id == channel => {
                // Threads have no overwrites of their own; the computation
                // takes the parent's.
                let mut view = VisibleChannel::new(thread.kind, &[]).locked(thread.locked);
                if let Some(parent) = thread.parent_id {
                    view = view.thread_of(parent);
                }
                Some(ChannelView::Visible(view))
            }
            _ => GuildView::channel(self.structure, channel),
        }
    }

    fn is_thread_member(&self, thread: ChannelId, user: UserId) -> Option<bool> {
        let info = self.thread.filter(|info| info.id == thread)?;
        if self.current_user == Some(user) {
            return Some(info.joined);
        }
        // The list of the others is only kept when the policy says so, and
        // may lack some of them.
        self.guild.thread_member(thread, user).map(|_| true)
    }
}

/// One cached guild. See [`Cache::guild`](crate::Cache::guild).
#[derive(Debug)]
pub struct GuildCache {
    id: GuildId,
    state: AtomicU8,
    structure: ArcSwap<GuildStructure>,
    applied: parking_lot::Mutex<Option<EventPosition>>,
    /// See [`version`](Self::version).
    version: AtomicU64,
    /// See [`member_count`](Self::member_count); `u64::MAX` when not known.
    member_count: AtomicU64,
    tombstones: parking_lot::Mutex<Tombstones>,
    pub(crate) threads: RwLock<Threads>,
    pub(crate) members: RwLock<HashMap<UserId, Arc<CachedMember>>>,
    /// Voice states of members in a voice channel.
    pub(crate) voice_states: RwLock<HashMap<UserId, Arc<VoiceState>>>,
    /// Presences of members, if the policy keeps them.
    pub(crate) presences: RwLock<HashMap<UserId, Arc<Presence>>>,
    /// Banned users, if the policy keeps bans.
    pub(crate) bans: RwLock<HashMap<UserId, Arc<User>>>,
    /// Invites by code, if the policy keeps them.
    pub(crate) invites: RwLock<HashMap<Str, Arc<InviteCreate>>>,
    /// Custom member models, one map per registered model; empty until
    /// the first model is stored.
    pub(crate) models: RwLock<Vec<crate::model::ModelMap>>,
}

impl GuildCache {
    pub(crate) fn new(structure: GuildStructure, state: GuildCacheState) -> Self {
        Self {
            id: structure.id,
            state: AtomicU8::new(state.to_u8()),
            structure: ArcSwap::from_pointee(structure),
            applied: parking_lot::Mutex::new(None),
            version: AtomicU64::new(0),
            member_count: AtomicU64::new(u64::MAX),
            tombstones: parking_lot::Mutex::default(),
            threads: RwLock::default(),
            members: RwLock::default(),
            voice_states: RwLock::default(),
            presences: RwLock::default(),
            bans: RwLock::default(),
            invites: RwLock::default(),
            models: RwLock::default(),
        }
    }

    /// The guild's ID.
    pub fn id(&self) -> GuildId {
        self.id
    }

    /// How complete and current the guild's data is.
    pub fn state(&self) -> GuildCacheState {
        GuildCacheState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// How many members the guild has, without a request; `None` when Discord
    /// has not said yet.
    ///
    /// Discord gives the number with the guild. Members who join and leave
    /// change it with the privileged `GUILD_MEMBERS` intent only: without it,
    /// the number stays as it was when the bot connected. Discord may send a
    /// join again for someone who is a member already; it is not counted if
    /// the cache has that member, so with a policy that keeps few members the
    /// number can grow a little too high until the next session.
    ///
    /// It is also `None` after a session was resumed from a snapshot that RDA
    /// 0.1.0 or 0.1.1 saved, which has no number, until the shard starts a
    /// new session.
    /// [`members`](Self::members) has only the members the policy keeps.
    pub fn member_count(&self) -> Option<u64> {
        Some(self.member_count.load(Ordering::Acquire)).filter(|count| *count != u64::MAX)
    }

    pub(crate) fn set_member_count(&self, count: Option<u64>) {
        self.member_count
            .store(count.unwrap_or(u64::MAX), Ordering::Release);
    }

    /// Someone joined (`true`) or left. Only the guild's single writer calls
    /// this.
    pub(crate) fn count_member(&self, joined: bool) {
        if let Some(count) = self.member_count() {
            self.set_member_count(Some(if joined {
                count.saturating_add(1)
            } else {
                count.saturating_sub(1)
            }));
        }
    }

    /// The current version of the guild's structure. Holding it never
    /// blocks the cache; it just stays the version it was.
    pub fn structure(&self) -> Arc<GuildStructure> {
        self.structure.load_full()
    }

    // The common reads of the structure, one step shorter. Each looks at the
    // version of the moment; what belongs together is read from one
    // `structure()`.

    /// The guild's own data, such as its name, icon and settings; `None` until
    /// it arrived. Its roles, emojis and stickers are kept apart: see
    /// [`roles`](Self::roles) and [`GuildStructure::to_guild`].
    ///
    /// Several reads that must fit together take one
    /// [`structure`](Self::structure) instead, as an update may come between two
    /// calls.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::{ChannelId, GuildId};
    ///
    /// fn system_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> {
    ///     cache.guild(guild)?.guild()?.system_channel_id
    /// }
    /// # let _ = system_channel;
    /// ```
    pub fn guild(&self) -> Option<Arc<Guild>> {
        self.structure.load().guild().cloned()
    }

    /// The guild's name; empty until its data arrived.
    pub fn name(&self) -> Str {
        self.structure.load().name().into()
    }

    /// The user ID of the guild's owner; `None` until the guild's data arrived.
    pub fn owner_id(&self) -> Option<UserId> {
        self.structure.load().owner_id()
    }

    /// The role `id`, if the guild has it.
    pub fn role(&self, id: RoleId) -> Option<Arc<GuildRole>> {
        self.structure.load().role(id).cloned()
    }

    /// The role named exactly `name`; see [`GuildStructure::role_named`].
    pub fn role_named(&self, name: &str) -> Option<Arc<GuildRole>> {
        self.structure.load().role_named(name).cloned()
    }

    /// Every role of the guild, in no particular order.
    pub fn roles(&self) -> Vec<Arc<GuildRole>> {
        self.structure.load().roles().cloned().collect()
    }

    /// The channel `id`, if the guild has it; [`thread`](Self::thread) finds
    /// threads.
    pub fn channel(&self, id: ChannelId) -> Option<CachedChannel> {
        self.structure.load().channel(id).cloned()
    }

    /// The channel named exactly `name`; see [`GuildStructure::channel_named`].
    pub fn channel_named(&self, name: &str) -> Option<CachedChannel> {
        self.structure.load().channel_named(name).cloned()
    }

    /// Every channel of the guild, without its threads, in no particular order.
    pub fn channels(&self) -> Vec<CachedChannel> {
        self.structure.load().channels().cloned().collect()
    }

    /// The custom emoji `id`, if the guild has it.
    pub fn emoji(&self, id: EmojiId) -> Option<Arc<Emoji>> {
        self.structure.load().emoji(id).cloned()
    }

    /// The custom emoji named exactly `name`; see
    /// [`GuildStructure::emoji_named`].
    pub fn emoji_named(&self, name: &str) -> Option<Arc<Emoji>> {
        self.structure.load().emoji_named(name).cloned()
    }

    /// The position of the last event applied to this guild with
    /// [`Cache::apply_at`](crate::Cache::apply_at), if any.
    pub fn applied(&self) -> Option<EventPosition> {
        *self.applied.lock()
    }

    /// The guild's change version: a number that grows whenever an event
    /// changes the data a [`CacheCommand::Refresh`](crate::CacheCommand::Refresh)
    /// would replace (metadata, roles, emojis, stickers, channels, threads
    /// and the bot's own membership). Other events (messages, presences,
    /// voice states, other members) leave it alone.
    ///
    /// Read it before fetching a guild over REST and hand it to
    /// [`GuildRefresh::with_base_version`](crate::GuildRefresh::with_base_version):
    /// if the version moved by the time the refresh runs, events changed
    /// the guild after the fetch began, and the refresh does not overwrite
    /// them. Versions come from one counter per [`Cache`](crate::Cache), so
    /// a guild that left and came back never repeats an earlier version:
    /// every new entry starts at a version of its own.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub(crate) fn set_version(&self, version: u64) {
        self.version.store(version, Ordering::Release);
    }

    /// Whether entity `id` (a channel, thread or role) of this guild was
    /// deleted recently; a REST fill for it is refused.
    pub fn is_tombstoned<T>(&self, id: rda_model::id::Id<T>) -> bool {
        self.tombstones.lock().contains(id)
    }

    pub(crate) fn tombstone<T>(&self, id: rda_model::id::Id<T>) {
        self.tombstones.lock().insert(id);
    }

    pub(crate) fn set_applied(&self, position: EventPosition) {
        *self.applied.lock() = Some(position);
    }

    /// Active thread `id`, if the cache has it. Archived threads are kept
    /// only while Discord keeps sending them.
    ///
    /// The thread is as its last thread event described it, with the
    /// `last_pin_timestamp` of the last `CHANNEL_PINS_UPDATE`: new messages
    /// change neither its `last_message_id` nor its message counts here.
    pub fn thread(&self, id: ChannelId) -> Option<Arc<Thread>> {
        self.threads.read().threads.get(&id).cloned()
    }

    /// The guild's cached threads, copied out (in no particular order).
    pub fn threads(&self) -> Vec<Arc<Thread>> {
        self.threads.read().threads.values().cloned().collect()
    }

    /// Whether the bot is a member of thread `id`.
    pub fn joined_thread(&self, id: ChannelId) -> bool {
        self.threads.read().joined.contains(&id)
    }

    /// The members of thread `thread`, copied out (in no particular order).
    ///
    /// Thread members are cached only with
    /// [`CachePolicy::thread_members`](crate::CachePolicy::thread_members)
    /// on, and only from `THREAD_MEMBERS_UPDATE`: a thread's members from
    /// before the bot's session are not here until they change. The list
    /// of an archived thread is dropped by
    /// [`Sweeper::ArchivedThreadMembers`](crate::Sweeper::ArchivedThreadMembers).
    /// For the bot's own membership, use
    /// [`joined_thread`](Self::joined_thread).
    pub fn thread_members(&self, thread: ChannelId) -> Vec<CachedThreadMember> {
        self.threads
            .read()
            .members
            .get(&thread)
            .map(|members| members.values().copied().collect())
            .unwrap_or_default()
    }

    /// User `user`'s membership of thread `thread`, if cached. See
    /// [`thread_members`](Self::thread_members).
    pub fn thread_member(&self, thread: ChannelId, user: UserId) -> Option<CachedThreadMember> {
        self.threads
            .read()
            .members
            .get(&thread)?
            .get(&user)
            .copied()
    }

    /// The cached member `user`. Which members are cached is up to
    /// [`CachePolicy::members`](crate::CachePolicy::members): by default
    /// only the bot's own membership (see
    /// [`Cache::current_member`](crate::Cache::current_member)).
    /// [`Cache::member`](crate::Cache::member) is the same lookup from the
    /// whole cache.
    pub fn member(&self, user: UserId) -> Option<Arc<CachedMember>> {
        self.members.read().get(&user).cloned()
    }

    /// The cached members, copied out (in no particular order). They are all
    /// of the guild's members only if the policy keeps every member and the
    /// guild's members were requested; see
    /// [`CachePolicy::members`](crate::CachePolicy::members).
    pub fn members(&self) -> Vec<Arc<CachedMember>> {
        self.members.read().values().cloned().collect()
    }

    /// The cached members who have the role `role`, copied out (in no
    /// particular order); for the @everyone role, all cached members. As
    /// complete as [`members`](Self::members) is.
    ///
    /// It looks at every cached member, so in a large guild do not call it for
    /// every message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildCache;
    /// use rda_model::id::RoleId;
    ///
    /// fn on_duty(guild: &GuildCache, duty: RoleId) -> Vec<String> {
    ///     let members = guild.members_with_role(duty);
    ///     members.iter().map(|member| member.mention().to_string()).collect()
    /// }
    /// ```
    pub fn members_with_role(&self, role: RoleId) -> Vec<Arc<CachedMember>> {
        // discord: developers/topics/permissions.mdx, "Role Object": the
        // @everyone role has the guild's ID, and members do not list it.
        let everyone = role.get() == self.id().get();
        let members = self.members.read();
        let having = members
            .values()
            .filter(|member| everyone || member.roles.contains(&role));
        having.cloned().collect()
    }

    /// The cached members who can see channel or thread `channel` at time
    /// `now` (which decides whether a timeout is over), in no particular
    /// order. Members the cache cannot answer for are left out.
    ///
    /// Only cached members count, so the list is complete only when the
    /// cache keeps all members (see
    /// [`CachePolicy::members`](crate::CachePolicy::members)) and has them.
    /// It computes the permissions of every member: meant for a command,
    /// not for every message of a large server.
    pub fn members_who_can_view(
        &self,
        channel: ChannelId,
        now: impl Into<Wall>,
    ) -> Vec<Arc<CachedMember>> {
        let now = now.into();
        let needed = Permissions::VIEW_CHANNEL;
        self.members()
            .into_iter()
            .filter(|member| {
                self.permissions_in(&member.view(), channel, now, None)
                    .known()
                    .is_some_and(|granted| {
                        granted.contains(needed) || granted.contains(Permissions::ADMINISTRATOR)
                    })
            })
            .collect()
    }

    /// The custom model `M` of member `user`, if the cache keeps one:
    /// `M` was registered with
    /// [`CachePolicy::member_model`](crate::CachePolicy::member_model) and
    /// its member policy selected the member. `None` for a model type that
    /// was never registered.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, CacheModel, CachePolicy, CachedMember, MemberPolicy};
    /// use rda_model::gateway::{DispatchEvent, EventKind};
    /// use rda_model::id::{GuildId, UserId};
    ///
    /// struct Nick(Option<String>);
    ///
    /// impl CacheModel<CachedMember> for Nick {
    ///     fn from_full(member: &CachedMember) -> Self {
    ///         Self(member.nick.as_deref().map(str::to_owned))
    ///     }
    /// }
    ///
    /// let cache = Cache::with_policy(
    ///     CachePolicy::default().member_model::<Nick>(MemberPolicy::all()),
    /// );
    /// let mut data = br#"{"id":"1","unavailable":true}"#.to_vec();
    /// cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut data).unwrap());
    /// let guild = cache.guild(GuildId::new(1).unwrap()).unwrap();
    /// assert!(guild.member_model::<Nick>(UserId::new(2).unwrap()).is_none());
    /// ```
    pub fn member_model<M: crate::CacheModel<CachedMember>>(&self, user: UserId) -> Option<Arc<M>> {
        crate::model::find(&self.models.read(), user)
    }

    /// Every cached model `M` of the guild's members, copied out (in no
    /// particular order). Empty for a model type that was never
    /// registered.
    pub fn member_models<M: crate::CacheModel<CachedMember>>(&self) -> Vec<Arc<M>> {
        crate::model::all(&self.models.read())
    }

    /// The voice state of `user`, if it is in a voice channel and its state
    /// is cached (every member's with
    /// [`CachePolicy::voice_states`](crate::CachePolicy::voice_states), the
    /// bot's always).
    pub fn voice_state(&self, user: UserId) -> Option<Arc<VoiceState>> {
        self.voice_states.read().get(&user).cloned()
    }

    /// The voice or stage channel `user` is in; `None` when it is in none or
    /// its [`voice_state`](Self::voice_state) is not cached.
    pub fn voice_channel_of(&self, user: UserId) -> Option<ChannelId> {
        self.voice_states.read().get(&user)?.channel_id
    }

    /// `channel` itself, then the channels it is in: for a thread its
    /// parent channel and that one's category, for other channels the
    /// category.
    ///
    /// Use it for settings that name channels, such as "no logs from here",
    /// where someone who chose a category means everything inside. The list
    /// always starts with `channel` and is shorter when the cache does not
    /// know the rest.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildCache;
    /// use rda_model::id::ChannelId;
    ///
    /// fn is_ignored(guild: &GuildCache, channel: ChannelId, ignored: &[ChannelId]) -> bool {
    ///     let places = guild.channel_and_parents(channel);
    ///     places.iter().any(|place| ignored.contains(place))
    /// }
    /// # let _ = is_ignored;
    /// ```
    pub fn channel_and_parents(&self, channel: ChannelId) -> Vec<ChannelId> {
        let structure = self.structure();
        let mut places = vec![channel];
        let mut last = channel;
        // The deepest place is a thread: channel and category above it.
        while places.len() < 3 {
            let parent = match structure.channel(last) {
                Some(found) => found.parent_id(),
                None => self.thread(last).and_then(|thread| thread.parent_id),
            };
            let Some(parent) = parent else { break };
            places.push(parent);
            last = parent;
        }
        places
    }

    /// The cached voice states, copied out (in no particular order).
    pub fn voice_states(&self) -> Vec<Arc<VoiceState>> {
        self.voice_states.read().values().cloned().collect()
    }

    /// The voice states of the members in voice channel `channel`.
    pub fn voice_channel_states(&self, channel: ChannelId) -> Vec<Arc<VoiceState>> {
        self.voice_states
            .read()
            .values()
            .filter(|state| state.channel_id == Some(channel))
            .cloned()
            .collect()
    }

    /// The cached members who are in voice channel `channel`, in no
    /// particular order: with their names and roles, for a list of who
    /// is there or to move them all.
    ///
    /// It has only the members that the policy keeps.
    /// [`MemberPolicy::voice`](crate::MemberPolicy::voice) keeps exactly
    /// those in voice, without the memory for all the others; with the
    /// default policy this is at most the bot itself.
    /// [`voice_channel_states`](Self::voice_channel_states) has everybody in
    /// the channel, but only their IDs.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildCache;
    /// use rda_model::id::ChannelId;
    ///
    /// fn listeners(guild: &GuildCache, channel: ChannelId) -> usize {
    ///     let members = guild.voice_members(channel);
    ///     members.iter().filter(|member| !member.user().is_bot()).count()
    /// }
    /// ```
    pub fn voice_members(&self, channel: ChannelId) -> Vec<Arc<CachedMember>> {
        // One lock at a time: the states first, then their members.
        let states = self.voice_channel_states(channel);
        let members = self.members.read();
        states
            .iter()
            .filter_map(|state| members.get(&state.user_id).cloned())
            .collect()
    }

    /// The presence of member `user` (status, activities, the platforms it
    /// is on), as last sent by Discord.
    ///
    /// Presences are cached only with
    /// [`CachePolicy::presences`](crate::CachePolicy::presences) on. A
    /// member that went offline keeps an offline presence until
    /// [`Sweeper::OfflinePresences`](crate::Sweeper::OfflinePresences)
    /// removes it; after that, and for members Discord never sent a
    /// presence for (on large guilds `GUILD_CREATE` leaves offline members
    /// out), this is `None`, which usually means offline.
    pub fn presence(&self, user: UserId) -> Option<Arc<Presence>> {
        self.presences.read().get(&user).cloned()
    }

    /// The cached presences, copied out (in no particular order). See
    /// [`presence`](Self::presence).
    pub fn presences(&self) -> Vec<Arc<Presence>> {
        self.presences.read().values().cloned().collect()
    }

    /// The banned user `user`, if the cache saw the ban.
    ///
    /// Bans are cached only with
    /// [`CachePolicy::bans`](crate::CachePolicy::bans) on, and only from
    /// `GUILD_BAN_ADD`: `GUILD_CREATE` does not list them, so a ban older
    /// than the bot's session is not here, and `None` does not mean "not
    /// banned". Fetch the ban over REST for a definite answer.
    pub fn ban(&self, user: UserId) -> Option<Arc<User>> {
        self.bans.read().get(&user).cloned()
    }

    /// The banned users the cache saw, copied out (in no particular
    /// order). See [`ban`](Self::ban).
    pub fn bans(&self) -> Vec<Arc<User>> {
        self.bans.read().values().cloned().collect()
    }

    /// Invite `code` of the guild, if the cache saw it created.
    ///
    /// Invites are cached only with
    /// [`CachePolicy::invites`](crate::CachePolicy::invites) on, and only
    /// from `INVITE_CREATE`: invites older than the bot's session are not
    /// here. An invite leaves the cache on `INVITE_DELETE`, when its
    /// channel is deleted, or when
    /// [`Sweeper::ExpiredInvites`](crate::Sweeper::ExpiredInvites) finds it
    /// expired. Its `uses` count is the one from its creation: Discord
    /// sends no event when an invite is used.
    pub fn invite(&self, code: &str) -> Option<Arc<InviteCreate>> {
        self.invites.read().get(code).cloned()
    }

    /// The guild's cached invites, copied out (in no particular order).
    /// See [`invite`](Self::invite).
    pub fn invites(&self) -> Vec<Arc<InviteCreate>> {
        self.invites.read().values().cloned().collect()
    }

    /// Whether the cache knows that `user` is a member: as a full member or
    /// as a custom model.
    pub(crate) fn has_member(&self, user: UserId) -> bool {
        self.members.read().contains_key(&user)
            || self.models.read().iter().any(|map| map.contains(user))
    }

    pub(crate) fn in_voice(&self, user: UserId) -> bool {
        self.voice_states.read().contains_key(&user)
    }

    /// The permissions of `member` in channel or thread `channel`, from one
    /// version of the structure (`Unknown` unless the guild
    /// [has its structure](GuildCacheState::has_structure)).
    pub(crate) fn permissions_in(
        &self,
        member: &MemberView<'_>,
        channel: ChannelId,
        now: Wall,
        current_user: Option<UserId>,
    ) -> ChannelPermissions {
        self.with_view(channel, current_user, |view| {
            permissions_in(view, member, channel, now)
        })
        .unwrap_or(ChannelPermissions::Unknown(UnknownReason::GuildNotReady))
    }

    /// Runs `read` on one consistent [`GuildView`] of the guild that also
    /// knows thread `channel` (if it is a cached thread); `None` unless the
    /// guild [has its structure](GuildCacheState::has_structure).
    pub(crate) fn with_view<T>(
        &self,
        channel: ChannelId,
        current_user: Option<UserId>,
        read: impl FnOnce(&PermissionView<'_>) -> T,
    ) -> Option<T> {
        if !self.state().has_structure() {
            return None;
        }
        let structure = self.structure.load();
        let thread = if structure.channels.contains_key(&channel) {
            None
        } else {
            let threads = self.threads.read();
            threads.threads.get(&channel).map(|thread| ThreadInfo {
                id: thread.id,
                kind: thread.kind,
                parent_id: thread.parent_id,
                locked: thread.thread_metadata.locked,
                joined: threads.joined.contains(&channel),
            })
        };
        let view = PermissionView {
            structure: &structure,
            thread,
            current_user,
            guild: self,
        };
        Some(read(&view))
    }

    pub(crate) fn set_state(&self, state: GuildCacheState) {
        self.state.store(state.to_u8(), Ordering::Release);
    }

    /// Replaces the structure with a changed copy. Only the guild's single
    /// writer calls this, so no update is lost.
    pub(crate) fn update(&self, change: impl FnOnce(&mut GuildStructure)) {
        let mut structure = GuildStructure::clone(&self.structure.load());
        change(&mut structure);
        self.structure.store(Arc::new(structure));
    }

    pub(crate) fn replace(&self, structure: GuildStructure) {
        self.structure.store(Arc::new(structure));
    }
}
