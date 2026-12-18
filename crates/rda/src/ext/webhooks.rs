//! Webhook creation from [`ChannelIdExt`](super::ChannelIdExt).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::CreateWebhookRequest;
use rda_http::client::Http;
use rda_model::id::ChannelId;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::webhook::GuildIncomingWebhook;

use super::Gate;
use super::image::data_uri;
use crate::error::{Error, Result};

// discord: developers/resources/webhook.mdx, "Create Webhook": a name of
// 1 to 80 characters without `clyde` or `discord` in any case.
const NAME_MAX: usize = 80;
const NAME_FORBIDDEN: [&str; 2] = ["clyde", "discord"];
/// Discord documents no size limit for webhook avatars and refuses one
/// that is too large itself; this only stops an obviously wrong file.
const AVATAR_MAX: usize = 10 * 1024 * 1024;

/// Fails with a user error for a webhook name Discord refuses.
fn check_name(name: &str) -> Result {
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(Error::user(
            "A webhook name has 1 to 80 characters; choose another one.",
        ));
    }
    let lower = name.to_lowercase();
    if NAME_FORBIDDEN.iter().any(|word| lower.contains(word)) {
        return Err(Error::user(
            "A webhook name cannot contain \"clyde\" or \"discord\"; choose another one.",
        ));
    }
    Ok(())
}

/// A new webhook in a channel, from
/// [`ChannelIdExt::create_webhook`](super::ChannelIdExt::create_webhook);
/// await it for the webhook, whose token posts to the channel.
#[must_use = "no webhook is created until it is awaited"]
pub struct CreateWebhook {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    name: String,
    avatar: Option<Vec<u8>>,
    reason: Option<String>,
}

impl CreateWebhook {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, name: String) -> Self {
        Self {
            http,
            gate,
            channel,
            name,
            avatar: None,
            reason: None,
        }
    }

    /// The webhook's default avatar: the bytes of a PNG, JPEG or GIF
    /// file. Its type is read from its first bytes.
    pub fn avatar(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.avatar = Some(image.into());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateWebhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateWebhook")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("avatar", &self.avatar.as_ref().map(Vec::len))
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateWebhook {
    type Output = Result<GuildIncomingWebhook>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the webhook.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty,
    /// longer than 80 characters or contains `clyde` or `discord`, or an
    /// avatar that is not an image file; a `MissingPermissions` user
    /// error when the preflight knows the bot lacks Manage Webhooks in
    /// the channel; otherwise when Discord rejects it, for example at the
    /// channel's webhook limit.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let avatar = match &self.avatar {
                Some(image) => Some(data_uri(image, AVATAR_MAX, "webhook avatar")?),
                None => None,
            };
            // discord: developers/resources/webhook.mdx, "Create Webhook"
            // (MANAGE_WEBHOOKS, X-Audit-Log-Reason).
            let required = ChannelAction::Require(Permissions::MANAGE_WEBHOOKS);
            self.gate.channel(self.channel, required)?;
            let mut body = CreateWebhookRequest::new(self.name);
            if let Some(avatar) = avatar {
                body = body.avatar(avatar);
            }
            let mut request = self.http.api().create_webhook(self.channel, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
