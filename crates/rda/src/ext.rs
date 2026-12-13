//! Methods on Discord IDs: `channel_id.send(&ctx, "..")`,
//! `user_id.send(&ctx, "..")`. They are traits because the ID types come
//! from another crate; the [prelude](crate::prelude) brings them into
//! scope.
//!
//! The first argument is anything that can reach Discord ([`AsHttp`]): a
//! handler context or the [`Http`] client itself.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::CreatePrivateChannelRequest;
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::channel::DmChannel;
use rda_model::id::{ChannelId, UserId};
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
}

impl ChannelIdExt for ChannelId {
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage {
            http: via.as_http().clone(),
            to: To::Channel(self),
            reply: reply.into(),
        }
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
            let body = self.reply.into_message(None, false);
            Ok(self.http.create_message(channel, body).await?)
        })
    }
}
