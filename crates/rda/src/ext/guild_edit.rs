//! The guild settings builder from [`GuildIdExt::edit`](super::GuildIdExt::edit).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::GuildPatchRequestPartial;
use rda_http::client::Http;
use rda_model::flags::SystemChannelFlags;
use rda_model::guild::{
    AfkTimeout, Guild, GuildExplicitContentFilterType, GuildFeature, VerificationLevel,
};
use rda_model::id::{ChannelId, GuildId};
use rda_model::permissions::Permissions;
use rda_model::user::{Locale, UserNotificationSettings};

use super::Gate;
use super::image::{NO_LIMIT, data_uri};
use crate::error::{Error, Result};

/// A change to a guild's settings, from
/// [`GuildIdExt::edit`](super::GuildIdExt::edit); await it for the guild as
/// it is afterwards. Only what is set changes.
///
/// Low-level equivalent: [`Api::update_guild`](rda_http::client::Api::update_guild).
#[must_use = "nothing changes until it is awaited"]
pub struct EditGuild {
    http: Http,
    gate: Gate,
    guild: GuildId,
    body: GuildPatchRequestPartial,
    name: Option<String>,
    /// The images to set, with their names in messages.
    icon: Option<Vec<u8>>,
    banner: Option<Vec<u8>>,
    splash: Option<Vec<u8>>,
    discovery_splash: Option<Vec<u8>>,
    reason: Option<String>,
}

impl EditGuild {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            body: GuildPatchRequestPartial::new(),
            name: None,
            icon: None,
            banner: None,
            splash: None,
            discovery_splash: None,
            reason: None,
        }
    }

    /// Renames the guild (2 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Changes the description of a Community guild, shown on invites and
    /// in Server Discovery.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.body = self.body.description(description.into());
        self
    }

    /// Removes the description.
    pub fn clear_description(mut self) -> Self {
        self.body = self.body.clear_description();
        self
    }

    /// Sets the guild's icon: a PNG, JPEG or GIF, best at 1024x1024
    /// pixels. A GIF only moves with the `ANIMATED_ICON` feature.
    pub fn icon(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.icon = Some(image.into());
        self
    }

    /// Removes the icon.
    pub fn clear_icon(mut self) -> Self {
        self.icon = None;
        self.body = self.body.clear_icon();
        self
    }

    /// Sets the guild's banner: a 16:9 PNG or JPEG. Needs the
    /// `BANNER` feature, and `ANIMATED_BANNER` for a GIF.
    pub fn banner(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.banner = Some(image.into());
        self
    }

    /// Removes the banner.
    pub fn clear_banner(mut self) -> Self {
        self.banner = None;
        self.body = self.body.clear_banner();
        self
    }

    /// Sets the background of the guild's invites: a 16:9 PNG or
    /// JPEG. Needs the `INVITE_SPLASH` feature.
    pub fn splash(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.splash = Some(image.into());
        self
    }

    /// Removes the splash.
    pub fn clear_splash(mut self) -> Self {
        self.splash = None;
        self.body = self.body.clear_splash();
        self
    }

    /// Sets the guild's image in Server Discovery: a 16:9 PNG or JPEG.
    /// Needs the `DISCOVERABLE` feature.
    pub fn discovery_splash(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.discovery_splash = Some(image.into());
        self
    }

    /// Removes the image in Server Discovery.
    pub fn clear_discovery_splash(mut self) -> Self {
        self.discovery_splash = None;
        self.body = self.body.clear_discovery_splash();
        self
    }

    /// Replaces the guild's features. Only a few can be turned on and off,
    /// [`GuildFeature::Community`], [`GuildFeature::Discoverable`],
    /// [`GuildFeature::InvitesDisabled`] and
    /// [`GuildFeature::RaidAlertsDisabled`]; the first two need the
    /// Administrator permission.
    ///
    /// The list is the whole set, so start from the guild's current
    /// [`features`](Guild::features) and add or remove one:
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, guild: rda::model::guild::Guild) -> rda::Result {
    /// use rda::model::guild::GuildFeature;
    /// use rda::prelude::*;
    ///
    /// let mut features = guild.features.clone();
    /// features.push(GuildFeature::InvitesDisabled);
    /// guild.id.edit(&ctx).features(features).reason("Raid").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Mutable Guild Features".
    pub fn features(mut self, features: impl IntoIterator<Item = GuildFeature>) -> Self {
        let features = features
            .into_iter()
            .map(|feature| Some(feature.value().into()));
        self.body = self.body.features(features);
        self
    }

    /// Chooses the voice channel idle members are moved to after
    /// [`afk_timeout`](Self::afk_timeout).
    pub fn afk_channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.afk_channel_id(channel);
        self
    }

    /// Turns moving idle members off.
    pub fn clear_afk_channel(mut self) -> Self {
        self.body = self.body.clear_afk_channel_id();
        self
    }

    /// Chooses the text channel for Discord's own messages, such as
    /// member joins and boosts.
    pub fn system_channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.system_channel_id(channel);
        self
    }

    /// Chooses which of Discord's own messages the
    /// [`system_channel`](Self::system_channel) does *not* get: each flag
    /// turns one kind off, and an empty set turns all of them on.
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::model::flags::SystemChannelFlags;
    /// use rda::prelude::*;
    ///
    /// // No tips; joins and boosts are still announced.
    /// ctx.guild_id()?
    ///     .edit(&ctx)
    ///     .system_channel_flags(SystemChannelFlags::SUPPRESS_GUILD_REMINDER_NOTIFICATIONS)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn system_channel_flags(mut self, off: SystemChannelFlags) -> Self {
        self.body = self.body.system_channel_flags(off.into());
        self
    }

    /// Stops Discord's own messages.
    pub fn clear_system_channel(mut self) -> Self {
        self.body = self.body.clear_system_channel_id();
        self
    }

    /// Chooses the channel that shows the rules of a Community guild.
    pub fn rules_channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.rules_channel_id(channel);
        self
    }

    /// Chooses the channel where Discord sends notices to the
    /// moderators of a Community guild.
    pub fn updates_channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.public_updates_channel_id(channel);
        self
    }

    /// Chooses the channel where Discord sends safety alerts, such
    /// as raid warnings, to the moderators of a Community guild.
    pub fn alerts_channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.safety_alerts_channel_id(channel);
        self
    }

    /// Stops the safety alerts.
    pub fn clear_alerts_channel(mut self) -> Self {
        self.body = self.body.clear_safety_alerts_channel_id();
        self
    }

    /// How long members may be idle in voice before they are moved to the
    /// [`afk_channel`](Self::afk_channel). Discord allows only the times of
    /// [`AfkTimeout`].
    pub fn afk_timeout(mut self, value: AfkTimeout) -> Self {
        self.body = self.body.afk_timeout(value);
        self
    }

    /// What new members need before they can write, such as a verified email
    /// address.
    pub fn verification_level(mut self, value: VerificationLevel) -> Self {
        self.body = self.body.verification_level(value);
        self
    }

    /// Whose messages Discord scans for explicit media.
    pub fn explicit_content_filter(mut self, value: GuildExplicitContentFilterType) -> Self {
        self.body = self.body.explicit_content_filter(value);
        self
    }

    /// Whether members who did not choose are notified of every message or
    /// only of mentions.
    pub fn default_notifications(mut self, value: UserNotificationSettings) -> Self {
        self.body = self.body.default_message_notifications(value);
        self
    }

    /// The main language of a Community guild.
    pub fn preferred_locale(mut self, value: Locale) -> Self {
        self.body = self.body.preferred_locale(value);
        self
    }

    /// Whether the boost progress bar shows under the guild's name.
    pub fn boost_progress_bar(mut self, show: bool) -> Self {
        self.body = self.body.premium_progress_bar_enabled(show);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditGuild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditGuild")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("icon", &self.icon.as_ref().map(Vec::len))
            .field("banner", &self.banner.as_ref().map(Vec::len))
            .field("splash", &self.splash.as_ref().map(Vec::len))
            .field(
                "discovery_splash",
                &self.discovery_splash.as_ref().map(Vec::len),
            )
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditGuild {
    type Output = Result<Guild>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 100
    /// characters or an image in an unknown format; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects it, for example
    /// for an image the guild has no feature for.
    // discord: developers/resources/guild.mdx, "Modify Guild"
    // (MANAGE_GUILD) and "Guild Object" (the name has 2 to 100 characters).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = self.body;
            if let Some(name) = self.name {
                if !(2..=100).contains(&name.trim().chars().count()) {
                    return Err(Error::user(
                        "A server name has 2 to 100 characters; choose another one.",
                    ));
                }
                body = body.name(name);
            }
            if let Some(image) = self.icon {
                body = body.icon(data_uri(&image, NO_LIMIT, "server icon")?);
            }
            if let Some(image) = self.banner {
                body = body.banner(data_uri(&image, NO_LIMIT, "server banner")?);
            }
            if let Some(image) = self.splash {
                body = body.splash(data_uri(&image, NO_LIMIT, "invite background")?);
            }
            if let Some(image) = self.discovery_splash {
                body = body.discovery_splash(data_uri(&image, NO_LIMIT, "discovery image")?);
            }
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            let mut request = self.http.api().update_guild(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
