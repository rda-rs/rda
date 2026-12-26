//! Copying a channel with its settings and permission overwrites, from
//! [`ChannelIdExt::clone_channel`](super::ChannelIdExt::clone_channel), and
//! giving a channel the overwrites of its category.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    ChannelPermissionOverwriteRequest, CreateGuildChannelRequest, CreateOrUpdateThreadTagRequest,
    UpdateGuildChannelRequestPartial,
};
use rda_http::client::Http;
use rda_model::channel::Channel;
use rda_model::flags::ChannelFlags;
use rda_model::guild::GuildChannel;
use rda_model::id::ChannelId;
use rda_model::message::ReactionEmoji;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::Gate;
use super::channels::{check_name, default_reaction};
use crate::error::{Error, Result};

/// A copy of a channel, from
/// [`ChannelIdExt::clone_channel`](super::ChannelIdExt::clone_channel);
/// await it for the new channel.
#[must_use = "no channel is created until it is awaited"]
pub struct CloneChannel {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    name: Option<String>,
    parent: Option<ChannelId>,
    reason: Option<String>,
}

impl CloneChannel {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            name: None,
            parent: None,
            reason: None,
        }
    }

    /// The name of the copy, 1 to 100 characters. Without it, the copy has
    /// the name of the original.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The category the copy goes into. Without it, the category of the
    /// original.
    pub fn parent(mut self, category: ChannelId) -> Self {
        self.parent = Some(category);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CloneChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloneChannel")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("parent", &self.parent)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// The channel flags a copy gets: `REQUIRE_TAG`,
/// `HIDE_MEDIA_DOWNLOAD_OPTIONS` and `IS_SPOILER_CHANNEL`. The others are
/// about one thread or set by Discord.
// discord: developers/resources/channel.mdx, "Channel Flags".
const COPIED_FLAGS: ChannelFlags = ChannelFlags::REQUIRE_TAG
    .union(ChannelFlags::HIDE_MEDIA_DOWNLOAD_OPTIONS)
    .union(ChannelFlags::IS_SPOILER_CHANNEL);

/// The permission overwrites of `channel`, to send for another one.
fn overwrites_of(
    channel: &GuildChannel,
) -> impl Iterator<Item = ChannelPermissionOverwriteRequest> + '_ {
    let overwrites = channel.permission_overwrites.iter().flatten();
    overwrites.map(|overwrite| {
        ChannelPermissionOverwriteRequest::new(overwrite.id)
            .kind(overwrite.kind)
            .allow(overwrite.allow)
            .deny(overwrite.deny)
    })
}

/// The request for a channel like `channel`.
fn copy_of(channel: &GuildChannel, name: String) -> CreateGuildChannelRequest {
    // Every setting of the original that the endpoint takes. `None` and an
    // empty value are left to Discord's defaults.
    macro_rules! copy {
        ($body:ident, $($field:ident),* $(,)?) => {
            $(if let Some(value) = channel.$field.clone() {
                $body = $body.$field(value);
            })*
        };
    }
    let mut body = CreateGuildChannelRequest::new(name)
        .kind(channel.kind)
        .position(channel.position);
    copy!(
        body,
        bitrate,
        default_auto_archive_duration,
        default_forum_layout,
        default_sort_order,
        default_tag_setting,
        default_thread_rate_limit_per_user,
        nsfw,
        parent_id,
        rate_limit_per_user,
        rtc_region,
        topic,
        user_limit,
        video_quality_mode,
    );
    if channel.permission_overwrites.is_some() {
        body = body.permission_overwrites(overwrites_of(channel));
    }
    if let Some(emoji) = &channel.default_reaction_emoji {
        let emoji = match (emoji.emoji_id, &emoji.emoji_name) {
            (Some(id), _) => Some(ReactionEmoji::from(id)),
            (None, Some(name)) => Some(ReactionEmoji::unicode(name.clone())),
            (None, None) => None,
        };
        if let Some(emoji) = emoji {
            body = body.default_reaction_emoji(default_reaction(&emoji));
        }
    }
    if let Some(tags) = &channel.available_tags {
        body = body.available_tags(tags.iter().map(|tag| {
            let mut request =
                CreateOrUpdateThreadTagRequest::new(tag.name.clone()).moderated(tag.moderated);
            if let Some(id) = tag.emoji_id {
                request = request.emoji_id(id);
            } else if let Some(name) = &tag.emoji_name {
                request = request.emoji_name(name.clone());
            }
            request
        }));
    }
    body
}

impl IntoFuture for CloneChannel {
    type Output = Result<GuildChannel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the original and creates the copy.
    ///
    /// # Errors
    ///
    /// A user error for a name that is empty or too long, or for a channel
    /// that is a thread or a direct message; a `MissingPermissions` user
    /// error when the preflight knows the bot lacks Manage Channels;
    /// otherwise when Discord rejects a request, for example because an
    /// overwrite holds a permission the bot does not have.
    // discord: developers/resources/guild.mdx, "Create Guild Channel"
    // (MANAGE_CHANNELS, X-Audit-Log-Reason).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if let Some(name) = &self.name {
                check_name(name)?;
            }
            let required = ChannelAction::Require(Permissions::MANAGE_CHANNELS);
            self.gate.channel(self.channel, required)?;
            let Channel::Guild(original) = self.http.api().get_channel(self.channel).await? else {
                return Err(Error::user(
                    "Only a server's channels can be copied, not threads or direct messages.",
                ));
            };
            let name = self.name.unwrap_or_else(|| original.name.to_string());
            let mut body = copy_of(&original, name);
            if let Some(parent) = self.parent {
                body = body.parent_id(parent);
            }
            let mut request = self
                .http
                .api()
                .create_guild_channel(original.guild_id, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            let copy = request.await?;
            let flags = original.flags & COPIED_FLAGS;
            if flags.is_empty() {
                return Ok(copy);
            }
            // The endpoint that creates a channel takes no flags.
            let body = UpdateGuildChannelRequestPartial::new().flags(copy.flags | flags);
            let mut request = self.http.api().update_channel(copy.id, body.into());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            match request.await {
                Ok(Channel::Guild(changed)) => Ok(changed),
                Ok(_) => Ok(copy),
                // An error would hide that the copy exists.
                Err(error) => {
                    tracing::warn!(channel = %copy.id, %error, "a copied channel did not get the flags of the original");
                    Ok(copy)
                }
            }
        })
    }
}

/// A change of a channel's permission overwrites to those of its category,
/// from [`ChannelIdExt::sync_overwrites`](super::ChannelIdExt::sync_overwrites);
/// await it for the channel as it is afterwards.
#[must_use = "nothing changes until it is awaited"]
pub struct SyncOverwrites {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    reason: Option<String>,
}

impl SyncOverwrites {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for SyncOverwrites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncOverwrites")
            .field("channel", &self.channel)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SyncOverwrites {
    type Output = Result<GuildChannel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the channel and its category, and changes the channel.
    ///
    /// # Errors
    ///
    /// A user error for a channel that is in no category, a thread or a
    /// direct message; a `MissingPermissions` user error when the preflight
    /// knows the bot lacks Manage Roles in the channel; otherwise when
    /// Discord rejects a request, for example because an overwrite holds a
    /// permission the bot does not have.
    // discord: developers/resources/channel.mdx, "Modify Channel" (changing
    // overwrites needs MANAGE_ROLES; X-Audit-Log-Reason).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let required = ChannelAction::Require(Permissions::MANAGE_ROLES);
            self.gate.channel(self.channel, required)?;
            let api = self.http.api();
            let category = match api.get_channel(self.channel).await? {
                Channel::Guild(channel) => channel.parent_id,
                _ => None,
            };
            let Some(category) = category else {
                return Err(Error::user(
                    "Only a channel in a category can take over its permissions.",
                ));
            };
            let Channel::Guild(category) = api.get_channel(category).await? else {
                return Err(Error::internal("the parent of a channel is no category"));
            };
            let body = UpdateGuildChannelRequestPartial::new()
                .permission_overwrites(overwrites_of(&category));
            let mut request = api.update_channel(self.channel, body.into());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            match request.await? {
                Channel::Guild(channel) => Ok(channel),
                _ => Err(Error::internal("a server's channel became something else")),
            }
        })
    }
}
