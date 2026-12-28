//! Guilds: guilds (servers) and what belongs to them: roles, emojis, integrations, onboarding, widgets and moderation settings.
//!
//! The types here are generated from Discord's OpenAPI schema.

mod placeholder;

pub use crate::generated::guild::*;
pub use crate::generated::user::{PremiumGuildTier, UserNotificationSettings};
pub use placeholder::PlaceholderId;

use std::borrow::{Borrow, Cow};

use rda_base::time::Wall;

use crate::cdn::CdnUrl;
use crate::channel::{ChannelPermissionOverwrite, PermissionOverwriteType};
use crate::color::Color;
use crate::format::{Mention, Mentionable};
use crate::id::marker::GenericMarker;
use crate::id::{ChannelId, GuildId, Id, IntegrationId, RoleId, UserId};
use crate::image_hash::ImageHash;
use crate::timestamp::Timestamp;
use crate::user::User;

crate::flags::all_application_flags!(IntegrationApplication);

impl From<GuildWithCounts> for Guild {
    /// The guild without its approximate member and presence counts.
    fn from(guild: GuildWithCounts) -> Self {
        Self {
            afk_channel_id: guild.afk_channel_id,
            afk_timeout: guild.afk_timeout,
            application_id: guild.application_id,
            banner: guild.banner,
            default_message_notifications: guild.default_message_notifications,
            description: guild.description,
            discovery_splash: guild.discovery_splash,
            emojis: guild.emojis,
            explicit_content_filter: guild.explicit_content_filter,
            features: guild.features,
            home_header: guild.home_header,
            icon: guild.icon,
            id: guild.id,
            incidents_data: guild.incidents_data,
            max_members: guild.max_members,
            max_presences: guild.max_presences,
            max_stage_video_channel_users: guild.max_stage_video_channel_users,
            max_video_channel_users: guild.max_video_channel_users,
            mfa_level: guild.mfa_level,
            name: guild.name,
            nsfw: guild.nsfw,
            nsfw_level: guild.nsfw_level,
            owner_id: guild.owner_id,
            preferred_locale: guild.preferred_locale,
            premium_progress_bar_enabled: guild.premium_progress_bar_enabled,
            premium_progress_bar_enabled_user_updated_at: guild
                .premium_progress_bar_enabled_user_updated_at,
            premium_subscription_count: guild.premium_subscription_count,
            premium_tier: guild.premium_tier,
            public_updates_channel_id: guild.public_updates_channel_id,
            region: guild.region,
            roles: guild.roles,
            rules_channel_id: guild.rules_channel_id,
            safety_alerts_channel_id: guild.safety_alerts_channel_id,
            splash: guild.splash,
            stickers: guild.stickers,
            system_channel_flags: guild.system_channel_flags,
            system_channel_id: guild.system_channel_id,
            vanity_url_code: guild.vanity_url_code,
            verification_level: guild.verification_level,
            widget_channel_id: guild.widget_channel_id,
            widget_enabled: guild.widget_enabled,
            extra: guild.extra,
        }
    }
}

/// The methods of a whole guild, for each type that Discord sends one as.
macro_rules! guild_methods {
    ($($guild:ident),*) => {$(
        impl $guild {
            /// The URL of the guild's icon, or `None` if it has none. Animated icons
            /// are requested animated unless [`force_static`](CdnUrl::force_static) is
            /// called.
            pub fn icon_url(&self) -> Option<CdnUrl> {
                let hash = self.icon.as_ref()?;
                Some(CdnUrl::guild_icon(self.id, hash))
            }

            /// The URL of the guild's invite splash image, or `None` if it has none.
            pub fn splash_url(&self) -> Option<CdnUrl> {
                let hash = self.splash.as_ref()?;
                Some(CdnUrl::guild_splash(self.id, hash))
            }

            /// The URL of the guild's discovery splash image, or `None` if it has
            /// none.
            pub fn discovery_splash_url(&self) -> Option<CdnUrl> {
                let hash = self.discovery_splash.as_ref()?;
                Some(CdnUrl::guild_discovery_splash(self.id, hash))
            }

            /// The URL of the guild's banner, or `None` if it has none.
            pub fn banner_url(&self) -> Option<CdnUrl> {
                let hash = self.banner.as_ref()?;
                Some(CdnUrl::guild_banner(self.id, hash))
            }

            /// The highest bitrate a voice channel of the guild can have, in bits per
            /// second, from its boost level and its features. A stage channel has at
            /// most 64 000. The other limits are on
            /// [`premium_tier`](Self::premium_tier), such as
            /// [`max_emojis`](crate::user::PremiumGuildTier::max_emojis).
            // discord: developers/resources/channel.mdx, "Modify Channel" (bitrate:
            // VIP_REGIONS allows 384000).
            pub fn max_bitrate(&self) -> u32 {
                if self.has(GuildFeature::VipRegions) {
                    return crate::user::PremiumGuildTier::Tier3.max_bitrate();
                }
                self.premium_tier.max_bitrate()
            }

            /// Whether the guild has `feature`, such as
            /// `guild.has(GuildFeature::Community)`. Takes the feature or a
            /// reference to it.
            pub fn has(&self, feature: impl Borrow<GuildFeature>) -> bool {
                self.features.contains(feature.borrow())
            }

            /// Whether nobody can join with an invite at `now`: invites are paused
            /// for a time ([`incidents_data`](Self::incidents_data)), or turned off
            /// until somebody turns them on again
            /// ([`GuildFeature::InvitesDisabled`]).
            ///
            /// # Examples
            ///
            /// ```
            /// use rda_base::time::Wall;
            #[doc = concat!("use rda_model::guild::", stringify!($guild), ";")]
            ///
            #[doc = concat!("fn status(guild: &", stringify!($guild), ", now: Wall) -> &'static str {")]
                        ///     match (guild.invites_paused(now), guild.raid_detected_at()) {
            ///         (true, _) => "Nobody can join right now.",
            ///         (false, Some(_)) => "Discord saw a raid, but invites still work.",
            ///         (false, None) => "All quiet.",
            ///     }
            /// }
            /// # let _ = status;
            /// ```
            // discord: developers/resources/guild.mdx, "Guild Features"
            // (INVITES_DISABLED) and "Incidents Data Object".
            pub fn invites_paused(&self, now: impl Into<Wall>) -> bool {
                self.has(GuildFeature::InvitesDisabled)
                    || self
                        .incidents_data
                        .as_ref()
                        .is_some_and(|incidents| incidents.invites_paused(now))
            }

            /// Whether direct messages between the guild's members are paused at
            /// `now`.
            pub fn dms_paused(&self, now: impl Into<Wall>) -> bool {
                self.incidents_data
                    .as_ref()
                    .is_some_and(|incidents| incidents.dms_paused(now))
            }

            /// When Discord detected a raid on the guild; `None` when it reports
            /// none.
            pub fn raid_detected_at(&self) -> Option<Timestamp> {
                self.incidents_data.as_ref()?.raid_detected_at
            }

            /// When Discord detected spam in direct messages between the guild's
            /// members; `None` when it reports none.
            pub fn dm_spam_detected_at(&self) -> Option<Timestamp> {
                self.incidents_data.as_ref()?.dm_spam_detected_at
            }
        }
    )*};
}

guild_methods!(Guild, GuildWithCounts);

impl GuildIncidentsData {
    /// Whether invites are paused at `now`. Discord leaves the time of a
    /// pause that is over in place, so the time alone does not tell. A guild
    /// can also turn invites off without an end, which only
    /// [`Guild::invites_paused`] sees.
    pub fn invites_paused(&self, now: impl Into<Wall>) -> bool {
        let now = now.into();
        self.invites_disabled_until
            .is_some_and(|until| until.to_wall() > now)
    }

    /// Whether direct messages between members are paused at `now`.
    pub fn dms_paused(&self, now: impl Into<Wall>) -> bool {
        let now = now.into();
        self.dms_disabled_until
            .is_some_and(|until| until.to_wall() > now)
    }
}

impl GuildMember {
    /// The URL of the member's avatar in the guild `guild`, or `None` if they
    /// have not set a guild-specific avatar (see
    /// [`display_avatar_url`](Self::display_avatar_url)).
    ///
    /// The guild ID is a parameter because the member object does not carry
    /// it.
    pub fn avatar_url(&self, guild: GuildId) -> Option<CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(CdnUrl::guild_member_avatar(guild, self.user.id, hash))
    }

    /// The URL of the member's banner in the guild `guild`, or `None` if they
    /// have not set a guild-specific banner.
    pub fn banner_url(&self, guild: GuildId) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::guild_member_banner(guild, self.user.id, hash))
    }

    /// The URL of the avatar Discord displays for the member in the guild
    /// `guild`: their guild avatar, else their user avatar, else their default
    /// avatar.
    pub fn display_avatar_url(&self, guild: GuildId) -> CdnUrl {
        self.avatar_url(guild)
            .unwrap_or_else(|| self.user.display_avatar_url())
    }
}

/// The emoji as it is written in a message, for everything that takes an
/// emoji as text, such as a button.
///
/// # Examples
///
/// ```
/// use rda_model::guild::Emoji;
/// use rda_model::str::Str;
///
/// fn label(emoji: &Emoji) -> Str {
///     emoji.into()
/// }
/// # let emoji: Emoji = serde_json::from_value(serde_json::json!({
/// #     "id": "5", "name": "wave", "animated": true, "managed": false,
/// #     "require_colons": true, "roles": [],
/// # })).unwrap();
/// assert_eq!(label(&emoji), "<a:wave:5>");
/// ```
impl From<&Emoji> for crate::str::Str {
    fn from(emoji: &Emoji) -> Self {
        let prefix = if emoji.animated { "a" } else { "" };
        format!("<{prefix}:{}:{}>", emoji.name, emoji.id).into()
    }
}

impl Emoji {
    /// The URL of the custom emoji's image. Animated emojis are requested as
    /// animated WebP unless [`force_static`](CdnUrl::force_static) is called.
    pub fn url(&self) -> CdnUrl {
        CdnUrl::custom_emoji(self.id, self.animated)
    }

    /// Whether the emoji can be used right now: the
    /// [`available`](Self::available) flag, or `true` when Discord left it
    /// out. An emoji turns unavailable when its guild loses the Server
    /// Boosts that gave it the emoji slot.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::Emoji;
    ///
    /// let emoji: Emoji =
    ///     serde_json::from_str(r#"{"id": "41771983429993937", "name": "wave"}"#).unwrap();
    /// assert_eq!(emoji.available, None);
    /// assert!(emoji.is_available());
    /// ```
    // discord: developers/resources/emoji.mdx, "Emoji Structure"
    // (`available?`, "may be false due to loss of Server Boosts").
    pub fn is_available(&self) -> bool {
        self.available.unwrap_or(true)
    }
}

impl GuildRole {
    /// The URL of the role's icon image, or `None` if it has none (a role may
    /// show a unicode emoji instead, see `unicode_emoji`).
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::role_icon(self.id, hash))
    }

    /// Whether this is the `@everyone` role of guild `guild` (see
    /// [`GuildId::everyone_role`]). Every member has it, so it cannot be
    /// given to or taken from anyone, and it is always the lowest role.
    ///
    /// The guild ID is a parameter because the role object does not carry
    /// it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildRole;
    /// use rda_model::id::GuildId;
    ///
    /// fn assignable(role: &GuildRole, guild: GuildId) -> bool {
    ///     // A managed role belongs to an integration and cannot be given out.
    ///     !role.is_everyone(guild) && !role.managed
    /// }
    /// # let _ = assignable;
    /// ```
    pub fn is_everyone(&self, guild: GuildId) -> bool {
        self.id == guild.everyone_role()
    }

    /// Whether this is the role Discord gives to the members who boost the
    /// guild.
    // discord: developers/topics/permissions.mdx, "Role Tags Structure".
    pub fn is_booster_role(&self) -> bool {
        self.tags
            .as_ref()
            .is_some_and(|tags| tags.premium_subscriber)
    }

    /// The bot this role belongs to; `None` when it is not a bot's own
    /// role. Such a role cannot be given to anyone else.
    pub fn bot_id(&self) -> Option<UserId> {
        self.tags.as_ref()?.bot_id
    }
}

impl GuildSticker {
    /// The URL of the sticker's image, in the format its `format_type` says:
    /// PNG for PNG and APNG stickers, Lottie JSON for Lottie stickers and GIF
    /// (from the media proxy) for GIF stickers.
    pub fn url(&self) -> CdnUrl {
        CdnUrl::sticker(
            self.id,
            crate::message::sticker_image_format(self.format_type),
        )
    }

    /// Whether the sticker can be used right now: the
    /// [`available`](Self::available) flag, or `true` when Discord left it
    /// out. A sticker turns unavailable when its guild loses the Server
    /// Boosts that gave it the sticker slot.
    // discord: developers/resources/sticker.mdx, "Sticker Structure"
    // (`available?`, "may be false due to loss of Server Boosts").
    pub fn is_available(&self) -> bool {
        self.available.unwrap_or(true)
    }
}

impl SoundboardSound {
    /// The URL of the sound's file, in MP3 or Ogg format: to copy the sound to
    /// another server, or to play it in a call.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::SoundboardSound;
    ///
    /// fn line(sound: &SoundboardSound) -> String {
    ///     format!("[{}]({})", sound.name, sound.url())
    /// }
    /// # let _ = line;
    /// ```
    pub fn url(&self) -> String {
        crate::cdn::soundboard_sound_url(self.sound_id)
    }
}

impl Sticker {
    /// The URL of the sticker's image (see [`GuildSticker::url`]), or `None`
    /// for a sticker shape this version of RDA does not know.
    pub fn url(&self) -> Option<CdnUrl> {
        match self {
            Self::Guild(sticker) => Some(sticker.url()),
            Self::Standard(sticker) => Some(sticker.url()),
            _ => None,
        }
    }
}

impl GuildRole {
    /// The role's colors, read from `colors` (see [`RoleColors`]).
    pub fn role_colors(&self) -> RoleColors {
        RoleColors::from(&self.colors)
    }
}

/// A role's colors: one solid color, a gradient between two, or
/// Discord's holographic style.
///
/// Build one with [`solid`](Self::solid), [`gradient`](Self::gradient) or
/// [`HOLOGRAPHIC`](Self::HOLOGRAPHIC); each color is a [`Color`] or a number
/// such as `0xE74C3C`. Turn it into the `colors` of a role create or edit
/// request with `.into()`.
///
/// Discord writes "no color" as the number 0, so a role cannot be black:
/// [`Color::BLACK`] as the first color is the same as [`NONE`](Self::NONE).
///
/// Gradients and the holographic style need the guild to have the
/// `ENHANCED_ROLE_COLORS` feature; without it Discord refuses them. Check
/// with [`allowed_in`](Self::allowed_in) before sending. A third color is
/// only ever the holographic preset: when a request sets one, Discord
/// replaces all three colors with the preset values, so this type offers
/// no other way to set it.
///
/// # Examples
///
/// ```
/// use rda_model::color::Color;
/// use rda_model::guild::RoleColors;
///
/// let red = RoleColors::solid(Color::RED);
/// assert!(!red.is_enhanced());
///
/// let sunset = RoleColors::gradient(0xFF7A00, 0xC0398A);
/// assert!(sunset.is_enhanced());
/// assert_eq!(sunset.secondary(), Some(Color::new(0xC0398A)));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RoleColors {
    primary: Option<Color>,
    secondary: Option<Color>,
    tertiary: Option<Color>,
}

impl RoleColors {
    /// No color: the role does not color its members' names (Discord's
    /// default role colors).
    // discord: developers/topics/permissions.mdx, "Default Role Colors
    // Object" (primary_color 0, the others null)
    pub const NONE: Self = Self {
        primary: None,
        secondary: None,
        tertiary: None,
    };

    /// Discord's holographic style. These are the only values Discord
    /// accepts with a third color.
    // discord: developers/topics/permissions.mdx, "Role Colors Object"
    // (sending tertiary_color enforces primary 11127295, secondary
    // 16759788, tertiary 16761760)
    pub const HOLOGRAPHIC: Self = Self {
        primary: Some(Color::new(11_127_295)),
        secondary: Some(Color::new(16_759_788)),
        tertiary: Some(Color::new(16_761_760)),
    };

    /// One solid color.
    pub fn solid(color: impl Into<Color>) -> Self {
        Self {
            primary: Some(color.into()).filter(|color| *color != Color::BLACK),
            secondary: None,
            tertiary: None,
        }
    }

    /// A gradient from `primary` to `secondary`. Needs the guild's
    /// `ENHANCED_ROLE_COLORS` feature.
    pub fn gradient(primary: impl Into<Color>, secondary: impl Into<Color>) -> Self {
        Self {
            secondary: Some(secondary.into()),
            ..Self::solid(primary)
        }
    }

    /// The first color; `None` for a role without a color.
    pub const fn primary(self) -> Option<Color> {
        self.primary
    }

    /// The second color of a gradient or the holographic style.
    pub const fn secondary(self) -> Option<Color> {
        self.secondary
    }

    /// The third color, only set for the holographic style.
    pub const fn tertiary(self) -> Option<Color> {
        self.tertiary
    }

    /// Whether these are a gradient or the holographic style, which need
    /// the guild's `ENHANCED_ROLE_COLORS` feature.
    pub const fn is_enhanced(self) -> bool {
        self.secondary.is_some() || self.tertiary.is_some()
    }

    /// Whether a guild with these `features` accepts these colors: solid
    /// colors always, gradients and the holographic style only with the
    /// `ENHANCED_ROLE_COLORS` feature.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::{GuildFeature, RoleColors};
    ///
    /// let features = [GuildFeature::EnhancedRoleColors];
    /// assert!(RoleColors::HOLOGRAPHIC.allowed_in(&features));
    /// assert!(!RoleColors::HOLOGRAPHIC.allowed_in(&[]));
    /// ```
    pub fn allowed_in(self, features: &[GuildFeature]) -> bool {
        !self.is_enhanced() || features.contains(&GuildFeature::EnhancedRoleColors)
    }
}

impl From<&GuildRoleColors> for RoleColors {
    /// The colors of a role Discord sent.
    fn from(colors: &GuildRoleColors) -> Self {
        Self {
            primary: colors.primary_color,
            secondary: colors.secondary_color,
            tertiary: colors.tertiary_color,
        }
    }
}

impl GuildMember {
    /// The member's mention, `<@id>`, by the member's
    /// [user](Self::user) ID. Discord shows it with the member's server
    /// nickname.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildMember;
    ///
    /// fn joined(member: &GuildMember) -> String {
    ///     format!("{} joined the server.", member.mention())
    /// }
    /// # let _ = joined;
    /// ```
    pub fn mention(&self) -> Mention {
        self.user.id.mention()
    }
}

impl GuildRole {
    /// The role's mention, `<@&id>`: the same as [`RoleId::mention`](crate::id::RoleId::mention) on
    /// [`id`](Self::id).
    ///
    /// Mentioning the @everyone role this way (its ID is the guild's ID)
    /// shows `@@everyone` rather than pinging; write the literal text
    /// `@everyone` for that.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildRole;
    ///
    /// fn granted(role: &GuildRole) -> String {
    ///     format!("You now have {}.", role.mention())
    /// }
    /// # let _ = granted;
    /// ```
    // discord: developers/reference.mdx, "Message Formatting" (`<@&ROLE_ID>`;
    // `@everyone` and `@here` are plain text, not role mentions).
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl GuildChannel {
    /// The channel's permission overwrite for `role`, if it has one: what the
    /// channel allows and denies the role apart from the server's own
    /// settings. For `@everyone` pass
    /// [`GuildId::everyone_role`](crate::id::GuildId::everyone_role).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildChannel;
    /// use rda_model::id::GuildId;
    /// use rda_model::permissions::Permissions;
    ///
    /// /// Whether the channel itself is locked for everyone.
    /// fn is_locked(channel: &GuildChannel, guild: GuildId) -> bool {
    ///     channel
    ///         .role_overwrite(guild.everyone_role())
    ///         .is_some_and(|found| found.deny.contains(Permissions::SEND_MESSAGES))
    /// }
    /// # let _ = is_locked;
    /// ```
    pub fn role_overwrite(&self, role: RoleId) -> Option<&ChannelPermissionOverwrite> {
        self.overwrite(role.cast(), PermissionOverwriteType::Role)
    }

    /// The channel's permission overwrite for the member `user`, if it has
    /// one. The overwrites of the member's roles count too; what the member
    /// may do in the end is what the cache's `permissions_in` answers.
    pub fn member_overwrite(&self, user: UserId) -> Option<&ChannelPermissionOverwrite> {
        self.overwrite(user.cast(), PermissionOverwriteType::Member)
    }

    fn overwrite(
        &self,
        id: Id<GenericMarker>,
        kind: PermissionOverwriteType,
    ) -> Option<&ChannelPermissionOverwrite> {
        let mut all = self.permission_overwrites.iter().flatten();
        all.find(|one| one.id == id && one.kind == kind)
    }

    /// Whether the channel has the same permission overwrites as `other`:
    /// for its category, whether it is "in sync" with it, as the client
    /// says. Their order does not matter, and an overwrite that allows and
    /// denies nothing counts as none.
    ///
    /// Channels in a guild's cache answer it with `is_in_sync` on the
    /// guild's structure.
    pub fn has_same_overwrites(&self, other: &Self) -> bool {
        // Only the overwrites that do something; one per role or member.
        fn list(channel: &GuildChannel) -> impl Iterator<Item = &ChannelPermissionOverwrite> {
            let all = channel.permission_overwrites.iter().flatten();
            all.filter(|one| !(one.allow | one.deny).is_empty())
        }
        list(self).count() == list(other).count()
            && list(self).all(|one| {
                list(other).any(|two| {
                    (one.id, one.kind, one.allow, one.deny)
                        == (two.id, two.kind, two.allow, two.deny)
                })
            })
    }

    /// The channel's mention, `<#id>`: a link to the channel. The same as
    /// [`ChannelId::mention`](crate::id::ChannelId::mention) on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildChannel;
    ///
    /// fn moved(channel: &GuildChannel) -> String {
    ///     format!("Let's continue in {}.", channel.mention())
    /// }
    /// # let _ = moved;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

/// A role in a guild: the short name of [`GuildRole`], and the name the
/// `rda` prelude exports.
///
/// Both names are the same type, so a role read from a slash option, the
/// cache or REST can be passed wherever the other name is written.
///
/// # Examples
///
/// ```
/// use rda_model::guild::Role;
///
/// fn describe(role: &Role) -> String {
///     let shown = if role.hoist { "shown apart" } else { "not shown apart" };
///     format!("{} ({}): {shown}", role.mention(), role.name)
/// }
/// # let _ = describe;
/// ```
pub type Role = GuildRole;

/// What every full member type has in common: the member's user ID,
/// roles, nickname, avatar, join time, boost and timeout, read the same way
/// whatever the member came from.
///
/// Discord and RDA hand members over in several shapes: [`GuildMember`]
/// from REST and events, the gateway's `GuildMemberAdd` and
/// `GuildMemberUpdate` payloads, the cache's
/// `CachedMember`, the `Member` of an interaction, and the member a
/// resolver returns. Each implements this trait, so a helper written
/// against `impl MemberData` takes any of them. Use it as such a bound, but do
/// not implement it: later versions add methods to it.
///
/// [`BasicGuildMember`] and the interaction's `ResolvedMember` do not:
/// they carry no user. The interaction's `Member` pairs them with their
/// user and implements it.
///
/// Every method has the same meaning as the field of the same name; the
/// `@everyone` role, which every member has, is never among
/// [`roles`](Self::roles).
///
/// # Examples
///
/// ```
/// use rda_model::guild::{GuildMember, MemberData};
/// use rda_model::id::RoleId;
///
/// /// Whether `member` may use the bot's moderator commands.
/// fn is_moderator(member: &impl MemberData, moderators: RoleId) -> bool {
///     member.has_role(moderators)
/// }
///
/// let member: GuildMember = serde_json::from_str(
///     r#"{"user": {"id": "80351110224678912", "username": "nelly", "discriminator": "0",
///         "global_name": "Nelly", "avatar": null}, "nick": null, "roles": ["41771983423143937"],
///         "joined_at": "2026-01-02T03:04:05.678+00:00", "deaf": false, "mute": false,
///         "flags": 0, "pending": false}"#,
/// )
/// .unwrap();
/// assert!(is_moderator(&member, RoleId::new(41771983423143937).unwrap()));
/// assert_eq!(member.display_name(), "Nelly");
/// ```
pub trait MemberData {
    /// The member's user ID: the ID of the user behind the membership,
    /// which is also how Discord identifies the member in a guild.
    fn id(&self) -> UserId;

    /// The IDs of the member's roles, in no particular order, without the
    /// `@everyone` role.
    fn roles(&self) -> &[RoleId];

    /// The member's nickname in the guild, if they set one.
    fn nick(&self) -> Option<&str>;

    /// When the member joined the guild; `None` for a member invited as a
    /// guest, and where Discord left it out.
    fn joined_at(&self) -> Option<Timestamp>;

    /// When the member's timeout ends; `None` (or a time in the past) when
    /// they are not timed out.
    fn communication_disabled_until(&self) -> Option<Timestamp>;

    /// The name the guild shows for the member: the nickname, otherwise
    /// the user's display name, otherwise their username. Borrowed where
    /// the member holds the text, owned where it is read from a shared
    /// user (the cache's members).
    fn display_name(&self) -> Cow<'_, str>;

    /// The hash of the avatar the member set for this guild; `None` when they
    /// show the one of their account. For a picture to show, use
    /// [`display_avatar_url`](Self::display_avatar_url).
    fn avatar(&self) -> Option<&ImageHash>;

    /// The URL of the avatar Discord displays for the member in the guild
    /// `guild`: their guild avatar, else their user avatar, else their
    /// default avatar. The guild ID is a parameter because a member does not
    /// carry it.
    fn display_avatar_url(&self, guild: GuildId) -> CdnUrl;

    /// Since when the member boosts the guild; `None` when they do not.
    fn premium_since(&self) -> Option<Timestamp>;

    /// Whether the member has yet to pass the guild's membership screening
    /// (its rules); until then they cannot write. `false` also where Discord
    /// left it out, as it may in an update of a member.
    fn is_pending(&self) -> bool;

    /// Whether the member has role `role`. Always `false` for the
    /// `@everyone` role ([`GuildId::everyone_role`]), which Discord never
    /// lists although every member has it.
    fn has_role(&self, role: RoleId) -> bool {
        self.roles().contains(&role)
    }

    /// Whether the member is timed out at `now`: their timeout ends after
    /// it. Pass the current time from the client's clock, a context's
    /// `now()` (a [`Timestamp`]) or a [`Wall`] time, so tests can control
    /// it; there is no global clock to read it from.
    fn is_timed_out(&self, now: impl Into<Wall>) -> bool {
        let now = now.into();
        self.communication_disabled_until()
            .is_some_and(|until| until.as_unix_millis() > now.as_unix_millis())
    }
}

/// Implements [`MemberData`] for a type with the fields of a member and its
/// `user`; the gateway module uses it for its member payloads.
macro_rules! member_data {
    ($($type:ty),*) => {$(
        impl $crate::guild::MemberData for $type {
            fn id(&self) -> $crate::id::UserId {
                self.user.id
            }

            fn roles(&self) -> &[$crate::id::RoleId] {
                &self.roles
            }

            fn nick(&self) -> Option<&str> {
                self.nick.as_deref()
            }

            fn joined_at(&self) -> Option<$crate::timestamp::Timestamp> {
                self.joined_at
            }

            fn communication_disabled_until(&self) -> Option<$crate::timestamp::Timestamp> {
                self.communication_disabled_until
            }

            fn display_name(&self) -> ::std::borrow::Cow<'_, str> {
                ::std::borrow::Cow::Borrowed(self.nick.as_deref().unwrap_or(self.user.display_name()))
            }

            fn avatar(&self) -> Option<&$crate::image_hash::ImageHash> {
                self.avatar.as_ref()
            }

            fn display_avatar_url(&self, guild: $crate::id::GuildId) -> $crate::cdn::CdnUrl {
                match &self.avatar {
                    Some(hash) => {
                        $crate::cdn::CdnUrl::guild_member_avatar(guild, self.user.id, hash)
                    }
                    None => self.user.display_avatar_url(),
                }
            }

            fn premium_since(&self) -> Option<$crate::timestamp::Timestamp> {
                self.premium_since
            }

            fn is_pending(&self) -> bool {
                // A `bool` in some of them, an `Option<bool>` in others.
                Option::<bool>::from(self.pending).unwrap_or_default()
            }
        }
    )*};
}

pub(crate) use member_data;

member_data!(GuildMember);

impl From<&GuildMember> for UserId {
    /// The ID of the member's user.
    fn from(member: &GuildMember) -> Self {
        member.user.id
    }
}

impl Mentionable for GuildMember {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl From<&GuildRole> for RoleId {
    /// The role's ID, so a role can stand where an ID is asked for.
    fn from(role: &GuildRole) -> Self {
        role.id
    }
}

impl Mentionable for GuildRole {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl From<&GuildChannel> for ChannelId {
    /// The channel's ID, so a channel can stand where an ID is asked for.
    fn from(channel: &GuildChannel) -> Self {
        channel.id
    }
}

impl Mentionable for GuildChannel {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl GuildChannel {
    /// Whether Discord hid the channel's name and details because the bot
    /// cannot view it. Only channels from the gateway are marked; do not
    /// guess from the name.
    pub fn is_obfuscated(&self) -> bool {
        self.flags
            .contains(crate::flags::ChannelFlags::CHANNEL_OBFUSCATED)
    }
}

impl AfkTimeout {
    /// The idle time as a `Duration`.
    ///
    /// ```
    /// use rda_model::guild::AfkTimeout;
    ///
    /// assert_eq!(AfkTimeout::FiveMinutes.duration().as_secs(), 300);
    /// ```
    pub fn duration(self) -> core::time::Duration {
        core::time::Duration::from_secs(u64::try_from(self.value()).unwrap_or(0))
    }
}

#[cfg(test)]
mod incident_and_role_tag_tests {
    use super::*;

    #[test]
    fn a_pause_holds_until_its_end() {
        let incidents: GuildIncidentsData = serde_json::from_str(
            r#"{"invites_disabled_until": "2023-09-01T14:48:02.222000+00:00", "dms_disabled_until": null}"#,
        )
        .unwrap();
        let end = incidents.invites_disabled_until.unwrap().as_unix_millis();
        assert!(incidents.invites_paused(Wall::from_unix_millis(end - 1)));
        assert!(!incidents.invites_paused(Wall::from_unix_millis(end)));
        assert!(!incidents.dms_paused(Wall::from_unix_millis(end - 1)));
    }

    #[test]
    fn role_tags_tell_whose_role_it_is() {
        let role = |tags: &str| -> GuildRole {
            serde_json::from_str(&format!(
                r#"{{"id":"5","name":"r","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":true,"mentionable":false,"flags":0{tags}}}"#
            ))
            .unwrap()
        };
        let bot = role(r#","tags":{"bot_id":"7"}"#);
        assert_eq!(bot.bot_id(), UserId::new(7));
        assert!(!bot.is_booster_role());
        let booster = role(r#","tags":{"premium_subscriber":null}"#);
        assert!(booster.is_booster_role());
        assert_eq!(booster.bot_id(), None);
        assert!(!role("").is_booster_role());
    }
}

#[cfg(test)]
mod role_color_tests {
    use super::*;

    #[test]
    fn black_is_no_color() {
        let white = RoleColors::solid(0xFF_FFFF);
        assert_eq!(white.primary(), Some(Color::WHITE));
        assert_eq!(RoleColors::solid(Color::BLACK), RoleColors::NONE);
        let to_black = RoleColors::gradient(Color::RED, 0);
        assert_eq!(to_black.primary(), Some(Color::RED));
        assert_eq!(to_black.secondary(), Some(Color::BLACK));
        assert_eq!(RoleColors::default(), RoleColors::NONE);
        assert!(!RoleColors::NONE.is_enhanced());
        assert!(RoleColors::NONE.allowed_in(&[]));
    }

    #[test]
    fn colors_from_discord_keep_the_holographic_preset() {
        let colors: GuildRoleColors = serde_json::from_str(
            r#"{"primary_color": 11127295, "secondary_color": 16759788, "tertiary_color": 16761760}"#,
        )
        .unwrap();
        assert_eq!(RoleColors::from(&colors), RoleColors::HOLOGRAPHIC);
        let unknown = [GuildFeature::from_value("SOMETHING_ELSE")];
        assert!(!RoleColors::HOLOGRAPHIC.allowed_in(&unknown));
    }
}

impl MyGuild {
    /// The URL of the guild's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::guild_icon(self.id, hash))
    }

    /// The URL of the guild's banner, or `None` if it has none.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::guild_banner(self.id, hash))
    }
}

impl GuildPreview {
    /// The URL of the guild's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::guild_icon(self.id, hash))
    }

    /// The URL of the guild's invite splash image, or `None` if it has none.
    pub fn splash_url(&self) -> Option<CdnUrl> {
        let hash = self.splash.as_ref()?;
        Some(CdnUrl::guild_splash(self.id, hash))
    }

    /// The URL of the guild's image in Server Discovery, or `None` if it has
    /// none.
    pub fn discovery_splash_url(&self) -> Option<CdnUrl> {
        let hash = self.discovery_splash.as_ref()?;
        Some(CdnUrl::guild_discovery_splash(self.id, hash))
    }
}

impl IntegrationApplication {
    /// The URL of the application's icon, or `None` if it has none.
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::application_icon(self.id, hash))
    }
}

impl PrivateGuildMember {
    /// The URL of the member's avatar in the guild, or `None` if they have
    /// none of their own there.
    pub fn avatar_url(&self, guild: GuildId) -> Option<CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(CdnUrl::guild_member_avatar(guild, self.user.id, hash))
    }

    /// The URL of the member's banner in the guild, or `None` if they have
    /// none of their own there.
    pub fn banner_url(&self, guild: GuildId) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::guild_member_banner(guild, self.user.id, hash))
    }

    /// The URL of the avatar Discord displays for the member in the guild:
    /// their avatar there, else the one of their account.
    pub fn display_avatar_url(&self, guild: GuildId) -> CdnUrl {
        self.avatar_url(guild)
            .unwrap_or_else(|| self.user.display_avatar_url())
    }

    /// The member's mention, `<@id>`.
    pub fn mention(&self) -> Mention {
        self.user.id.mention()
    }
}

impl From<&PrivateGuildMember> for UserId {
    /// The ID of the member's user.
    fn from(member: &PrivateGuildMember) -> Self {
        member.user.id
    }
}

impl Mentionable for PrivateGuildMember {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl Integration {
    /// The ID of the integration; `None` only for one of a kind this version
    /// of RDA does not know without a readable `id`.
    pub fn id(&self) -> Option<IntegrationId> {
        match self {
            Self::Discord(integration) => Some(integration.id),
            Self::ExternalConnection(integration) => Some(integration.id),
            Self::GuildSubscription(integration) => Some(integration.id),
            Self::Unknown { raw, .. } => raw.get("id")?.to_typed().ok(),
        }
    }

    /// What the integration connects: a Discord app, Twitch, YouTube or
    /// role subscriptions.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::{Integration, IntegrationType};
    ///
    /// let integration: Integration = serde_json::from_str(
    ///     r#"{"id": "5", "type": "guild_subscription", "name": "Tiers", "enabled": true,
    ///         "account": {"id": "1", "name": "Tiers"}}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(integration.kind(), &IntegrationType::GuildSubscription);
    /// assert_eq!(integration.name(), Some("Tiers"));
    /// ```
    pub fn kind(&self) -> &IntegrationType {
        match self {
            Self::Discord(integration) => &integration.kind,
            Self::ExternalConnection(integration) => &integration.kind,
            Self::GuildSubscription(integration) => &integration.kind,
            Self::Unknown { kind, .. } => kind,
        }
    }

    /// The name of the integration, if Discord sent it.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Discord(integration) => integration.name.as_deref(),
            Self::ExternalConnection(integration) => integration.name.as_deref(),
            Self::GuildSubscription(integration) => integration.name.as_deref(),
            Self::Unknown { raw, .. } => raw.get("name")?.as_str(),
        }
    }

    /// The user who added the integration, if Discord sent it. Role
    /// subscriptions have none.
    pub fn user(&self) -> Option<&User> {
        match self {
            Self::Discord(integration) => integration.user.as_ref(),
            Self::ExternalConnection(integration) => integration.user.as_ref(),
            Self::GuildSubscription(_) | Self::Unknown { .. } => None,
        }
    }
}
