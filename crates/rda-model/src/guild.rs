//! Guilds: guilds (servers) and what belongs to them: roles, emojis, integrations, onboarding, widgets and moderation settings.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::guild::*;

use crate::cdn::CdnUrl;
use crate::id::GuildId;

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

impl Guild {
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

impl Emoji {
    /// The URL of the custom emoji's image. Animated emojis are requested as
    /// animated WebP unless [`force_static`](CdnUrl::force_static) is called.
    pub fn url(&self) -> CdnUrl {
        CdnUrl::custom_emoji(self.id, self.animated)
    }
}

impl GuildRole {
    /// The URL of the role's icon image, or `None` if it has none (a role may
    /// show a unicode emoji instead, see `unicode_emoji`).
    pub fn icon_url(&self) -> Option<CdnUrl> {
        let hash = self.icon.as_ref()?;
        Some(CdnUrl::role_icon(self.id, hash))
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
