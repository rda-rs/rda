//! A new message, and the answer to it.

use std::ops::Deref;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_gateway::dispatch::Shared;
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::gateway::{DispatchEvent, EventKind};

use super::Event;
use super::sealed::EventImpl;
use crate::error::{Error, Result};
use crate::middleware::{Chain, point};

/// A message was sent (`MESSAGE_CREATE`). Derefs to Discord's payload.
///
/// Without the privileged `MESSAGE_CONTENT` intent, `content`, `embeds`,
/// `attachments` and `components` are empty except in DMs, in messages that
/// mention the bot and in the bot's own messages.
///
/// Answer it with [`reply`](Self::reply):
///
/// ```ignore
/// if message.content == "!ping" {
///     message.reply("Pong!").await?;
/// }
/// ```
///
/// React to it, delete it, pin it and so on with
/// [`MessageExt`](crate::ext::MessageExt), as on any other message: take
/// an [`EventCtx`] next to the event and pass it, so the client's
/// permission preflight and outgoing middleware apply:
///
/// ```ignore
/// .on(async |message: MessageCreate, ctx: EventCtx| {
///     message.react(&ctx, "👋").await?;
///     Ok(())
/// })
/// ```
///
/// [`EventCtx`]: super::EventCtx
#[derive(Clone, Debug)]
pub struct MessageCreate {
    payload: Arc<rda_model::gateway::MessageCreate>,
    /// Weak, so a kept event does not hold the stopped client up.
    http: Option<rda_http::client::WeakHttp>,
    /// The client's outgoing middleware, for [`reply`](Self::reply);
    /// `None` when there are none.
    outgoing: Option<Chain<point::Outgoing>>,
}

impl MessageCreate {
    /// Discord's payload.
    pub fn payload(&self) -> &rda_model::gateway::MessageCreate {
        &self.payload
    }

    /// Discord's payload, shared.
    pub fn into_payload(self) -> Arc<rda_model::gateway::MessageCreate> {
        self.payload
    }

    /// Replies to the message in its channel. The reply does not ping the
    /// message's author unless you add [`ping_reply`](MessageReply::ping_reply),
    /// and pings nobody else unless the [`Reply`] says so. Chain more
    /// options on the returned [`MessageReply`], as on a command's
    /// [`ReplyBuilder`](crate::interaction::ReplyBuilder), and await it for
    /// the sent message:
    ///
    /// ```ignore
    /// message.reply("Here is the file.").file(upload).ping_reply().await?;
    /// ```
    ///
    /// The answer is a plain channel message, so it has no
    /// [`ReplyHandle`](crate::interaction::ReplyHandle): edit or delete the
    /// returned [`Message`](rda_model::message::Message) with
    /// [`MessageExt`](crate::ext::MessageExt) (`sent.edit(&ctx, ..)`).
    ///
    /// The reply passes the client's
    /// [outgoing middleware](crate::middleware::point::Outgoing) first, as
    /// [`OutgoingKind::ChannelMessage`](crate::middleware::OutgoingKind::ChannelMessage).
    pub fn reply(&self, reply: impl Into<Reply>) -> MessageReply {
        MessageReply {
            http: self.http.clone(),
            outgoing: self.outgoing.clone(),
            channel_id: self.payload.channel_id,
            message_id: self.payload.id,
            reply: reply.into(),
            ping_reply: false,
        }
    }
}

impl Deref for MessageCreate {
    type Target = rda_model::gateway::MessageCreate;

    fn deref(&self) -> &Self::Target {
        &self.payload
    }
}

impl Event for MessageCreate {
    const KINDS: &'static [EventKind] = &[EventKind::MessageCreate];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Self::from_shared(dispatch, &Shared::default())
    }
}

impl EventImpl for MessageCreate {
    fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
        match dispatch {
            DispatchEvent::MessageCreate(payload) => Some(Self {
                payload: shared.data(&**payload),
                http: None,
                outgoing: None,
            }),
            _ => None,
        }
    }

    fn with_http(mut self, http: &Http, outgoing: &Chain<point::Outgoing>) -> Self {
        self.http = Some(http.downgrade());
        self.outgoing = (!outgoing.is_empty()).then(|| outgoing.clone());
        self
    }
}

/// The error for a message helper on an event no running client delivered.
fn no_client() -> Error {
    Error::internal(
        "this message did not come from a running client (or the client has stopped), \
         so its helpers cannot reach Discord; use `Http` directly instead",
    )
}

/// A reply to a message, from [`MessageCreate::reply`]. Await it to send.
#[derive(Debug)]
#[must_use = "a reply is sent only when it is awaited"]
pub struct MessageReply {
    pub(super) http: Option<rda_http::client::WeakHttp>,
    pub(super) outgoing: Option<Chain<point::Outgoing>>,
    pub(super) channel_id: rda_model::id::ChannelId,
    pub(super) message_id: rda_model::id::MessageId,
    pub(super) reply: Reply,
    pub(super) ping_reply: bool,
}

impl MessageReply {
    /// Lets the reply ping the author of the message it answers.
    pub fn ping_reply(self) -> Self {
        self.ping_reply_if(true)
    }

    /// Lets the reply ping the author of the message it answers if
    /// `condition` is true and leaves them unpinged if it is false,
    /// undoing an earlier [`ping_reply`](Self::ping_reply). Use it when a
    /// user setting decides whether replies ping.
    pub fn ping_reply_if(mut self, condition: bool) -> Self {
        self.ping_reply = condition;
        self
    }

    /// Changes the reply with `change`, for options this builder has no
    /// method for.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply) -> Self {
        self.reply = change(self.reply);
        self
    }

    /// The reply as built so far.
    pub fn reply(&self) -> &Reply {
        &self.reply
    }

    /// Sets the text of the message; see [`Reply::content`].
    pub fn content(self, content: impl Into<rda_model::str::Str>) -> Self {
        self.with(|reply| reply.content(content))
    }

    /// Adds an embed, an [`Embed`](rda_http::builders::Embed) or a
    /// [`RichEmbed`](rda_http::api::RichEmbed); see [`Reply::embed`].
    pub fn embed(self, embed: impl Into<rda_http::api::RichEmbed>) -> Self {
        self.with(|reply| reply.embed(embed))
    }

    /// Adds every embed of `embeds`, in order; see [`Reply::embed`].
    pub fn embeds<E: Into<rda_http::api::RichEmbed>>(
        self,
        embeds: impl IntoIterator<Item = E>,
    ) -> Self {
        self.with(|reply| reply.embeds(embeds))
    }

    /// Adds a top-level component; see [`Reply::component`].
    pub fn component(self, component: impl Into<rda_http::builders::component::Component>) -> Self {
        self.with(|reply| reply.component(component))
    }

    /// Adds a button, next to the one before it; see [`Reply::button`].
    pub fn button(self, button: rda_http::builders::component::Button) -> Self {
        self.with(|reply| reply.button(button))
    }

    /// Adds buttons in a row of their own; see [`Reply::buttons`].
    pub fn buttons(
        self,
        buttons: impl IntoIterator<Item = rda_http::builders::component::Button>,
    ) -> Self {
        self.with(|reply| reply.buttons(buttons))
    }

    /// Adds a select menu; see [`Reply::select`].
    pub fn select(self, select: rda_http::builders::component::Select) -> Self {
        self.with(|reply| reply.select(select))
    }

    /// Adds every component of `components`, in order; see
    /// [`Reply::component`].
    pub fn components<C: Into<rda_http::builders::component::Component>>(
        self,
        components: impl IntoIterator<Item = C>,
    ) -> Self {
        self.with(|reply| components.into_iter().fold(reply, Reply::component))
    }

    /// Attaches a file; see [`Reply::file`].
    pub fn file(self, file: rda_http::builders::upload::Upload) -> Self {
        self.with(|reply| reply.file(file))
    }

    /// Attaches every file of `files`, in order; see
    /// [`Reply::files`].
    pub fn files(
        self,
        files: impl IntoIterator<Item = rda_http::builders::upload::Upload>,
    ) -> Self {
        self.with(|reply| reply.files(files))
    }

    /// Attaches a poll; see [`Reply::poll`].
    pub fn poll(self, poll: rda_http::builders::poll::Poll) -> Self {
        self.with(|reply| reply.poll(poll))
    }

    /// Shares a client theme; see [`Reply::shared_client_theme`].
    pub fn shared_client_theme(self, theme: rda_http::api::CustomClientThemeShareRequest) -> Self {
        self.with(|reply| reply.shared_client_theme(theme))
    }

    /// Lets the message ping `target`; see [`Reply::ping`].
    pub fn ping(self, target: rda_model::format::Mention) -> Self {
        self.with(|reply| reply.ping(target))
    }

    /// Sets who the message may ping; see [`Reply::mentions`]. The author
    /// of the answered message is pinged only with
    /// [`ping_reply`](Self::ping_reply).
    pub fn mentions(self, mentions: rda_http::builders::AllowedMentions) -> Self {
        self.with(|reply| reply.mentions(mentions))
    }

    /// Sends the message as text-to-speech; see [`Reply::tts`].
    pub fn tts(self) -> Self {
        self.with(Reply::tts)
    }

    /// Sends the message as text-to-speech if `condition` is true and as a
    /// normal message if it is false; see [`Reply::tts_if`].
    pub fn tts_if(self, condition: bool) -> Self {
        self.with(|reply| reply.tts_if(condition))
    }
}

impl std::future::IntoFuture for MessageReply {
    type Output = Result<rda_model::message::Message>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the reply.
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the
    /// reply (nothing is sent then); a validation error when the reply
    /// breaks one of Discord's limits; otherwise when Discord rejects the
    /// message (for example missing permissions in the channel), or when
    /// the event did not come from a running client or the client has
    /// stopped.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let http = self
                .http
                .and_then(|http| http.upgrade())
                .ok_or_else(no_client)?;
            let reference = rda_http::api::MessageReferenceRequest::new(self.message_id)
                .fail_if_not_exists(false);
            let mut reply = crate::ext::run_outgoing(
                self.outgoing.as_ref(),
                crate::middleware::OutgoingKind::ChannelMessage,
                self.reply,
            )
            .await?;
            reply.validate_new_for(&http)?;
            let files = reply.take_files();
            let reply = crate::ext::repeatable(&http, reply);
            let safe_to_repeat = reply.has_nonce();
            let body = reply.into_message(Some(reference), self.ping_reply);
            Ok(http
                .api()
                .create_message(self.channel_id, body)
                .files(&files)
                .idempotent_if(safe_to_repeat)
                .await?)
        })
    }
}
