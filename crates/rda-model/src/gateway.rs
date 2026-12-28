//! Gateway: dispatch events, their payloads, intents and ordering keys.
//!
//! - [`EventKind`] names every dispatch event RDA knows; [`DispatchEvent`] holds
//!   a parsed one, created with [`DispatchEvent::from_json`].
//! - [`Intents`] selects which groups of events a session receives;
//!   [`EventKind::intents`] tells which intents deliver an event.
//! - [`Key`] is the ordering key of an event ([`DispatchEvent::key`]).
//! - [`GuildCreate`] (available or unavailable), the payload structs
//!   (`MessageCreate`, `AvailableGuild`, ...) and the
//!   connection information of `GET /gateway/bot` ([`GatewayBot`]).
//! - [`DedupKey`] names one event, the same each time it is delivered.
//! - [`voice`]: the traits that connect the main gateway to a voice backend.
//!
//! Most of this module is generated from Discord's OpenAPI schema and the
//! gateway event table of RDA.

#[path = "gateway_voice.rs"]
pub mod voice;

#[path = "gateway_activity.rs"]
mod activity;
#[path = "gateway_close.rs"]
mod close;
#[path = "gateway_dedup.rs"]
mod dedup;
#[path = "gateway_rate_limit.rs"]
mod rate_limit;

pub use crate::generated::gateway::*;
pub use crate::generated::gateway_events::*;
pub use activity::ActivityButton;
pub use close::GatewayCloseCode;
pub use dedup::{DedupKey, SessionHash};
pub use rate_limit::RateLimitMetadata;

pub use crate::user::PresenceStatus;

use crate::id::{ChannelId, GuildId, Id, UserId};
use crate::raw::RawValue;

/// The ordering key of a dispatch event.
///
/// Events with the same key are handled in the order Discord sent them, so a
/// handler never sees a message edit before the message itself. Events with
/// different keys have no order between them and may be handled in parallel.
/// The key is chosen by the entity an event changes: a message event by its
/// channel, a member event by guild and user, and so on.
///
/// `GUILD_CREATE` has the key [`Guild`](Self::Guild); the runtime turns the
/// first `GUILD_CREATE` of a guild after startup into a barrier itself, because
/// that depends on the session state rather than on the payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
    /// A channel or thread: messages, reactions and pins in it, and the
    /// channel or thread itself.
    Channel(ChannelId),
    /// A guild-wide change: roles, emojis, integrations, scheduled events and
    /// similar. An ordinary key, not a barrier.
    Guild(GuildId),
    /// A member of a guild: joins, leaves, bans, member and voice state changes. Kept
    /// per user so a busy guild does not become a single queue.
    GuildUser(GuildId, UserId),
    /// A user outside any guild: entitlements, subscriptions, the bot user.
    User(UserId),
    /// A guild-wide barrier: everything earlier for the guild finishes first,
    /// and everything later waits for it (`GUILD_DELETE`).
    Barrier(GuildId),
    /// Frequent, order-insensitive events (presences, typing): no ordering.
    LowPriority,
    /// Interactions: no ordering, handled in their own pool.
    Interaction,
    /// Session events (`READY`, `RESUMED`) and events with no entity.
    Shard,
}

/// Reads a snowflake from the raw object of an unknown union variant.
pub(crate) fn raw_id<M>(raw: &RawValue, key: &str) -> Option<Id<M>> {
    raw.get(key)?
        .as_str()?
        .parse::<u64>()
        .ok()
        .and_then(Id::new)
}

/// The author of a message as a member of the server, from
/// [`MessageCreate::author_member`].
#[derive(Clone, Copy, Debug)]
pub struct AuthorMember<'a> {
    user: &'a crate::user::User,
    member: &'a PartialMember,
}

impl<'a> AuthorMember<'a> {
    /// The author.
    pub fn user(&self) -> &'a crate::user::User {
        self.user
    }

    /// The membership as the event carries it.
    pub fn member(&self) -> &'a PartialMember {
        self.member
    }
}

impl crate::guild::MemberData for AuthorMember<'_> {
    fn id(&self) -> crate::id::UserId {
        self.user.id
    }

    fn roles(&self) -> &[crate::id::RoleId] {
        &self.member.roles
    }

    fn nick(&self) -> Option<&str> {
        self.member.nick.as_deref()
    }

    fn joined_at(&self) -> Option<crate::timestamp::Timestamp> {
        self.member.joined_at
    }

    fn communication_disabled_until(&self) -> Option<crate::timestamp::Timestamp> {
        self.member.communication_disabled_until
    }

    fn display_name(&self) -> std::borrow::Cow<'_, str> {
        self.nick().unwrap_or(self.user.display_name()).into()
    }

    fn avatar(&self) -> Option<&crate::image_hash::ImageHash> {
        self.member.avatar.as_ref()
    }

    fn display_avatar_url(&self, guild: GuildId) -> crate::cdn::CdnUrl {
        match &self.member.avatar {
            Some(hash) => crate::cdn::CdnUrl::guild_member_avatar(guild, self.user.id, hash),
            None => self.user.display_avatar_url(),
        }
    }

    fn premium_since(&self) -> Option<crate::timestamp::Timestamp> {
        self.member.premium_since
    }

    fn is_pending(&self) -> bool {
        self.member.pending
    }
}

impl crate::format::Mentionable for AuthorMember<'_> {
    fn to_mention(&self) -> crate::format::Mention {
        self.user.id.mention()
    }
}

impl InviteCreate {
    /// The link of the new invite, `https://discord.gg/<code>`.
    pub fn url(&self) -> String {
        crate::format::invite_link(&self.code)
    }
}

/// The payload of both message events, a new message and an edited one, so a
/// function that takes a `&rda_model::gateway::MessageCreate` works for both.
impl MessageCreate {
    /// The author as a member of the server, for everything that takes
    /// [`MemberData`](crate::guild::MemberData); `None` in direct messages and
    /// for messages of webhooks.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::gateway::MessageCreate;
    /// use rda_model::guild::MemberData;
    /// use rda_model::id::RoleId;
    ///
    /// fn written_by_staff(message: &MessageCreate, staff: RoleId) -> bool {
    ///     message.author_member().is_some_and(|author| author.has_role(staff))
    /// }
    /// # let _ = written_by_staff;
    /// ```
    pub fn author_member(&self) -> Option<AuthorMember<'_>> {
        let member = self.member.as_ref()?;
        Some(AuthorMember {
            user: &self.author,
            member,
        })
    }

    /// Whether the message mentions `user` by name; see
    /// [`Message::mentions_user`](crate::message::Message::mentions_user).
    pub fn mentions_user(&self, user: UserId) -> bool {
        self.mentions.iter().any(|mentioned| mentioned.id == user)
    }
}

impl From<MessageCreate> for crate::message::Message {
    /// The message as REST would give it, for code that works with a
    /// [`Message`](crate::message::Message) from anywhere. What only the event
    /// has is left out: the server, and the members among the author and the
    /// mentioned users.
    fn from(message: MessageCreate) -> Self {
        Self {
            activity: message.activity,
            actor: message.actor,
            application: message.application,
            application_id: message.application_id,
            attachments: message.attachments,
            author: message.author,
            call: message.call,
            channel_id: message.channel_id,
            components: message.components,
            content: message.content,
            edited_timestamp: message.edited_timestamp,
            embeds: message.embeds,
            flags: message.flags,
            id: message.id,
            interaction: message.interaction,
            interaction_metadata: message.interaction_metadata,
            lobby_member: message.lobby_member,
            mention_channels: message.mention_channels,
            mention_everyone: message.mention_everyone,
            mention_roles: message.mention_roles,
            mentions: message.mentions.into_iter().map(Into::into).collect(),
            message_reference: message.message_reference,
            message_snapshots: message.message_snapshots,
            nonce: message.nonce,
            pinned: message.pinned,
            poll: message.poll,
            position: message.position,
            purchase_notification: message.purchase_notification,
            reactions: message.reactions,
            referenced_message: message.referenced_message,
            resolved: message.resolved,
            role_subscription_data: message.role_subscription_data,
            shared_client_theme: message.shared_client_theme,
            sticker_items: message.sticker_items,
            stickers: message.stickers,
            thread: message.thread,
            timestamp: message.timestamp,
            tts: message.tts,
            kind: message.kind,
            webhook_id: message.webhook_id,
            extra: message.extra,
        }
    }
}

impl From<UserWithMember> for crate::user::User {
    /// The user without their membership.
    fn from(user: UserWithMember) -> Self {
        Self {
            accent_color: user.accent_color,
            avatar: user.avatar,
            avatar_decoration_data: user.avatar_decoration_data,
            banner: user.banner,
            bot: user.bot,
            collectibles: user.collectibles,
            discriminator: user.discriminator,
            flags: user.flags,
            global_name: user.global_name,
            id: user.id,
            primary_guild: user.primary_guild,
            public_flags: user.public_flags,
            system: user.system,
            username: user.username,
            email: user.email,
            verified: user.verified,
            extra: user.extra,
        }
    }
}

/// What a [`User`](crate::user::User) can do, for the users a message event
/// mentions.
impl UserWithMember {
    /// Whether the user is a bot; see
    /// [`User::is_bot`](crate::user::User::is_bot).
    pub fn is_bot(&self) -> bool {
        self.bot == Some(true)
    }

    /// The name Discord shows for the user where the message was sent: their
    /// nickname in the server, otherwise their display name, otherwise their
    /// username.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::gateway::MessageCreate;
    ///
    /// fn mentioned(message: &MessageCreate) -> String {
    ///     let names: Vec<_> = message.mentions.iter().map(|user| user.display_name()).collect();
    ///     names.join(", ")
    /// }
    /// # let _ = mentioned;
    /// ```
    pub fn display_name(&self) -> &str {
        let nick = self
            .member
            .as_ref()
            .and_then(|member| member.nick.as_deref());
        nick.or(self.global_name.as_deref())
            .unwrap_or(&self.username)
    }

    /// The URL of the user's avatar, or `None` if they have not set one; see
    /// [`User::avatar_url`](crate::user::User::avatar_url).
    pub fn avatar_url(&self) -> Option<crate::cdn::CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(crate::cdn::CdnUrl::user_avatar(self.id, hash))
    }

    /// The URL of the avatar Discord displays for the user outside of a
    /// server: their avatar if set, otherwise their default avatar.
    ///
    /// A member can have another avatar in the server; its hash is in
    /// [`member`](Self::member), and
    /// [`CdnUrl::guild_member_avatar`](crate::cdn::CdnUrl::guild_member_avatar)
    /// makes the URL of it.
    pub fn display_avatar_url(&self) -> crate::cdn::CdnUrl {
        self.avatar_url().unwrap_or_else(|| {
            let index = crate::cdn::default_avatar_index(self.id, &self.discriminator);
            crate::cdn::CdnUrl::default_user_avatar(index)
        })
    }

    /// The user's mention, `<@id>`; see
    /// [`User::mention`](crate::user::User::mention).
    pub fn mention(&self) -> crate::format::Mention {
        self.id.mention()
    }
}

impl From<&UserWithMember> for UserId {
    /// The user's ID, so a user can stand where an ID is asked for.
    fn from(user: &UserWithMember) -> Self {
        user.id
    }
}

impl crate::format::Mentionable for UserWithMember {
    fn to_mention(&self) -> crate::format::Mention {
        self.mention()
    }
}

/// The list fields of `GUILD_CREATE` whose objects Discord sends without
/// `guild_id`; RDA fills it from the guild's `id`.
// discord: gateway-events.mdx (Guild Create: these lack guild_id).
const GUILD_CREATE_FILLED: &[&str] = &["channels", "threads", "voice_states", "presences"];

/// The payload of `GUILD_CREATE`: a guild that became available, or one that
/// is still unavailable because of an outage.
///
/// An available guild comes with its whole state (channels, members, threads,
/// voice states, ...). Its nested objects always have `guild_id` set, even
/// where Discord leaves it out of this event.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum GuildCreate {
    /// The guild with its state (boxed: it is large).
    Available(Box<AvailableGuild>),
    /// A guild Discord cannot send yet (`unavailable: true`); it stays in the
    /// unavailable set until a later `GUILD_CREATE`.
    Unavailable(UnavailableGuild),
}

impl GuildCreate {
    /// The guild's ID.
    pub fn id(&self) -> GuildId {
        match self {
            Self::Available(guild) => guild.id,
            Self::Unavailable(guild) => guild.id,
        }
    }

    /// Parses the `d` payload of a `GUILD_CREATE` without copying it: a quick
    /// scan reads `unavailable` and the guild `id` first.
    pub(crate) fn from_dispatch(
        data: crate::json::Buffer<'_>,
    ) -> Result<Self, crate::json::JsonError> {
        let within = crate::json::Within {
            from: "id",
            key: "guild_id",
            fields: GUILD_CREATE_FILLED,
        };
        let [unavailable, id] = crate::fill::top_level(data.bytes(), ["unavailable", within.from]);
        if unavailable == Some(b"true") {
            return data.decode("GUILD_CREATE").map(Self::Unavailable);
        }
        let id = crate::json::fill_text(id);
        data.decode_filled("GUILD_CREATE", &within, id)
            .map(Self::Available)
    }
}

impl serde_core::Serialize for GuildCreate {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Available(guild) => guild.serialize(serializer),
            Self::Unavailable(guild) => guild.serialize(serializer),
        }
    }
}

/// Reads the payload through a [`RawValue`]: slower than the dispatch path,
/// which scans the bytes, but it works with any serde format.
impl<'de> serde_core::Deserialize<'de> for GuildCreate {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde_core::de::Error as _;
        let mut raw = RawValue::deserialize(deserializer)?;
        if raw.get("unavailable") == Some(&RawValue::Bool(true)) {
            return UnavailableGuild::deserialize(raw)
                .map(Self::Unavailable)
                .map_err(D::Error::custom);
        }
        if let RawValue::Object(entries) = &mut raw {
            let id = entries
                .iter()
                .find(|(key, _)| &**key == "id")
                .map(|(_, value)| value.clone());
            if let Some(id) = id {
                fill_raw(entries, &id);
            }
        }
        AvailableGuild::deserialize(raw)
            .map(|guild| Self::Available(Box::new(guild)))
            .map_err(D::Error::custom)
    }
}

/// Adds `guild_id` to the objects of the filled lists that lack it.
fn fill_raw(entries: &mut [(crate::str::Str, RawValue)], id: &RawValue) {
    for (key, value) in entries {
        let RawValue::Array(items) = value else {
            continue;
        };
        if !GUILD_CREATE_FILLED.contains(&&**key) {
            continue;
        }
        for item in items {
            if let RawValue::Object(fields) = item
                && !fields.iter().any(|(field, _)| &**field == "guild_id")
            {
                fields.push(("guild_id".into(), id.clone()));
            }
        }
    }
}

crate::flags::all_application_flags!(ReadyApplication);
crate::flags::all_user_flags!(UserWithMember);

impl From<&ThreadCreate> for crate::channel::Thread {
    /// The thread of a `THREAD_CREATE`, without the event-only
    /// `newly_created` flag: the shape `THREAD_UPDATE` and the thread lists
    /// use, so a cache can keep one type.
    fn from(thread: &ThreadCreate) -> Self {
        Self {
            applied_tags: thread.applied_tags.clone(),
            bitrate: thread.bitrate,
            flags: thread.flags,
            guild_id: thread.guild_id,
            id: thread.id,
            last_message_id: thread.last_message_id,
            last_pin_timestamp: thread.last_pin_timestamp,
            member: thread.member.clone(),
            member_count: thread.member_count,
            message_count: thread.message_count,
            name: thread.name.clone(),
            owner_id: thread.owner_id,
            parent_id: thread.parent_id,
            permissions: thread.permissions,
            rate_limit_per_user: thread.rate_limit_per_user,
            rtc_region: thread.rtc_region.clone(),
            thread_metadata: thread.thread_metadata.clone(),
            total_message_sent: thread.total_message_sent,
            kind: thread.kind,
            user_limit: thread.user_limit,
            video_quality_mode: thread.video_quality_mode,
            extra: thread.extra.clone(),
        }
    }
}

impl From<&AvailableGuild> for crate::guild::Guild {
    /// The guild part of a `GUILD_CREATE`: everything but the state that
    /// comes only with the gateway event (channels, members, threads, voice
    /// states, ...). The same shape `GUILD_UPDATE` uses, so a cache can keep
    /// one type.
    fn from(guild: &AvailableGuild) -> Self {
        Self {
            afk_channel_id: guild.afk_channel_id,
            afk_timeout: guild.afk_timeout,
            application_id: guild.application_id,
            banner: guild.banner.clone(),
            default_message_notifications: guild.default_message_notifications,
            description: guild.description.clone(),
            discovery_splash: guild.discovery_splash.clone(),
            emojis: guild.emojis.clone(),
            explicit_content_filter: guild.explicit_content_filter,
            features: guild.features.clone(),
            home_header: guild.home_header.clone(),
            icon: guild.icon.clone(),
            id: guild.id,
            incidents_data: guild.incidents_data.clone(),
            max_members: guild.max_members,
            max_presences: guild.max_presences,
            max_stage_video_channel_users: guild.max_stage_video_channel_users,
            max_video_channel_users: guild.max_video_channel_users,
            mfa_level: guild.mfa_level,
            name: guild.name.clone(),
            nsfw: guild.nsfw,
            nsfw_level: guild.nsfw_level,
            owner_id: guild.owner_id,
            preferred_locale: guild.preferred_locale.clone(),
            premium_progress_bar_enabled: guild.premium_progress_bar_enabled,
            premium_progress_bar_enabled_user_updated_at: guild
                .premium_progress_bar_enabled_user_updated_at,
            premium_subscription_count: guild.premium_subscription_count,
            premium_tier: guild.premium_tier,
            public_updates_channel_id: guild.public_updates_channel_id,
            region: guild.region.clone(),
            roles: guild.roles.clone(),
            rules_channel_id: guild.rules_channel_id,
            safety_alerts_channel_id: guild.safety_alerts_channel_id,
            splash: guild.splash.clone(),
            stickers: Some(guild.stickers.clone()),
            system_channel_flags: guild.system_channel_flags,
            system_channel_id: guild.system_channel_id,
            vanity_url_code: guild.vanity_url_code.clone(),
            verification_level: guild.verification_level,
            widget_channel_id: guild.widget_channel_id,
            widget_enabled: guild.widget_enabled,
            extra: guild.extra.clone(),
        }
    }
}

impl GatewayBotSessionStartLimit {
    /// The time until [`remaining`](Self::remaining) is back at
    /// [`total`](Self::total): [`reset_after`](Self::reset_after) as a
    /// `Duration`.
    pub fn resets_in(&self) -> core::time::Duration {
        core::time::Duration::from_millis(u64::try_from(self.reset_after).unwrap_or(0))
    }
}

// The member payloads read like every other member.
crate::guild::member_data!(GuildMemberAdd, GuildMemberUpdate);

#[cfg(test)]
mod tests {
    use std::fmt;

    use crate::decode::DecodeReport;

    /// Parses `json` as `T` and as `Box<T>` (through `decode_boxed`) and
    /// checks that both give the same value and the same degradations.
    fn boxed_matches_value<T>(json: &[u8], target: &'static str) -> DecodeReport
    where
        T: for<'a> crate::de::Decode<'a> + PartialEq + fmt::Debug,
    {
        let mut by_value = DecodeReport::new();
        let value = crate::json::decode_reported::<T>(json, target, &mut by_value).unwrap();
        let mut boxed = DecodeReport::new();
        let boxed_value = crate::json::decode_reported::<Box<T>>(json, target, &mut boxed).unwrap();
        assert_eq!(*boxed_value, value);
        assert_eq!(boxed, by_value);
        boxed
    }

    #[test]
    fn boxed_parses_match_parses_by_value() {
        boxed_matches_value::<crate::user::User>(
            br#"{"id": "80351110224678912", "username": "Nelly", "discriminator": "0"}"#,
            "User",
        );
        let report = boxed_matches_value::<crate::channel::Channel>(
            br#"{"id": "41771983423143937", "type": 99}"#,
            "Channel",
        );
        let unknown = crate::decode::Degradation::UnknownVariant {
            type_name: "Channel",
        };
        assert_eq!(report.count(unknown), 1);
        boxed_matches_value::<crate::gateway::MessageCreate>(
            br#"{"id": "334385199974967042", "channel_id": "290926798999357250",
                "author": {"id": "53908099506183680", "username": "Mason",
                           "discriminator": "0", "flags": 0, "public_flags": 0},
                "content": "Supa Hot", "timestamp": "2017-07-11T17:27:07.299000+00:00",
                "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                "attachments": [], "embeds": [], "pinned": false, "type": 0}"#,
            "MessageCreate",
        );
    }

    #[test]
    fn a_mentioned_user_has_the_name_of_the_server_first() {
        let read = |rest: &str| -> super::UserWithMember {
            let json = format!(
                r#"{{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
                    "avatar": null{rest}}}"#
            );
            serde_json::from_str(&json).unwrap()
        };
        let user = read("");
        assert_eq!(user.display_name(), "nelly");
        assert!(!user.is_bot() && user.avatar_url().is_none());
        assert_eq!(user.mention().to_string(), "<@80351110224678912>");
        let plain = crate::user::User::from(user.clone());
        assert_eq!(user.display_avatar_url(), plain.display_avatar_url());

        let member = r#", "global_name": "Nelly", "bot": true, "member": {"roles": [],
            "joined_at": null, "deaf": false, "mute": false, "flags": 0"#;
        assert_eq!(read(&format!("{member}}}")).display_name(), "Nelly");
        let user = read(&format!(r#"{member}, "nick": "Nell"}}"#));
        assert_eq!(user.display_name(), "Nell");
        assert!(user.is_bot());
    }
}
