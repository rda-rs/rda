//! Editing a channel permission overwrite from
//! [`ChannelIdExt::edit_overwrite`]: read the current overwrite, merge the
//! edit with [`helpers::overwrites`] and send the result.
//!
//! [`ChannelIdExt::edit_overwrite`]: super::ChannelIdExt::edit_overwrite
//! [`helpers::overwrites`]: crate::helpers::overwrites

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::SetChannelPermissionOverwriteRequest;
use rda_http::client::Http;
use rda_model::channel::{Channel, ChannelPermissionOverwrite};
use rda_model::id::ChannelId;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::Gate;
use crate::error::{Error, Result};
use crate::helpers::overwrites::{MergedOverwrite, OverwriteEdit, OverwriteTarget};

/// An overwrite edit from [`ChannelIdExt::edit_overwrite`]; await it to
/// send.
///
/// Await it for the overwrite as it is afterwards, or `None` when it
/// allows and denies nothing and was removed (or never existed).
///
/// [`ChannelIdExt::edit_overwrite`]: super::ChannelIdExt::edit_overwrite
#[must_use = "nothing changes until it is awaited"]
pub struct EditOverwrite {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    target: OverwriteTarget,
    edit: OverwriteEdit,
    reason: Option<String>,
    /// The current allow and deny sets, when read from a cache; `None`
    /// inside means the target has no overwrite.
    current: Option<Option<(Permissions, Permissions)>>,
}

impl EditOverwrite {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        channel: ChannelId,
        target: OverwriteTarget,
        edit: OverwriteEdit,
    ) -> Self {
        Self {
            http,
            gate,
            channel,
            target,
            edit,
            reason: None,
            current: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Reads the current overwrite from `cache` now, instead of fetching
    /// the channel over REST when awaited. Saves a request, but an edit
    /// made since the cache last heard of the channel is lost: Discord
    /// replaces the whole overwrite. When the cache does not have the
    /// channel visible, it is fetched over REST.
    #[cfg(feature = "cache")]
    pub fn cached(mut self, cache: &rda_cache::Cache) -> Self {
        self.current = cache.guild_of_channel(self.channel).and_then(|guild| {
            let structure = cache.guild(guild)?.structure();
            let channel = structure.channel(self.channel)?.visible()?.clone();
            Some(find(
                channel.permission_overwrites.as_deref().unwrap_or_default(),
                self.target,
            ))
        });
        self
    }
}

/// The allow and deny sets of `target`'s overwrite in `overwrites`.
fn find(
    overwrites: &[ChannelPermissionOverwrite],
    target: OverwriteTarget,
) -> Option<(Permissions, Permissions)> {
    overwrites
        .iter()
        .find(|overwrite| overwrite.id == target.id() && overwrite.kind == target.kind())
        .map(|overwrite| (overwrite.allow, overwrite.deny))
}

impl fmt::Debug for EditOverwrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditOverwrite")
            .field("channel", &self.channel)
            .field("target", &self.target)
            .field("edit", &self.edit)
            .field("reason", &self.reason)
            .field("cached", &self.current.is_some())
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditOverwrite {
    type Output = Result<Option<MergedOverwrite>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Reads the overwrite (unless [`cached`]), merges the
    /// edit and sends the result: the whole overwrite with `PUT`, or a
    /// `DELETE` when it ends up empty. Nothing is sent when the overwrite
    /// does not change.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Roles in the channel; an internal error when the
    /// channel is not a guild channel (threads have no overwrites of their
    /// own); otherwise when a request fails.
    ///
    #[cfg_attr(feature = "cache", doc = "[`cached`]: Self::cached")]
    #[cfg_attr(not(feature = "cache"), doc = "[`cached`]: crate#feature-flags")]
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // discord: developers/resources/channel.mdx, "Edit Channel
            // Permissions" and "Delete Channel Permission" (MANAGE_ROLES)
            let required = ChannelAction::Require(Permissions::MANAGE_ROLES);
            self.gate.channel(self.channel, required)?;
            let current = match self.current {
                Some(current) => current,
                None => match self.http.api().get_channel(self.channel).await? {
                    Channel::Guild(channel) => find(
                        channel.permission_overwrites.as_deref().unwrap_or_default(),
                        self.target,
                    ),
                    _ => {
                        return Err(Error::internal(format!(
                            "channel {} has no permission overwrites; only guild channels \
                             other than threads have them",
                            self.channel
                        )));
                    }
                },
            };
            let (allow, deny) = current.unwrap_or_default();
            let merged = self.edit.apply(allow, deny);
            let unchanged =
                current.map_or(merged.is_empty(), |old| old == (merged.allow, merged.deny));
            if unchanged {
                return Ok((!merged.is_empty()).then_some(merged));
            }
            let reason = self.reason.as_deref();
            if merged.is_empty() {
                let mut request = self
                    .http
                    .api()
                    .delete_channel_permission_overwrite(self.channel, self.target.id());
                if let Some(reason) = reason {
                    request = request.reason(reason);
                }
                request.await?;
                return Ok(None);
            }
            let body = SetChannelPermissionOverwriteRequest::new()
                .allow(merged.allow)
                .deny(merged.deny)
                .kind(self.target.kind());
            let mut request = self.http.api().set_channel_permission_overwrite(
                self.channel,
                self.target.id(),
                body,
            );
            if let Some(reason) = reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(Some(merged))
        })
    }
}
