//! The request that sends a message.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{CreateDmRequest, MessageReferenceRequest};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::error::codes;
use rda_model::channel::DmChannel;
use rda_model::id::{ChannelId, MessageId, UserId};
use rda_model::message::Message;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::{AsHttp, Gate, outgoing_of, run_outgoing};
use crate::error::{Error, Result};
use crate::middleware::{Chain, OutgoingKind, point};

#[derive(Clone, Copy, Debug)]
pub(super) enum To {
    Channel(ChannelId),
    User(UserId),
}

/// A new message, from [`ChannelIdExt::send`], [`UserIdExt::send`] or
/// [`MessageExt::reply_to`]. Await it to send.
///
/// [`ChannelIdExt::send`]: super::ChannelIdExt::send
/// [`UserIdExt::send`]: super::UserIdExt::send
/// [`MessageExt::reply_to`]: super::MessageExt::reply_to
#[must_use = "a message is sent only when it is awaited"]
pub struct SendMessage {
    http: Http,
    outgoing: Option<Chain<point::Outgoing>>,
    gate: Gate,
    to: To,
    /// The message this one replies to.
    answers: Option<MessageId>,
    ping_reply: bool,
    reply: Reply,
}

impl SendMessage {
    pub(super) fn new(via: &impl AsHttp, to: To, reply: Reply) -> Self {
        Self {
            http: via.as_http().clone(),
            outgoing: outgoing_of(via),
            gate: Gate::of(via),
            to,
            answers: None,
            ping_reply: false,
            reply,
        }
    }

    /// Makes it a reply to `message`.
    pub(super) fn answering(mut self, message: MessageId) -> Self {
        self.answers = Some(message);
        self
    }

    /// Lets a reply ([`MessageExt::reply_to`]) ping the author of the
    /// message it answers; by default it does not. It changes nothing for
    /// a message that is not a reply.
    ///
    /// [`MessageExt::reply_to`]: super::MessageExt::reply_to
    pub fn ping_reply(self) -> Self {
        self.ping_reply_if(true)
    }

    /// Lets a reply ping the author of the message it answers if
    /// `condition` is true and leaves them unpinged if it is false; see
    /// [`ping_reply`](Self::ping_reply).
    pub fn ping_reply_if(mut self, condition: bool) -> Self {
        self.ping_reply = condition;
        self
    }

    /// Changes the message with `change`, for example to add a file to a
    /// text: `channel.send(&ctx, "Here it is.").with(|reply|
    /// reply.file(upload))`.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply) -> Self {
        self.reply = change(self.reply);
        self
    }
}

impl fmt::Debug for SendMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendMessage")
            .field("to", &self.to)
            .field("answers", &self.answers)
            .field("reply", &self.reply)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SendMessage {
    type Output = Result<Message>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the message.
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the
    /// message (nothing is sent then); a validation error when the message
    /// breaks one of Discord's limits; a
    /// [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// user error when the [preflight](super#permission-preflight) knows the
    /// bot cannot send in the channel (View Channel and Send Messages, or
    /// Send Messages In Threads in a thread, Send Polls for a message
    /// with a [poll](Reply::poll), Send Voice Messages for a
    /// [voice message](Reply::voice_message), and Read Message History for
    /// a reply to a message); otherwise when Discord rejects it:
    /// missing permissions in the channel, or a user who does not accept
    /// DMs. After a network error or a server error the message is tried
    /// again: Discord posts it once, by its [nonce](Reply::nonce), or by one
    /// it gets if it has none. With
    /// [`without_message_nonces`](rda_http::client::HttpBuilder::without_message_nonces)
    /// a message without a nonce is not, since it may have arrived.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut reply = run_outgoing(
                self.outgoing.as_ref(),
                OutgoingKind::ChannelMessage,
                self.reply,
            )
            .await?;
            reply.validate_new_for(&self.http)?;
            let channel = match self.to {
                To::Channel(channel) => {
                    self.gate.channel(channel, ChannelAction::SendMessage)?;
                    if reply.has_poll() {
                        // discord: developers/topics/permissions.mdx,
                        // "Bitwise Permission Flags" (SEND_POLLS).
                        let required = ChannelAction::Require(Permissions::SEND_POLLS);
                        self.gate.channel(channel, required)?;
                    }
                    if reply.is_voice_message() {
                        // discord: developers/topics/permissions.mdx,
                        // "Bitwise Permission Flags" (SEND_VOICE_MESSAGES).
                        let required = ChannelAction::Require(Permissions::SEND_VOICE_MESSAGES);
                        self.gate.channel(channel, required)?;
                    }
                    if self.answers.is_some() {
                        // discord: developers/resources/message.mdx, "Create
                        // Message", "Limitations".
                        let required = ChannelAction::Require(Permissions::READ_MESSAGE_HISTORY);
                        self.gate.channel(channel, required)?;
                    }
                    channel
                }
                To::User(user) => dm_channel(&self.http, user).await?,
            };
            let files = reply.take_files();
            let reply = repeatable(&self.http, reply);
            let safe_to_repeat = reply.has_nonce();
            let reference = self
                .answers
                .map(|message| MessageReferenceRequest::new(message).fail_if_not_exists(false));
            let body = reply.into_message(reference, self.ping_reply);
            let create = |channel, body| {
                self.http
                    .api()
                    .create_message(channel, body)
                    .files(&files)
                    .idempotent_if(safe_to_repeat)
            };
            let To::User(user) = self.to else {
                return Ok(create(channel, body).await?);
            };
            match create(channel, body.clone()).await {
                // The remembered channel is no longer the DM with the user.
                Err(error) if error.code() == Some(codes::UNKNOWN_CHANNEL) => {
                    self.http.dm_channels().remove(user);
                    let channel = dm_channel(&self.http, user).await?;
                    Ok(create(channel, body).await?)
                }
                sent => Ok(sent?),
            }
        })
    }
}

/// The new channel message `reply` with a nonce, unless the client makes
/// none, so that sending it twice posts it once.
pub(crate) fn repeatable(http: &Http, reply: Reply) -> Reply {
    if http.message_nonces() {
        reply.random_nonce()
    } else {
        reply
    }
}

/// The bot's DM channel with `user`: the one the client remembers, else the
/// one Discord opens.
async fn dm_channel(http: &Http, user: UserId) -> Result<ChannelId> {
    if let Some(channel) = http.dm_channels().get(user) {
        return Ok(channel);
    }
    let body = CreateDmRequest::new().recipient_id(user);
    // discord: developers/resources/user.mdx, "Create DM": a channel that
    // exists already is returned.
    let DmChannel::Dm(dm) = http.api().create_dm(body).idempotent().await? else {
        return Err(Error::internal(
            "Discord answered a DM request with a channel that is not a DM",
        ));
    };
    http.dm_channels().insert(user, dm.id);
    Ok(dm.id)
}
