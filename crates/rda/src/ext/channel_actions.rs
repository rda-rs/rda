//! Smaller channel builders from [`ChannelIdExt`](super::ChannelIdExt):
//! removing a permission overwrite, following an announcement channel and
//! the status of a voice channel.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{FollowChannelRequest, UpdateVoiceChannelStatusRequest};
use rda_http::client::Http;
use rda_model::channel::ChannelFollower;
use rda_model::id::ChannelId;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::Gate;
use crate::error::{Error, Result};
use crate::helpers::overwrites::OverwriteTarget;

/// The removal of a permission overwrite, from
/// [`ChannelIdExt::delete_overwrite`](super::ChannelIdExt::delete_overwrite);
/// await it to remove it.
#[must_use = "nothing is removed until it is awaited"]
pub struct DeleteOverwrite {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    target: OverwriteTarget,
    reason: Option<String>,
}

impl DeleteOverwrite {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, target: OverwriteTarget) -> Self {
        Self {
            http,
            gate,
            channel,
            target,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteOverwrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteOverwrite")
            .field("channel", &self.channel)
            .field("target", &self.target)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteOverwrite {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Removes the overwrite.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Roles in the channel; otherwise when Discord rejects
    /// it.
    // discord: developers/resources/channel.mdx, "Delete Channel
    // Permission" (MANAGE_ROLES).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let required = ChannelAction::Require(Permissions::MANAGE_ROLES);
            self.gate.channel(self.channel, required)?;
            let mut request = self
                .http
                .api()
                .delete_channel_permission_overwrite(self.channel, self.target.id());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A subscription to an announcement channel, from
/// [`ChannelIdExt::follow`](super::ChannelIdExt::follow); await it for the
/// webhook Discord made in the receiving channel.
#[must_use = "nothing is followed until it is awaited"]
pub struct FollowChannel {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    target: ChannelId,
    reason: Option<String>,
}

impl FollowChannel {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, target: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            target,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for FollowChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FollowChannel")
            .field("channel", &self.channel)
            .field("target", &self.target)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for FollowChannel {
    type Output = Result<ChannelFollower>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Follows the channel.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Webhooks in the receiving channel; otherwise when
    /// Discord rejects it, for example because the followed channel is not
    /// an announcement channel.
    // discord: developers/resources/channel.mdx, "Follow Announcement
    // Channel" (MANAGE_WEBHOOKS in the target channel).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let required = ChannelAction::Require(Permissions::MANAGE_WEBHOOKS);
            self.gate.channel(self.target, required)?;
            let body = FollowChannelRequest::new(self.target);
            let mut request = self.http.api().follow_channel(self.channel, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A new status for a voice channel, from
/// [`ChannelIdExt::set_voice_status`](super::ChannelIdExt::set_voice_status);
/// await it to set it.
#[must_use = "nothing changes until it is awaited"]
pub struct SetVoiceStatus {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    status: String,
    reason: Option<String>,
}

impl SetVoiceStatus {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, status: String) -> Self {
        Self {
            http,
            gate,
            channel,
            status,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for SetVoiceStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetVoiceStatus")
            .field("channel", &self.channel)
            .field("status", &self.status)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SetVoiceStatus {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sets the status.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for more than 500
    /// characters; a `MissingPermissions` user error when the preflight
    /// knows the bot lacks Set Voice Channel Status; otherwise when Discord
    /// rejects it, for example because the bot is not connected to the
    /// channel and lacks Manage Channels.
    // discord: developers/resources/channel.mdx, "Set Voice Channel Status"
    // (up to 500 characters; `null` for none).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.status.chars().count() > 500 {
                return Err(Error::user(
                    "A voice channel status has at most 500 characters; shorten it.",
                ));
            }
            let required = ChannelAction::Require(Permissions::SET_VOICE_CHANNEL_STATUS);
            self.gate.channel(self.channel, required)?;
            let body = UpdateVoiceChannelStatusRequest::new();
            let api = self.http.api();
            let mut request = if self.status.is_empty() {
                // The request type cannot say `null`.
                api.update_voice_channel_status(self.channel, body)
                    .idempotent()
                    .json(&serde_json::json!({ "status": null }))
            } else {
                api.update_voice_channel_status(self.channel, body.status(self.status))
                    .idempotent()
            };
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
