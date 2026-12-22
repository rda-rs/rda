//! Smaller guild requests from [`GuildIdExt`](super::GuildIdExt): members
//! per role, the vanity invite, the widget, integrations, the preview and
//! voice regions.

use std::collections::HashMap;
use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::UpdateGuildWidgetSettingsRequest;
use rda_http::client::Http;
use rda_model::guild::{GuildPreview, Integration, VanityUrl, WidgetSettings};
use rda_model::id::{ChannelId, GuildId, IntegrationId, RoleId};
use rda_model::permissions::Permissions;
use rda_model::voice::VoiceRegion;

use super::Gate;
use crate::error::Result;

// discord: developers/resources/guild.mdx, "Get Guild Role Member Counts"
// (no permission listed).
pub(super) fn role_member_counts(
    http: Http,
    guild: GuildId,
) -> BoxFuture<'static, Result<HashMap<RoleId, u64>>> {
    Box::pin(async move {
        let response = http.api().guild_role_member_counts(guild).await?;
        Ok(rda_model::json::from_slice(&mut response.bytes().to_vec())?)
    })
}

// discord: developers/resources/guild.mdx, "Get Guild Vanity URL"
// (MANAGE_GUILD).
pub(super) fn vanity_url(
    http: Http,
    gate: Gate,
    guild: GuildId,
) -> BoxFuture<'static, Result<VanityUrl>> {
    Box::pin(async move {
        gate.guild(guild, Permissions::MANAGE_GUILD)?;
        Ok(http.api().get_guild_vanity_url(guild).await?)
    })
}

// discord: developers/resources/guild.mdx, "Get Guild Widget Settings"
// (MANAGE_GUILD).
pub(super) fn widget(
    http: Http,
    gate: Gate,
    guild: GuildId,
) -> BoxFuture<'static, Result<WidgetSettings>> {
    Box::pin(async move {
        gate.guild(guild, Permissions::MANAGE_GUILD)?;
        Ok(http.api().get_guild_widget_settings(guild).await?)
    })
}

// discord: developers/resources/guild.mdx, "Get Guild Integrations"
// (MANAGE_GUILD, at most 50).
pub(super) fn integrations(
    http: Http,
    gate: Gate,
    guild: GuildId,
) -> BoxFuture<'static, Result<Vec<Integration>>> {
    Box::pin(async move {
        gate.guild(guild, Permissions::MANAGE_GUILD)?;
        Ok(http.api().list_guild_integrations(guild).await?)
    })
}

// discord: developers/resources/guild.mdx, "Get Guild Preview" (no
// permission; a guild the bot is not in must be discoverable).
pub(super) fn preview(http: Http, guild: GuildId) -> BoxFuture<'static, Result<GuildPreview>> {
    Box::pin(async move { Ok(http.api().get_guild_preview(guild).await?) })
}

// discord: developers/resources/guild.mdx, "Get Guild Voice Regions" (no
// permission listed).
pub(super) fn voice_regions(
    http: Http,
    guild: GuildId,
) -> BoxFuture<'static, Result<Vec<VoiceRegion>>> {
    Box::pin(async move { Ok(http.api().list_guild_voice_regions(guild).await?) })
}

/// A change to a guild's widget, from
/// [`GuildIdExt::edit_widget`](super::GuildIdExt::edit_widget); await it to
/// save it.
#[must_use = "nothing is changed until it is awaited"]
pub struct EditWidget {
    http: Http,
    gate: Gate,
    guild: GuildId,
    enabled: Option<bool>,
    channel: Option<Option<ChannelId>>,
    reason: Option<String>,
}

impl EditWidget {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            enabled: None,
            channel: None,
            reason: None,
        }
    }

    /// Whether websites can show the widget.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = Some(enabled);
        self
    }

    /// The channel the widget invites people to.
    pub fn channel(mut self, channel: ChannelId) -> Self {
        self.channel = Some(Some(channel));
        self
    }

    /// Takes the invite off the widget.
    pub fn clear_channel(mut self) -> Self {
        self.channel = Some(None);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditWidget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditWidget")
            .field("guild", &self.guild)
            .field("enabled", &self.enabled)
            .field("channel", &self.channel)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditWidget {
    type Output = Result<WidgetSettings>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Saves the change and returns the new settings.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects it.
    // discord: developers/resources/guild.mdx, "Modify Guild Widget"
    // (MANAGE_GUILD, X-Audit-Log-Reason).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            let mut body = UpdateGuildWidgetSettingsRequest::new();
            if let Some(enabled) = self.enabled {
                body = body.enabled(enabled);
            }
            body = match self.channel {
                Some(Some(channel)) => body.channel_id(channel),
                Some(None) => body.clear_channel_id(),
                None => body,
            };
            let mut request = self
                .http
                .api()
                .update_guild_widget_settings(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// The removal of an integration, from
/// [`GuildIdExt::delete_integration`](super::GuildIdExt::delete_integration);
/// await it to remove it.
#[must_use = "nothing is removed until it is awaited"]
pub struct DeleteIntegration {
    http: Http,
    gate: Gate,
    guild: GuildId,
    integration: IntegrationId,
    reason: Option<String>,
}

impl DeleteIntegration {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, integration: IntegrationId) -> Self {
        Self {
            http,
            gate,
            guild,
            integration,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteIntegration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteIntegration")
            .field("guild", &self.guild)
            .field("integration", &self.integration)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteIntegration {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Removes the integration.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects it.
    // discord: developers/resources/guild.mdx, "Delete Guild Integration"
    // (MANAGE_GUILD, X-Audit-Log-Reason).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            let mut request = self
                .http
                .api()
                .delete_guild_integration(self.guild, self.integration);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
