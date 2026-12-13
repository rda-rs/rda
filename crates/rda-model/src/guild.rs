//! Guilds: guilds (servers) and what belongs to them: roles, emojis, integrations, onboarding, widgets and moderation settings.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::guild::*;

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
