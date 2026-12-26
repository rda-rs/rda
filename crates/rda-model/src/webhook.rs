//! Webhooks: webhooks.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::webhook::*;

use crate::id::{ApplicationId, ChannelId, GuildId, WebhookId};
use crate::user::User;

impl Webhook {
    /// The ID of the webhook; `None` only for one of a kind this version of RDA
    /// does not know without a readable `id`.
    pub fn id(&self) -> Option<WebhookId> {
        match self {
            Self::ApplicationIncoming(webhook) => Some(webhook.id),
            Self::ChannelFollower(webhook) => Some(webhook.id),
            Self::GuildIncoming(webhook) => Some(webhook.id),
            Self::Unknown { raw, .. } => raw.get("id")?.to_typed().ok(),
        }
    }

    /// The kind of the webhook: made by a user or an app to post messages,
    /// following an announcement channel, or the one of an app's
    /// interactions.
    pub fn kind(&self) -> WebhookType {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.kind,
            Self::ChannelFollower(webhook) => webhook.kind,
            Self::GuildIncoming(webhook) => webhook.kind,
            Self::Unknown { kind, .. } => *kind,
        }
    }

    /// The name the webhook's messages are shown with by default, if it has
    /// one.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.name.as_deref(),
            Self::ChannelFollower(webhook) => webhook.name.as_deref(),
            Self::GuildIncoming(webhook) => webhook.name.as_deref(),
            Self::Unknown { raw, .. } => raw.get("name")?.as_str(),
        }
    }

    /// The channel the webhook posts to, if Discord sent it.
    pub fn channel_id(&self) -> Option<ChannelId> {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.channel_id,
            Self::ChannelFollower(webhook) => webhook.channel_id,
            Self::GuildIncoming(webhook) => webhook.channel_id,
            Self::Unknown { raw, .. } => raw.get("channel_id")?.to_typed().ok(),
        }
    }

    /// The guild the webhook is in, if Discord sent it.
    pub fn guild_id(&self) -> Option<GuildId> {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.guild_id,
            Self::ChannelFollower(webhook) => webhook.guild_id,
            Self::GuildIncoming(webhook) => webhook.guild_id,
            Self::Unknown { raw, .. } => raw.get("guild_id")?.to_typed().ok(),
        }
    }

    /// The application that made the webhook; `None` when a user made it.
    /// Compare it with the ID of your own application to find the webhooks
    /// your bot can post with.
    pub fn application_id(&self) -> Option<ApplicationId> {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.application_id,
            Self::ChannelFollower(webhook) => webhook.application_id,
            Self::GuildIncoming(webhook) => webhook.application_id,
            Self::Unknown { raw, .. } => raw.get("application_id")?.to_typed().ok(),
        }
    }

    /// The user who made the webhook. Discord leaves it out when the webhook
    /// was fetched with its token.
    pub fn user(&self) -> Option<&User> {
        match self {
            Self::ApplicationIncoming(webhook) => webhook.user.as_ref(),
            Self::ChannelFollower(webhook) => webhook.user.as_ref(),
            Self::GuildIncoming(webhook) => webhook.user.as_ref(),
            Self::Unknown { .. } => None,
        }
    }

    /// The token that posts messages as the webhook. Only a webhook made to
    /// post messages has one, and Discord sends it only to those who may use
    /// it. Whoever knows the token can post, so keep it out of logs.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::webhook::Webhook;
    ///
    /// let webhook: Webhook = serde_json::from_str(
    ///     r#"{"id": "7", "type": 1, "name": "News", "avatar": null, "channel_id": "2",
    ///         "application_id": null, "token": "secret"}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(webhook.name(), Some("News"));
    /// assert_eq!(webhook.token(), Some("secret"));
    /// ```
    pub fn token(&self) -> Option<&str> {
        match self {
            Self::GuildIncoming(webhook) => webhook.token.as_deref(),
            _ => None,
        }
    }
}
