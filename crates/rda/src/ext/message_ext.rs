//! Methods on messages.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{CreateMessageRequest, MessageReferenceRequest, UpdateMessageRequest};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::paginate::AnswerVoters;
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::message::{Message, MessageFlags, MessageReferenceType, ReactionEmoji};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::message_actions::{DeleteMessage, PinMessage};
use super::message_ref::{AsMessage, PollState, Reference};
use super::threads::CreateMessageThread;
use super::{AsHttp, Gate, SendMessage, To, outgoing_of, run_outgoing};
use crate::error::{Error, Result};
use crate::middleware::{Chain, OutgoingKind, point};

/// Methods on a message: a [`Message`] such as one
/// [`ChannelIdExt::send`] returned, a received message (the
/// [`MessageCreate`] event or its gateway payload), a cached message, or a
/// [`MessageRef`] built from two IDs; every [`AsMessage`] type.
///
/// Every one of them takes the same shape, `message.react(&ctx, "👍")`,
/// whatever the message type; in an event handler, take an `EventCtx`
/// next to the [`MessageCreate`] event and pass that.
///
///
/// [`ChannelIdExt::send`]: super::ChannelIdExt::send
/// [`MessageRef`]: super::MessageRef
#[cfg_attr(
    feature = "gateway",
    doc = "[`MessageCreate`]: crate::event::MessageCreate"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`MessageCreate`]: rda_model::gateway::MessageCreate"
)]
///
/// With the [preflight](super#permission-preflight) on, the methods that
/// need a permission check it first (deleting, suppressing embeds or
/// crossposting another user's message: Manage Messages; clearing
/// reactions: Manage Messages; reacting: Read Message History; pinning and
/// unpinning: Pin Messages; starting a thread: Create Public Threads;
/// forwarding: sending in the target channel) and fail with a
/// [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
/// user error, sending nothing, when the bot is known to lack it.
///
/// A message type of your own gets all of these methods by implementing
/// [`AsMessage`].
pub trait MessageExt: AsMessage {
    /// Edits the message; only what `reply` sets changes. The bot can edit
    /// only its own messages. Files in `reply` replace the message's
    /// attachments; without files they are kept. To keep some of them next
    /// to new ones use [`Reply::keep_file`], to remove them all
    /// [`Reply::clear_files`].
    ///
    /// Through a context, the edit passes the client's outgoing middleware
    /// first (as [`OutgoingKind::MessageEdit`]); see the
    /// [module docs](super).
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the edit
    /// (nothing is sent then); a validation error when the message breaks
    /// one of Discord's limits or carries a poll (a sent message cannot
    /// get one); otherwise when Discord rejects the edit,
    /// for example on another user's message.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Replies to the message with `reply`, in its channel. Await the
    /// returned [`SendMessage`] to send it.
    ///
    /// It works on every message the bot knows the IDs of: one it sent or
    /// fetched, the target of a message command, or a stored
    /// [`MessageRef`]. In a handler of a new message,
    /// `message.reply("..")` on the event is shorter and does the same.
    /// The answer of a command is [`Ctx::reply`](crate::interaction::ctx::Ctx::reply).
    ///
    /// The author of the message is not pinged unless
    /// [`ping_reply`](SendMessage::ping_reply) asks for it. When the
    /// message is deleted already, the reply is sent as a plain message.
    /// Through a context, it passes the client's outgoing middleware first
    /// (as [`OutgoingKind::ChannelMessage`]).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::ext::MessageRef;
    /// use rda::prelude::*;
    ///
    /// # async fn remind(ctx: Ctx, channel: ChannelId, message: MessageId) -> rda::Result {
    /// MessageRef::new(channel, message)
    ///     .reply_to(&ctx, "Here is your reminder!")
    ///     .ping_reply()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting it fails as for [`ChannelIdExt::send`]; the bot also needs
    /// the Read Message History permission in a server. Discord does not
    /// allow replies to system messages, such as "a user joined".
    ///
    /// [`MessageRef`]: super::MessageRef
    /// [`ChannelIdExt::send`]: super::ChannelIdExt::send
    fn reply_to(&self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        SendMessage::new(via, To::Channel(message.channel_id), reply.into()).answering(message.id)
    }

    /// Deletes the message. Deleting another user's message needs the
    /// Manage Messages permission in the channel.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.delete(&ctx).reason("Spam").await?;
    /// # Ok(()) }
    /// ```
    fn delete(&self, via: &impl AsHttp) -> DeleteMessage;

    /// Deletes the message after the time `after`, in the background: the
    /// call returns at once. Meant for short notes that clean themselves up.
    /// Deleting another user's message needs the Manage Messages permission.
    ///
    /// The wait is kept in memory. A bot that shuts down deletes the message
    /// right away, and one that crashes leaves it; for hours or days, use a
    /// durable job (`rda::jobs`). A failed deletion is logged, since the message is
    /// often gone already.
    ///
    /// For the answer to a command, set
    /// [`delete_after`](crate::interaction::reply::ReplyBuilder::delete_after)
    /// on the reply, which works for ephemeral answers too.
    ///
    /// # Errors
    ///
    /// An internal error when `via` belongs to no client (a task runner or
    /// job worker started by hand), so there is nothing to wait in.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let note = channel.send(&ctx, "The channel is open again.").await?;
    /// note.delete_after(&ctx, secs(10))?;
    /// # Ok(()) }
    /// ```
    fn delete_after(&self, via: &impl crate::context::Context, after: Duration) -> Result
    where
        Self: Sized + AsMessage,
    {
        let message = self.message_ref();
        let http = via.http().clone();
        crate::helpers::later::later(via, after, async move {
            http.api()
                .delete_message(message.channel_id, message.id)
                .await?;
            Ok(())
        })
    }

    /// Reacts to the message with `emoji`: a Unicode emoji such as `"👍"`,
    /// a custom one as `"name:id"` or `"<:name:id>"`, a guild
    /// [`Emoji`], an [`EmojiId`] (with its name as
    /// `(id, "name")`) or a received reaction's emoji; see
    /// [`ReactionEmoji`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message, party: rda::model::guild::Emoji) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.react(&ctx, "👍").await?;
    /// message.react(&ctx, &party).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, or missing the Add
    /// Reactions or Read Message History permission.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    ///
    /// [`Emoji`]: rda_model::guild::Emoji
    /// [`EmojiId`]: rda_model::id::EmojiId
    fn react(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Removes the bot's own `emoji` reaction (any emoji
    /// [`react`](Self::react) takes).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for an unknown emoji.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    fn unreact(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Removes the `emoji` reaction of `user` (any emoji
    /// [`react`](Self::react) takes), for example so a reaction menu can be
    /// clicked again. Needs the Manage Messages permission; for the bot's
    /// own reaction use [`unreact`](Self::unreact).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.remove_reaction(&ctx, "👍", ctx.user_id()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, missing that permission,
    /// or a message in a DM.
    // discord: developers/resources/message.mdx, "Delete User Reaction".
    fn remove_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>
    where
        Self: AsMessage,
    {
        let user = user.into();
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_user_message_reaction(message.channel_id, message.id, &emoji, user)
                .await?)
        })
    }

    /// The link that opens the message in Discord. Give the server the
    /// message is in, or `None` for a DM: Discord does not send it with
    /// every message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::ext::{MessageExt, MessageRef};
    /// use rda::model::id::{ChannelId, GuildId, MessageId};
    ///
    /// let message = MessageRef::new(ChannelId::new(2).unwrap(), MessageId::new(3).unwrap());
    /// assert_eq!(
    ///     message.link(GuildId::new(1).unwrap()),
    ///     "https://discord.com/channels/1/2/3"
    /// );
    /// ```
    fn link(&self, guild: impl Into<Option<GuildId>>) -> String
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        rda_model::format::message_link(guild.into(), message.channel_id, message.id)
    }

    /// Removes every reaction from the message, everyone's and every
    /// emoji's. Needs the Manage Messages permission. To remove only one
    /// emoji's reactions, use [`clear_reaction`](Self::clear_reaction).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    fn clear_reactions(&self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Removes everyone's `emoji` reactions from the message (any emoji
    /// [`react`](Self::react) takes); the other emoji's stay. Needs the
    /// Manage Messages permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// message.clear_reaction(&ctx, "👍").await?; // only the thumbs up
    /// message.clear_reactions(&ctx).await?;     // all that is left
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown emoji, or missing that
    /// permission.
    fn clear_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result>;

    /// Pins the message in its channel. Needs the Pin Messages permission.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: missing the permission, or the channel
    /// already has the most pins Discord allows.
    fn pin(&self, via: &impl AsHttp) -> PinMessage;

    /// Unpins the message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without the Pin Messages
    /// permission.
    fn unpin(&self, via: &impl AsHttp) -> PinMessage;

    /// Publishes a message in an announcement channel to the channels that
    /// follow it. Returns the published message.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: not an announcement channel, already
    /// published, or missing permissions (Send Messages for the bot's own
    /// messages, Manage Messages for others').
    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>>;

    /// Forwards the message to the channel `to`, the way the client's
    /// "Forward" does: a new message in `to` that carries a snapshot of
    /// this one (its [`message_snapshots`](Message::message_snapshots)).
    /// Returns the forwarding message.
    ///
    /// The snapshot is taken when the forward is sent; later edits of the
    /// original do not reach it. Only plain messages can be forwarded
    /// (default messages, replies and command responses, without a poll,
    /// call or activity), and the bot needs the View Channel permission in
    /// the original's channel as well as permission to send in `to`.
    ///
    /// A forward carries no [`Reply`] of its own, so it does not pass the
    /// outgoing middleware.
    ///
    /// # Errors
    ///
    /// A [user error](crate::Error::is_user) when the bot cannot read the
    /// message's content (Discord error 160014): in a server, enable the
    /// Message Content intent for the bot or forward only messages that
    /// mention it or that it sent. Otherwise an error when Discord rejects
    /// the forward: a kind of message that cannot be forwarded, or missing
    /// permissions.
    fn forward(
        &self,
        via: &impl AsHttp,
        to: impl Into<ChannelId>,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Starts a thread named `name` (1 to 100 characters) from the message.
    /// Set its options and an audit log reason on the returned
    /// [`CreateMessageThread`], then await it for the thread. Needs the
    /// Create Public Threads permission.
    ///
    /// # Errors
    ///
    /// When awaited: a user error, before anything is sent, for a name that
    /// is empty or longer than 100 characters; otherwise when Discord rejects
    /// it: the message already has a thread, or the permission is missing.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let thread = message
    ///     .create_thread(&ctx, "Discussion")
    ///     .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    ///     .reason("New suggestion")
    ///     .await?;
    /// thread.id.send(&ctx, "What do you think?").await?;
    /// # Ok(()) }
    /// ```
    fn create_thread(&self, via: &impl AsHttp, name: impl Into<String>) -> CreateMessageThread
    where
        Self: AsMessage,
    {
        let message = self.message_ref();
        CreateMessageThread::new(
            via.as_http().clone(),
            Gate::of(via),
            message.channel_id,
            message.id,
            name.into(),
        )
    }

    /// Hides (`true`) or shows again (`false`) the link previews of the
    /// message. On another user's message this needs the Manage Messages
    /// permission. Returns the edited message.
    ///
    /// Only a flag changes, not the message's content, so the edit does not
    /// pass the outgoing middleware.
    ///
    /// # Errors
    ///
    /// When Discord rejects the edit, for example without that permission.
    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>>;

    /// Ends the message's poll now, instead of when its duration runs out.
    /// Returns the message with the closed poll. Discord then counts the
    /// final votes and posts a poll result message, which arrives as a
    /// [`PollEnded`] event.
    ///
    /// The bot can end only the polls it sent itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # use rda::builders::poll::Poll;
    /// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
    /// let poll = Poll::new("Ship it today?").answer("Yes").answer("No");
    /// let message = channel.send(&ctx, Reply::new().poll(poll)).await?;
    /// // .. later, once enough people have voted:
    /// message.end_poll(&ctx).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// It is checked before sending: a message without a poll, a poll that
    /// has already ended, and (when the client's cache knows the bot's own
    /// user) a poll another user sent fail without a request.
    ///
    /// # Errors
    ///
    /// A [user error](Error::is_user) for the checks above, or when Discord
    /// rejects it for the same reasons.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`PollEnded`]: crate::event::PollEnded")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`PollEnded`]: crate#feature-flags")]
    fn end_poll(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>>;

    /// The users who voted for answer `answer` of the message's poll, as a
    /// lazy pager that fetches up to 100 voters per request while it is
    /// read; see [`AnswerVoters`] for limits, order and page size.
    ///
    /// Answer IDs are numbered from 1 in the order the answers were added;
    /// a received poll lists them in its answers' `answer_id`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, message: Message) -> Result {
    /// let mut voters = message.poll_voters(&ctx, 1);
    /// while let Some(user) = voters.next().await {
    ///     println!("{} picked the first answer", user?.username);
    /// }
    /// let everyone = message.poll_voters(&ctx, 2).collect().await?;
    /// # let _ = everyone;
    /// # Ok(())
    /// # }
    /// ```
    fn poll_voters(&self, via: &impl AsHttp, answer: u32) -> AnswerVoters;

    /// The users who reacted with `emoji` (any emoji
    /// [`react`](Self::react) takes), as a lazy pager (see
    /// [`ReactionUsers`](rda_http::paginate::ReactionUsers)).
    fn reaction_users(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> rda_http::paginate::ReactionUsers;

    /// The message this one refers to: the original of a reply, the
    /// source of a crosspost, the forwarded message of a forward, the
    /// first message of a thread's starter notice. `None` when it refers
    /// to no message, or the referenced message was deleted.
    ///
    /// Discord sends a reply's original along when it can load it; that
    /// copy is used, with no request. Otherwise the referenced message is
    /// fetched. A message type that does not carry its reference (a
    /// [`MessageRef`]) is fetched first to learn it.
    ///
    /// Lower-level equivalent: [`Api::get_message`](rda_http::client::Api::get_message)
    /// with the IDs of the message's `message_reference`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if let Some(original) = message.fetch_reference(&ctx).await? {
    ///     ctx.reply(format!("That replies to: {}", original.content)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When a request fails; for a message in a channel the bot cannot
    /// read (a crosspost's source in another guild, for example), Discord
    /// answers `403`.
    ///
    /// [`MessageRef`]: super::MessageRef
    // discord: developers/resources/message.mdx, "Message Object", note
    // [4] on `referenced_message` (sent for types 19, 21 and 23; null when
    // the message was deleted, absent when not loaded).
    fn fetch_reference(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>>;
}

// discord: developers/resources/message.mdx, "Pin Message", "Unpin
// Message".
pub(super) const PIN: ChannelAction = ChannelAction::Require(Permissions::PIN_MESSAGES);

// discord: developers/resources/message.mdx, "Delete All Reactions",
// "Delete All Reactions for Emoji".
const CLEAR_REACTIONS: ChannelAction = ChannelAction::Require(Permissions::MANAGE_MESSAGES);

// discord: developers/resources/message.mdx, "Edit Message": only these
// flags can be set on an edit.
const EDITABLE_FLAGS: MessageFlags = MessageFlags::SUPPRESS_EMBEDS
    .union(MessageFlags::SUPPRESS_NOTIFICATIONS)
    .union(MessageFlags::IS_VOICE_MESSAGE)
    .union(MessageFlags::IS_COMPONENTS_V2);

impl<T: AsMessage + ?Sized> MessageExt for T {
    fn edit(
        &self,
        via: &impl AsHttp,
        reply: impl Into<Reply>,
    ) -> BoxFuture<'static, Result<Message>> {
        let message = self.message_ref();
        edit_message(
            via.as_http().clone(),
            outgoing_of(via),
            message.channel_id,
            message.id,
            reply.into(),
        )
    }

    fn delete(&self, via: &impl AsHttp) -> DeleteMessage {
        DeleteMessage::new(via.as_http().clone(), Gate::of(via), self.message_ref())
    }

    fn react(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (gate, message) = (Gate::of(via), self.message_ref());
        let react = react(
            via.as_http().clone(),
            message.channel_id,
            message.id,
            emoji.into().to_string(),
        );
        Box::pin(async move {
            // discord: developers/resources/message.mdx, "Create Reaction"
            // (Add Reactions only matters for a new emoji, which this does
            // not know)
            let required = ChannelAction::Require(Permissions::READ_MESSAGE_HISTORY);
            gate.channel(message.channel_id, required)?;
            react.await
        })
    }

    fn unreact(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            Ok(http
                .api()
                .delete_my_message_reaction(message.channel_id, message.id, &emoji)
                .await?)
        })
    }

    fn clear_reactions(&self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_all_message_reactions(message.channel_id, message.id)
                .await?)
        })
    }

    fn clear_reaction(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> BoxFuture<'static, Result> {
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let emoji = emoji.into().to_string();
        Box::pin(async move {
            gate.channel(message.channel_id, CLEAR_REACTIONS)?;
            Ok(http
                .api()
                .delete_all_message_reactions_by_emoji(message.channel_id, message.id, &emoji)
                .await?)
        })
    }

    fn pin(&self, via: &impl AsHttp) -> PinMessage {
        PinMessage::new(
            via.as_http().clone(),
            Gate::of(via),
            self.message_ref(),
            true,
        )
    }

    fn unpin(&self, via: &impl AsHttp) -> PinMessage {
        PinMessage::new(
            via.as_http().clone(),
            Gate::of(via),
            self.message_ref(),
            false,
        )
    }

    fn crosspost(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let gate = Gate::of(via);
        Box::pin(async move {
            let channel = message.channel_id;
            // discord: developers/resources/message.mdx, "Crosspost Message"
            let required = ChannelAction::Require(Permissions::SEND_MESSAGES);
            gate.channel(channel, required)?;
            if let Some(author) = message.author_id {
                gate.others_message(channel, author, Permissions::MANAGE_MESSAGES)?;
            }
            Ok(http.api().crosspost_message(channel, message.id).await?)
        })
    }

    fn forward(
        &self,
        via: &impl AsHttp,
        to: impl Into<ChannelId>,
    ) -> BoxFuture<'static, Result<Message>> {
        let to = to.into();
        let (http, gate, message) = (via.as_http().clone(), Gate::of(via), self.message_ref());
        let body = forward_body(message.channel_id, message.id);
        Box::pin(async move {
            gate.channel(to, ChannelAction::SendMessage)?;
            Ok(http.api().create_message(to, body).await?)
        })
    }

    fn suppress_embeds(
        &self,
        via: &impl AsHttp,
        suppress: bool,
    ) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        let kept = message
            .flags
            .unwrap_or_default()
            .intersection(EDITABLE_FLAGS)
            .difference(MessageFlags::SUPPRESS_EMBEDS);
        let flags = if suppress {
            kept | MessageFlags::SUPPRESS_EMBEDS
        } else {
            kept
        };
        let body = UpdateMessageRequest::new().flags(flags);
        let gate = Gate::of(via);
        Box::pin(async move {
            let channel = message.channel_id;
            if let Some(author) = message.author_id {
                gate.others_message(channel, author, Permissions::MANAGE_MESSAGES)?;
            }
            Ok(http
                .api()
                .update_message(channel, message.id, body)
                .idempotent()
                .await?)
        })
    }

    fn end_poll(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Message>> {
        let (http, message) = (via.as_http().clone(), self.message_ref());
        // discord: developers/resources/poll.mdx, "End Poll": only polls the
        // current user created can be ended, and only before they end.
        let check = match message.poll {
            PollState::None => Err(Error::user("This message has no poll to end.")),
            PollState::Ended => Err(Error::user("This poll has already ended.")),
            _ => match message.author_id {
                Some(author) => Gate::of(via).own_message(author),
                None => Ok(()),
            },
        };
        Box::pin(async move {
            check?;
            Ok(http.api().end_poll(message.channel_id, message.id).await?)
        })
    }

    fn poll_voters(&self, via: &impl AsHttp, answer: u32) -> AnswerVoters {
        let message = self.message_ref();
        via.as_http()
            .answer_voters(message.channel_id, message.id, answer)
    }

    fn reaction_users(
        &self,
        via: &impl AsHttp,
        emoji: impl Into<ReactionEmoji>,
    ) -> rda_http::paginate::ReactionUsers {
        let message = self.message_ref();
        via.as_http()
            .reaction_users(message.channel_id, message.id, emoji)
    }

    fn fetch_reference(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>> {
        let (http, message, reference) =
            (via.as_http().clone(), self.message_ref(), self.reference());
        Box::pin(async move {
            let reference = match reference {
                Reference::Unknown => http
                    .api()
                    .get_message(message.channel_id, message.id)
                    .await?
                    .reference(),
                known => known,
            };
            let Reference::Message {
                channel_id,
                message_id,
                included,
            } = reference
            else {
                return Ok(None);
            };
            if let Some(included) = included {
                return Ok(Some(*included));
            }
            message_if_there(&http, channel_id, message_id).await
        })
    }
}

/// Fetches a message; `None` when it was deleted or never there.
pub(super) async fn message_if_there(
    http: &Http,
    channel: ChannelId,
    message: MessageId,
) -> Result<Option<Message>> {
    match http.api().get_message(channel, message).await {
        Ok(found) => Ok(Some(found)),
        // discord: developers/topics/opcodes-and-status-codes.mdx, 10008
        // "Unknown message".
        Err(error) if error.code() == Some(rda_http::error::codes::UNKNOWN_MESSAGE) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// discord: developers/resources/message.mdx, "Forwards": a forward is a new
// message whose reference has type FORWARD and names the original's
// message and channel; it carries no content of its own.
/// The body of a message that forwards `message` from `channel`.
fn forward_body(channel: ChannelId, message: MessageId) -> CreateMessageRequest {
    let reference = MessageReferenceRequest::new(message)
        .channel_id(channel)
        .kind(MessageReferenceType::Forward);
    CreateMessageRequest::new().message_reference(reference)
}

pub(crate) fn edit_message(
    http: Http,
    outgoing: Option<Chain<point::Outgoing>>,
    channel: ChannelId,
    message: MessageId,
    reply: Reply,
) -> BoxFuture<'static, Result<Message>> {
    Box::pin(async move {
        let mut reply = run_outgoing(outgoing.as_ref(), OutgoingKind::MessageEdit, reply).await?;
        reply.validate_edit_for(&http)?;
        let files = reply.take_files();
        Ok(http
            .api()
            .update_message(channel, message, reply.into())
            .idempotent()
            .files(&files)
            .await?)
    })
}

pub(crate) fn react(
    http: Http,
    channel: ChannelId,
    message: MessageId,
    emoji: String,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        Ok(http
            .api()
            .add_my_message_reaction(channel, message, &emoji)
            .await?)
    })
}
