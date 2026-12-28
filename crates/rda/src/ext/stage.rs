//! Stage instance builders from [`ChannelIdExt`](super::ChannelIdExt):
//! starting, changing and ending the live stage of a stage channel; and who
//! speaks on it, from [`GuildIdExt`](super::GuildIdExt).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    CreateStageInstanceRequest, UpdateMyVoiceStateRequest, UpdateStageInstanceRequest,
    UpdateVoiceStateRequest,
};
use rda_http::client::Http;
use rda_model::channel::StageInstance;
use rda_model::id::{ChannelId, GuildId, ScheduledEventId, UserId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::timestamp::Timestamp;

use super::Gate;
use crate::error::{Error, Result};

// discord: developers/resources/stage-instance.mdx, "Stage Instance
// Structure": the topic has 1 to 120 characters.
const TOPIC_MAX: usize = limits::STAGE_TOPIC;

/// The permissions of a stage moderator.
// discord: developers/resources/stage-instance.mdx, "Definitions"
// (moderators have MANAGE_CHANNELS, MUTE_MEMBERS and MOVE_MEMBERS) and
// "Create Stage Instance", "Modify Stage Instance", "Delete Stage
// Instance" (each requires a moderator).
const MODERATOR: Permissions = Permissions::MANAGE_CHANNELS
    .union(Permissions::MUTE_MEMBERS)
    .union(Permissions::MOVE_MEMBERS);

/// Fails with a user error for a topic that is empty or longer than 120
/// characters.
fn check_topic(topic: &str) -> Result {
    if topic.is_empty() || topic.chars().count() > TOPIC_MAX {
        return Err(Error::user(
            "A stage topic has 1 to 120 characters; shorten it.",
        ));
    }
    Ok(())
}

/// A new stage instance, from
/// [`ChannelIdExt::create_stage_instance`](super::ChannelIdExt::create_stage_instance);
/// await it for the instance. The stage is visible to guild members only.
#[must_use = "the stage does not start until it is awaited"]
pub struct CreateStageInstance {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    topic: String,
    notify: bool,
    event: Option<ScheduledEventId>,
    reason: Option<String>,
}

impl CreateStageInstance {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, topic: String) -> Self {
        Self {
            http,
            gate,
            channel,
            topic,
            notify: false,
            event: None,
            reason: None,
        }
    }

    /// Notifies `@everyone` that the stage started. The notification is
    /// only sent when the bot has the Mention Everyone permission.
    pub fn notify_everyone(mut self) -> Self {
        self.notify = true;
        self
    }

    /// Links the stage to the guild scheduled event `event`.
    pub fn scheduled_event(mut self, event: ScheduledEventId) -> Self {
        self.event = Some(event);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateStageInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateStageInstance")
            .field("channel", &self.channel)
            .field("topic", &self.topic)
            .field("notify", &self.notify)
            .field("event", &self.event)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateStageInstance {
    type Output = Result<StageInstance>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Starts the stage.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a topic outside 1 to
    /// 120 characters; a `MissingPermissions` user error when the
    /// preflight knows the bot is not a moderator of the stage (Manage
    /// Channels, Mute Members and Move Members); otherwise when Discord
    /// rejects it, for example when the channel is not a stage channel or
    /// the stage is already live.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_topic(&self.topic)?;
            self.gate
                .channel(self.channel, ChannelAction::Require(MODERATOR))?;
            let mut body = CreateStageInstanceRequest::new(self.channel, self.topic);
            if self.notify {
                body = body.send_start_notification(true);
            }
            if let Some(event) = self.event {
                body = body.guild_scheduled_event_id(event);
            }
            let mut request = self.http.api().create_stage_instance(body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a live stage, from
/// [`ChannelIdExt::edit_stage_instance`](super::ChannelIdExt::edit_stage_instance);
/// await it for the instance as it is afterwards.
#[must_use = "nothing changes until it is awaited"]
pub struct EditStageInstance {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    topic: Option<String>,
    reason: Option<String>,
}

impl EditStageInstance {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            topic: None,
            reason: None,
        }
    }

    /// Changes the topic (1 to 120 characters).
    pub fn topic(mut self, topic: impl Into<String>) -> Self {
        self.topic = Some(topic.into());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditStageInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditStageInstance")
            .field("channel", &self.channel)
            .field("topic", &self.topic)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditStageInstance {
    type Output = Result<StageInstance>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a topic outside 1 to
    /// 120 characters; a `MissingPermissions` user error when the
    /// preflight knows the bot is not a moderator of the stage; otherwise
    /// when Discord rejects it, for example when the stage is not live.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateStageInstanceRequest::new();
            if let Some(topic) = self.topic {
                check_topic(&topic)?;
                body = body.topic(topic);
            }
            self.gate
                .channel(self.channel, ChannelAction::Require(MODERATOR))?;
            let mut request = self
                .http
                .api()
                .update_stage_instance(self.channel, body)
                .idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// The end of a live stage, from
/// [`ChannelIdExt::delete_stage_instance`](super::ChannelIdExt::delete_stage_instance);
/// await it to end the stage.
#[must_use = "the stage does not end until it is awaited"]
pub struct DeleteStageInstance {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    reason: Option<String>,
}

impl DeleteStageInstance {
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

impl fmt::Debug for DeleteStageInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteStageInstance")
            .field("channel", &self.channel)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteStageInstance {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Ends the stage.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// is not a moderator of the stage; otherwise when Discord rejects
    /// it, for example when the stage is not live.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate
                .channel(self.channel, ChannelAction::Require(MODERATOR))?;
            let mut request = self.http.api().delete_stage_instance(self.channel);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}

// The bot's permissions are not checked beforehand: they are those in the
// stage channel, which the caller does not name.
// discord: developers/resources/voice.mdx, "Modify User Voice State".
pub(super) fn set_speaker(
    http: Http,
    guild: GuildId,
    user: UserId,
    speaker: bool,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        let body = UpdateVoiceStateRequest::new().suppress(!speaker);
        Ok(http
            .api()
            .update_voice_state(guild, user, body)
            .idempotent()
            .await?)
    })
}

// discord: developers/resources/voice.mdx, "Modify Current User Voice State".
pub(super) fn set_my_speaker(
    http: Http,
    guild: GuildId,
    speaker: bool,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        let body = UpdateMyVoiceStateRequest::new().suppress(!speaker);
        Ok(http
            .api()
            .update_my_voice_state(guild, body)
            .idempotent()
            .await?)
    })
}

// discord: developers/resources/voice.mdx, "Modify Current User Voice State"
// (request_to_speak_timestamp: any present or future time, null to clear).
pub(super) fn request_to_speak(
    http: Http,
    guild: GuildId,
    request: bool,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        let mut body = UpdateMyVoiceStateRequest::new();
        body = if request {
            let now = Timestamp::from_unix_millis(http.clock().wall().as_unix_millis())
                .ok_or_else(|| Error::internal("the clock's time is out of range"))?;
            body.request_to_speak_timestamp(now)
        } else {
            body.clear_request_to_speak_timestamp()
        };
        Ok(http
            .api()
            .update_my_voice_state(guild, body)
            .idempotent()
            .await?)
    })
}
