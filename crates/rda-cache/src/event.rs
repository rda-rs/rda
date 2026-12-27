//! Events the cache produces in place of the gateway events that caused
//! them.

use std::sync::Arc;

use rda_model::guild::GuildChannel;
use rda_model::id::{ChannelId, GuildId};

/// A change the cache noticed that a plain gateway event would describe
/// badly. [`Cache::apply`](crate::Cache::apply) returns it, and the event
/// pipeline delivers it **instead of** the gateway event.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CacheEvent {
    /// The bot lost sight of a channel: Discord now sends it obfuscated.
    ///
    /// The cache keeps only the channel's reliable fields, evicts its
    /// threads (the bot gets no more events for them, so they would go
    /// stale), and reports the channel's permissions as unknown. Delivered
    /// instead of the `CHANNEL_UPDATE`, whose fields would all look changed.
    #[non_exhaustive]
    ChannelHidden {
        /// The channel's guild.
        guild_id: GuildId,
        /// The channel's ID.
        id: ChannelId,
        /// The channel's data from before it was hidden, if the cache had
        /// it.
        last_known: Option<Arc<GuildChannel>>,
    },
    /// The bot can see a channel again, for example after a permission
    /// change. Delivered instead of the `CHANNEL_UPDATE`. If the parent
    /// category was hidden too, it gets its own `ChannelRevealed`.
    #[non_exhaustive]
    ChannelRevealed {
        /// The channel's full data.
        channel: Arc<GuildChannel>,
    },
}

impl CacheEvent {
    /// A [`ChannelHidden`](Self::ChannelHidden) for the tests of other
    /// crates.
    #[doc(hidden)]
    pub fn __channel_hidden(guild_id: GuildId, id: ChannelId) -> Self {
        Self::ChannelHidden {
            guild_id,
            id,
            last_known: None,
        }
    }

    /// The guild the event belongs to.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::ChannelHidden { guild_id, .. } => *guild_id,
            Self::ChannelRevealed { channel } => channel.guild_id,
        }
    }

    /// The channel the event is about.
    pub fn channel_id(&self) -> ChannelId {
        match self {
            Self::ChannelHidden { id, .. } => *id,
            Self::ChannelRevealed { channel } => channel.id,
        }
    }
}

/// The cached value an update event replaces or a delete event removes,
/// read by [`Cache::old_value`](crate::Cache::old_value) just before the
/// event is applied. It is the cache's own `Arc`, not a copy, except for
/// [`Member`](Self::Member).
///
/// Each variant names the events that produce it and the cache resource
/// that must be kept for it to be found; with the resource off, or for a
/// value the cache never had, there is no old value.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum OldValue {
    /// The guild before a `GUILD_UPDATE`, or the guild a `GUILD_DELETE`
    /// is about (the bot left it, or it went unavailable in an outage).
    Guild(Arc<rda_model::guild::Guild>),
    /// The channel before a `CHANNEL_UPDATE`, or the channel a
    /// `CHANNEL_DELETE` removes, if the bot could see it. DM channels have
    /// none.
    Channel(Arc<GuildChannel>),
    /// The channel a `CHANNEL_DELETE` removes, if the bot could not see
    /// it: the cache kept only its reliable fields (see
    /// [`CachedChannel::Obfuscated`](crate::CachedChannel::Obfuscated)).
    /// Behind an `Arc` so the value stays as small as the others.
    ObfuscatedChannel(Arc<crate::ObfuscatedChannel>),
    /// The thread before a `THREAD_UPDATE`, or the thread a
    /// `THREAD_DELETE` removes.
    Thread(Arc<rda_model::channel::Thread>),
    /// The role before a `GUILD_ROLE_UPDATE`, or the role a
    /// `GUILD_ROLE_DELETE` removes. Roles come complete with their guild,
    /// so every role of a cached guild has one.
    Role(Arc<rda_model::guild::GuildRole>),
    /// The member before a `GUILD_MEMBER_UPDATE`, the member a
    /// `GUILD_MEMBER_REMOVE` removes, or the member a `GUILD_BAN_ADD` is
    /// about, if the member policy kept them (see
    /// [`CachePolicy::members`](crate::CachePolicy::members); by default
    /// only the bot's own membership is kept).
    ///
    /// It is a copy with the user (username, global name, avatar) from
    /// before the event, also when a presence update brought the change to
    /// the cache first. Users are shared by all guilds, so of the member
    /// updates Discord sends for one such change, one per guild, only the
    /// first has the earlier user.
    Member(Arc<crate::CachedMember>),
    /// The user's voice state before a `VOICE_STATE_UPDATE`, if
    /// [kept](crate::CachePolicy::voice_states) (the bot's own is always
    /// kept). Only users in a voice channel have one, so with voice states
    /// kept, no old value means the user was not in voice.
    VoiceState(Arc<rda_model::voice::VoiceState>),
    /// The guild's custom emojis before a `GUILD_EMOJIS_UPDATE`, sorted by
    /// ID. While emojis are [kept](crate::CachePolicy::emojis) (the
    /// default), a guild whose data the cache has
    /// always gives one, empty if the guild had no emojis; a guild still
    /// loading or unavailable gives none. Emojis an
    /// [emoji sweep](crate::CachePolicy::sweep_emojis) removed are missing
    /// from it. Shared behind one `Arc` so the value stays as small as the
    /// others.
    Emojis(Arc<Vec<Arc<rda_model::guild::Emoji>>>),
    /// The guild's stickers before a `GUILD_STICKERS_UPDATE`, sorted by
    /// ID; like [`Emojis`](Self::Emojis), with
    /// [sticker sweeps](crate::CachePolicy::sweep_stickers).
    Stickers(Arc<Vec<Arc<rda_model::guild::GuildSticker>>>),
    /// The stage instance before a `STAGE_INSTANCE_UPDATE`, or the one a
    /// `STAGE_INSTANCE_DELETE` removes.
    StageInstance(Arc<rda_model::channel::StageInstance>),
    /// The scheduled event before a `GUILD_SCHEDULED_EVENT_UPDATE`, or the
    /// one a `GUILD_SCHEDULED_EVENT_DELETE` removes.
    ScheduledEvent(Arc<rda_model::scheduled_event::AnyScheduledEvent>),
    /// The message before a `MESSAGE_UPDATE`, the message a
    /// `MESSAGE_DELETE` removes, or the message before a
    /// `MESSAGE_REACTION_REMOVE`, `MESSAGE_REACTION_REMOVE_ALL` or
    /// `MESSAGE_REACTION_REMOVE_EMOJI` (with its reactions before the
    /// removal), if the message cache had it (see
    /// [`CachePolicy::messages`](crate::CachePolicy::messages)).
    Message(Arc<crate::CachedMessage>),
    /// The messages a `MESSAGE_DELETE_BULK` removes that the message cache
    /// had, in the order of the event's IDs. Never empty: with none of
    /// them cached there is no old value. Shared behind one `Arc` so the
    /// value stays as small as the others.
    Messages(Arc<Vec<Arc<crate::CachedMessage>>>),
    /// The soundboard sound before a `GUILD_SOUNDBOARD_SOUND_UPDATE`, or
    /// the one a `GUILD_SOUNDBOARD_SOUND_DELETE` removes, if
    /// [kept](crate::CachePolicy::soundboard_sounds).
    SoundboardSound(Arc<rda_model::guild::SoundboardSound>),
    /// The auto moderation rule before an `AUTO_MODERATION_RULE_UPDATE`,
    /// or the one an `AUTO_MODERATION_RULE_DELETE` removes, if
    /// [kept](crate::CachePolicy::automod_rules).
    AutoModerationRule(Arc<rda_model::automod::AutoModerationRule>),
    /// The integration before an `INTEGRATION_UPDATE`, or the one an
    /// `INTEGRATION_DELETE` removes, if
    /// [kept](crate::CachePolicy::integrations).
    Integration(Arc<rda_model::gateway::GatewayIntegration>),
    /// The member's presence before a `PRESENCE_UPDATE`, if
    /// [kept](crate::CachePolicy::presences). An offline member's presence
    /// may already be swept; `None` then means offline too.
    Presence(Arc<rda_model::gateway::Presence>),
    /// The invite an `INVITE_DELETE` removes, if
    /// [kept](crate::CachePolicy::invites).
    Invite(Arc<rda_model::gateway::InviteCreate>),
    /// The entitlement before an `ENTITLEMENT_UPDATE`, or the one an
    /// `ENTITLEMENT_DELETE` removes, if
    /// [kept](crate::CachePolicy::entitlements).
    Entitlement(Arc<rda_model::monetization::Entitlement>),
    /// The subscription before a `SUBSCRIPTION_UPDATE`, or the one a
    /// `SUBSCRIPTION_DELETE` removes, if
    /// [kept](crate::CachePolicy::subscriptions).
    Subscription(Arc<rda_model::monetization::Subscription>),
}

/// Where an event sits in its shard's stream: the session epoch (counted up
/// each time the shard starts a new session) and the dispatch's sequence
/// number in that session. Positions order by epoch, then sequence number.
///
/// Each guild remembers the position of the last event applied to it, so
/// [`Cache::apply_at`](crate::Cache::apply_at) applies an event at most
/// once even if it is delivered again (counters, diffs and synthetic events
/// are never produced twice).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct EventPosition {
    /// The session epoch.
    pub epoch: u64,
    /// The sequence number within the session.
    pub seq: u64,
}

impl EventPosition {
    /// The position of dispatch `seq` in session `epoch`.
    pub const fn new(epoch: u64, seq: u64) -> Self {
        Self { epoch, seq }
    }
}
