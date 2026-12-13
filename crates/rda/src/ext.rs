//! Methods on Discord IDs and messages: `channel_id.send(&ctx, "..")`,
//! `user_id.send(&ctx, "..")`, `message.edit(&ctx, "..")`. They are traits
//! because the types come from another crate; the
//! [prelude](crate::prelude) brings them into scope.
//!
//! The first argument is anything that can reach Discord ([`AsHttp`]): a
//! handler context or the [`Http`] client itself.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    BulkDeleteMessagesRequest, CreatePrivateChannelRequest, CreateTextThreadWithMessageRequest,
    MessageEditRequestPartial,
};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::channel::{DmChannel, Thread};
use rda_model::id::{ChannelId, MessageId, UserId};
use rda_model::message::Message;

use crate::error::{Error, Result};
use crate::event::EventCtx;
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;

/// Something that can reach Discord: a handler context or the [`Http`]
/// client.
pub trait AsHttp {
    /// The REST client.
    fn as_http(&self) -> &Http;
}

impl AsHttp for Http {
    fn as_http(&self) -> &Http {
        self
    }
}

impl AsHttp for Ctx {
    fn as_http(&self) -> &Http {
        self.http()
    }
}

impl AsHttp for ComponentCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }
}

impl AsHttp for ModalCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }
}

impl AsHttp for AutocompleteCtx {
    fn as_http(&self) -> &Http {
        self.interaction().responder.http()
    }
}

impl AsHttp for EventCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }
}

/// Methods on [`ChannelId`].
pub trait ChannelIdExt {
    /// Sends a new message to the channel. Like every outgoing message it
    /// pings nobody unless the [`Reply`] says so. Await it for the sent
    /// message.
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;

    /// Deletes `messages` from the channel, with as few requests as
    /// possible: repeated IDs are dropped, a single message is deleted on
    /// its own, and more are deleted in bulk 100 at a time. Needs the
    /// Manage Messages permission.
    ///
    /// Discord deletes nothing in bulk that is older than two weeks: a
    /// batch with such a message fails as a whole, so leave old messages
    /// out (a message ID's [`created_at`](rda_model::id::Id::created_at)
    /// tells its age) or delete them one by one.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request; batches before it stay deleted.
    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BoxFuture<'static, Result>;
}

// discord: developers/resources/message.mdx, "Bulk Delete Messages": 2 to
// 100 IDs per request, no duplicates, none older than two weeks.
const BULK_DELETE_MAX: usize = 100;

impl ChannelIdExt for ChannelId {
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage {
            http: via.as_http().clone(),
            to: To::Channel(self),
            reply: reply.into(),
        }
    }

    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        let mut seen = std::collections::HashSet::new();
        let messages: Vec<MessageId> = messages.into_iter().filter(|id| seen.insert(*id)).collect();
        Box::pin(async move {
            for batch in messages.chunks(BULK_DELETE_MAX) {
                match batch {
                    [single] => http.delete_message(self, *single).await?,
                    _ => {
                        let body = BulkDeleteMessagesRequest::new(batch.iter().map(|id| id.cast()));
                        http.bulk_delete_messages(self, body).await?;
                    }
                }
            }
            Ok(())
        })
    }
}

/// Methods on [`UserId`].
pub trait UserIdExt {
    /// Sends the user a direct message, opening the DM channel first.
    /// Fails when the user does not accept DMs from the bot (Discord's
    /// error 50007), which is common: handle that error rather than
    /// relying on DMs.
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;
}

impl UserIdExt for UserId {
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage {
            http: via.as_http().clone(),
            to: To::User(self),
            reply: reply.into(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum To {
    Channel(ChannelId),
    User(UserId),
}

/// A new message, from [`ChannelIdExt::send`] or [`UserIdExt::send`].
/// Await it to send.
#[must_use = "a message is sent only when it is awaited"]
pub struct SendMessage {
    http: Http,
    to: To,
    reply: Reply,
}

impl fmt::Debug for SendMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendMessage")
            .field("to", &self.to)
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
    /// When Discord rejects it: missing permissions in the channel, or a
    /// user who does not accept DMs.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let channel = match self.to {
                To::Channel(channel) => channel,
                To::User(user) => {
                    let body = CreatePrivateChannelRequest::new().recipient_id(user.cast());
                    match self.http.create_dm(body).await? {
                        DmChannel::Dm(dm) => dm.id,
                        _ => {
                            return Err(Error::internal(
                                "Discord answered a DM request with a channel that is not a DM",
                            ));
                        }
                    }
                }
            };
            let mut reply = self.reply;
            reply.validate()?;
            let files = reply.take_files();
            let body = reply.into_message(None, false);
            Ok(self
                .http
                .create_message(channel, body)
                .files(&files)
                .await?)
        })
    }
}

/// Methods on a [`Message`], such as one [`ChannelIdExt::send`] returned.
pub trait MessageExt {
    /// Edits the message; only what `reply` sets changes. The bot can edit
    /// only its own messages. Files in `reply` replace the message's
    /// attachments; without files they are kept.
    ///
    /// # Errors
    ///
    /// When Discord rejects the edit, for example on another user's message.
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Deletes the message. Deleting another user's message needs the
    /// Manage Messages permission in the channel.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    fn delete(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Reacts to the message with `emoji`: a Unicode emoji such as `"👍"`,
    /// or a custom one as `"name:id"`.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, or missing the Add
    /// Reactions or Read Message History permission.
    fn react(&self, via: &impl AsHttp, emoji: &str) -> BoxFuture<'static, Result>;

    /// Removes the bot's own `emoji` reaction (same format as
    /// [`react`](Self::react)).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for an unknown emoji.
    fn unreact(&self, via: &impl AsHttp, emoji: &str) -> BoxFuture<'static, Result>;

    /// Removes every reaction from the message, or with `Some(emoji)` only
    /// that emoji's. Needs the Manage Messages permission.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    fn clear_reactions(&self, via: &impl AsHttp, emoji: Option<&str>)
    -> BoxFuture<'static, Result>;

    /// Pins the message in its channel. Needs the Pin Messages permission.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: missing the permission, or the channel
    /// already has the most pins Discord allows.
    fn pin(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Unpins the message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without the Pin Messages
    /// permission.
    fn unpin(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Publishes a message in an announcement channel to the channels that
    /// follow it. Returns the published message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: not an announcement channel, already
    /// published, or missing permissions (Send Messages for the bot's own
    /// messages, Manage Messages for others').
    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>>;

    /// Starts a thread named `name` from the message (1 to 100 characters).
    /// Returns the new thread.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: the message already has a thread, the name
    /// is too long, or the Create Public Threads permission is missing.
    fn start_thread(&self, via: &impl AsHttp, name: &str) -> BoxFuture<'static, Result<Thread>>;

    /// Hides (`true`) or shows again (`false`) the link previews of the
    /// message. On another user's message this needs the Manage Messages
    /// permission. Returns the edited message.
    ///
    /// # Errors
    ///
    /// When Discord rejects the edit, for example without that permission.
    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>>;
}

// discord: developers/resources/message.mdx, "Message Flags".
const SUPPRESS_EMBEDS: i64 = 1 << 2;
// discord: developers/resources/message.mdx, "Edit Message": only these
// flags can be set on an edit.
const EDITABLE_FLAGS: i64 = (1 << 2) | (1 << 12) | (1 << 13) | (1 << 15);

impl MessageExt for Message {
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>> {
        edit_message(
            via.as_http().clone(),
            self.channel_id,
            self.id,
            reply.into(),
        )
    }

    fn delete(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        delete_message(via.as_http().clone(), self.channel_id, self.id)
    }

    fn react(&self, via: &impl AsHttp, emoji: &str) -> BoxFuture<'static, Result> {
        react(
            via.as_http().clone(),
            self.channel_id,
            self.id,
            emoji.to_owned(),
        )
    }

    fn unreact(&self, via: &impl AsHttp, emoji: &str) -> BoxFuture<'static, Result> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        let emoji = emoji.to_owned();
        Box::pin(async move {
            Ok(http
                .delete_my_message_reaction(channel, message, &emoji)
                .await?)
        })
    }

    fn clear_reactions(
        &self,
        via: &impl AsHttp,
        emoji: Option<&str>,
    ) -> BoxFuture<'static, Result> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        let emoji = emoji.map(str::to_owned);
        Box::pin(async move {
            match emoji {
                Some(emoji) => {
                    http.delete_all_message_reactions_by_emoji(channel, message, &emoji)
                        .await?
                }
                None => http.delete_all_message_reactions(channel, message).await?,
            }
            Ok(())
        })
    }

    fn pin(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        Box::pin(async move { Ok(http.create_pin(channel, message).await?) })
    }

    fn unpin(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        Box::pin(async move { Ok(http.delete_pin(channel, message).await?) })
    }

    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        Box::pin(async move { Ok(http.crosspost_message(channel, message).await?) })
    }

    fn start_thread(&self, via: &impl AsHttp, name: &str) -> BoxFuture<'static, Result<Thread>> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        let body = CreateTextThreadWithMessageRequest::new(name.to_owned());
        Box::pin(async move {
            Ok(http
                .create_thread_from_message(channel, message, body)
                .await?)
        })
    }

    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>> {
        let (http, channel, message) = (via.as_http().clone(), self.channel_id, self.id);
        let kept = self.flags & EDITABLE_FLAGS & !SUPPRESS_EMBEDS;
        let flags = if suppress {
            kept | SUPPRESS_EMBEDS
        } else {
            kept
        };
        let body = MessageEditRequestPartial::new().flags(flags);
        Box::pin(async move { Ok(http.update_message(channel, message, body).await?) })
    }
}

pub(crate) fn edit_message(
    http: Http,
    channel: ChannelId,
    message: MessageId,
    reply: Reply,
) -> BoxFuture<'static, Result<Message>> {
    Box::pin(async move {
        let mut reply = reply;
        reply.validate()?;
        let files = reply.take_files();
        Ok(http
            .update_message(channel, message, reply.into())
            .files(&files)
            .await?)
    })
}

pub(crate) fn delete_message(
    http: Http,
    channel: ChannelId,
    message: MessageId,
) -> BoxFuture<'static, Result> {
    Box::pin(async move { Ok(http.delete_message(channel, message).await?) })
}

pub(crate) fn react(
    http: Http,
    channel: ChannelId,
    message: MessageId,
    emoji: String,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        Ok(http
            .add_my_message_reaction(channel, message, &emoji)
            .await?)
    })
}
