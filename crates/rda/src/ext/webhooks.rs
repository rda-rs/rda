//! Webhook creation from [`ChannelIdExt`](super::ChannelIdExt), changes
//! and deletion from [`WebhookIdExt`].

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{CreateWebhookRequest, UpdateWebhookRequest};
use rda_http::client::Http;
use rda_http::webhook::{WebhookCredentials, WebhookHttp};
use rda_model::id::{ChannelId, WebhookId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::webhook::{GuildIncomingWebhook, Webhook};

use super::image::image_data;
use super::{AsHttp, Gate};
use crate::error::{Error, Result};

// discord: developers/resources/webhook.mdx, "Create Webhook": a name of
// 1 to 80 characters without `clyde` or `discord` in any case.
const NAME_MAX: usize = limits::WEBHOOK_NAME;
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

impl CreateWebhook {
    /// Creates the webhook and gives a client to post with it, instead of the
    /// webhook itself: the same as
    /// [`WebhookHttp::with_http`] with its credentials.
    ///
    /// The webhook stays in the channel until it is deleted. Keep its
    /// [`WebhookCredentials`] and use it again, as a channel holds only a
    /// limited number of them.
    ///
    /// # Errors
    ///
    /// As when the builder is awaited.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
    /// let webhook = channel.create_webhook(&ctx, "Deploys").client().await?;
    /// webhook.send("Version 2 is out.").username("Release bot").await?;
    /// # Ok(()) }
    /// ```
    pub async fn client(self) -> Result<WebhookHttp> {
        let http = self.http.clone();
        let webhook = self.await?;
        let credentials = WebhookCredentials::try_from(&webhook)
            .map_err(|error| Error::internal(error.to_string()))?;
        Ok(WebhookHttp::with_http(&http, credentials))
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
                Some(image) => Some(image_data(image, AVATAR_MAX, "webhook avatar")?),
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

/// Fetches, edits and deletes a webhook through its ID, with the bot's token.
///
/// The [prelude](crate::prelude) brings it into scope. A webhook whose
/// token you have can post messages through
/// [`WebhookHttp`](rda_http::webhook::WebhookHttp), without the bot.
///
/// Only RDA implements this trait.
pub trait WebhookIdExt: crate::sealed::Sealed {
    /// Fetches the webhook: its name, channel and who made it, and its token
    /// when the bot's application made it. Needs the Manage Webhooks
    /// permission.
    ///
    /// Low-level equivalent: [`Api::get_webhook`](rda_http::client::Api::get_webhook).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10015) for a
    /// webhook that is gone, or the permission is missing.
    // discord: developers/resources/webhook.mdx, "Get Webhook".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Webhook>>;

    /// Changes the webhook: set its name, avatar or channel on the returned
    /// [`EditWebhook`], then await it for the webhook as it is afterwards.
    /// Needs the Manage Webhooks permission.
    ///
    /// Low-level equivalent: [`Api::update_webhook`](rda_http::client::Api::update_webhook).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, webhook: rda::model::id::WebhookId, alerts: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// webhook.edit(&ctx).name("Alerts").channel(alerts).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Modify Webhook".
    fn edit(self, via: &impl AsHttp) -> EditWebhook;

    /// Deletes the webhook for good; its token stops working. Set an audit
    /// log reason on the returned [`DeleteWebhook`], then await it. Needs
    /// the Manage Webhooks permission.
    ///
    /// Low-level equivalent: [`Api::delete_webhook`](rda_http::client::Api::delete_webhook).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, webhook: rda::model::id::WebhookId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// webhook.delete(&ctx).reason("Its token leaked").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Delete Webhook".
    fn delete(self, via: &impl AsHttp) -> DeleteWebhook;
}

impl WebhookIdExt for WebhookId {
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Webhook>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_webhook(self).await?) })
    }

    fn edit(self, via: &impl AsHttp) -> EditWebhook {
        EditWebhook {
            http: via.as_http().clone(),
            webhook: self,
            body: UpdateWebhookRequest::new(),
            name: None,
            avatar: None,
            reason: None,
        }
    }

    fn delete(self, via: &impl AsHttp) -> DeleteWebhook {
        DeleteWebhook {
            http: via.as_http().clone(),
            webhook: self,
            reason: None,
        }
    }
}

/// A change to a webhook, from [`WebhookIdExt::edit`]; await it for the
/// webhook as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditWebhook {
    http: Http,
    webhook: WebhookId,
    body: UpdateWebhookRequest,
    name: Option<String>,
    avatar: Option<Vec<u8>>,
    reason: Option<String>,
}

impl EditWebhook {
    /// Renames the webhook: 1 to 80 characters, without `clyde` or
    /// `discord`. Messages it already sent keep their name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the webhook's default avatar from the bytes of a PNG, JPEG or
    /// GIF file.
    pub fn avatar(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.avatar = Some(image.into());
        self
    }

    /// Removes the default avatar.
    pub fn clear_avatar(mut self) -> Self {
        self.avatar = None;
        self.body = self.body.clear_avatar();
        self
    }

    /// Moves the webhook to another channel of the same server; its URL
    /// stays the same.
    pub fn channel(mut self, channel: ChannelId) -> Self {
        self.body = self.body.channel_id(channel);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditWebhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditWebhook")
            .field("webhook", &self.webhook)
            .field("name", &self.name)
            .field("avatar", &self.avatar.as_ref().map(Vec::len))
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditWebhook {
    type Output = Result<Webhook>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name Discord refuses
    /// (see [`name`](EditWebhook::name)) or an avatar that is not an image
    /// file; otherwise when Discord rejects it, for example because the
    /// webhook is gone or the bot lacks Manage Webhooks.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = self.body;
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            if let Some(image) = &self.avatar {
                body = body.avatar(image_data(image, AVATAR_MAX, "webhook avatar")?);
            }
            let mut request = self
                .http
                .api()
                .update_webhook(self.webhook, body)
                .idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// The deletion of a webhook, from [`WebhookIdExt::delete`].
#[must_use = "the webhook is not deleted until it is awaited"]
#[derive(Debug)]
pub struct DeleteWebhook {
    http: Http,
    webhook: WebhookId,
    reason: Option<String>,
}

impl DeleteWebhook {
    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl IntoFuture for DeleteWebhook {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the webhook.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example because the webhook is gone or
    /// the bot lacks Manage Webhooks.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self.http.api().delete_webhook(self.webhook);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
