//! [`ReplyBuilder`], the awaited answer of `ctx.reply(..)`, and
//! [`ReplyHandle`], the message it sent, to edit, delete or fetch later.
//!
//! Every way a handler answers (`reply`, `followup`, a component's
//! `update`, an error handler's `reply`) returns a [`ReplyBuilder`]. Chain
//! options on it and `.await` it:
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Counts down
//! #[command]
//! async fn countdown(ctx: Ctx) -> Result {
//!     let handle = ctx.reply("3...").ephemeral().await?;
//!     handle.edit("2...").await?;
//!     handle.edit("Lift-off!").await?;
//!     Ok(())
//! }
//! ```
//!
//! A [`Reply`] value works as well, so a message can be built in one place
//! and sent in another: `ctx.reply(Reply::new().content("x").ephemeral())`.
//!
//! The [`ReplyHandle`] is the same type for a slash command and a prefix
//! command, for an initial response, a filled-in "thinking..." placeholder
//! and a followup: it remembers how the message can be reached, so editing
//! and deleting need one code path.

use std::fmt;
use std::future::IntoFuture;
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::rt::BoxFuture;
use rda_http::api::RichEmbed;
use rda_http::builders::component::Component;
use rda_http::builders::poll::Poll;
use rda_http::builders::upload::Upload;
use rda_http::builders::{AllowedMentions, Reply};
use rda_model::format::Mention;
use rda_model::id::{ChannelId, MessageId};
use rda_model::message::{Message, MessageFlags};
use rda_model::str::Str;

use super::ctx::Ctx;
use super::{Responder, ResponseError};
use crate::error::{Error, Result};
use crate::middleware::OutgoingKind;

/// Which answer a [`ReplyBuilder`] sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyKind {
    /// `reply`: the first answer, the deferred placeholder, or a followup.
    Reply,
    /// `followup`: always a new message (the initial one if nothing was
    /// sent yet).
    Followup,
    /// `update`: a change of the message a component is on.
    Update,
}

/// What a [`ReplyBuilder`] answers through.
#[derive(Clone, Copy)]
enum Answer<'a> {
    /// A context: an interaction or a prefix command.
    Ctx(&'a Ctx),
    /// An interaction's responder directly.
    Responder(&'a Responder),
}

/// An answer to send: returned by [`Ctx::reply`],
/// [`Ctx::followup`], [`ComponentCtx::update`](super::component::ComponentCtx::update),
/// [`ModalCtx::update`](super::modal::ModalCtx::update),
/// [`ErrorCtx::reply`](super::router::ErrorCtx::reply) and
/// [`ReplyHandle::followup`]. Nothing is sent until it is awaited;
/// `.await` gives a [`ReplyHandle`] to the sent message.
///
/// Its methods set the same options as the [`Reply`] methods of the same
/// name, on the reply it was created with, so both styles give the same
/// message:
///
/// ```no_run
/// # use rda::prelude::*;
/// # async fn run(ctx: Ctx) -> Result {
/// ctx.reply("Saved.").ephemeral().await?;
/// ctx.reply(Reply::new().content("Saved.").ephemeral()).await?;
/// # Ok(()) }
/// ```
#[must_use = "a reply is sent only when it is awaited"]
pub struct ReplyBuilder<'a> {
    answer: Answer<'a>,
    kind: ReplyKind,
    reply: Reply,
}

impl fmt::Debug for ReplyBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyBuilder")
            .field("kind", &self.kind)
            .field("reply", &self.reply)
            .finish_non_exhaustive()
    }
}

impl<'a> ReplyBuilder<'a> {
    /// An answer through `ctx`.
    pub(crate) fn ctx(ctx: &'a Ctx, kind: ReplyKind, reply: Reply) -> Self {
        Self {
            answer: Answer::Ctx(ctx),
            kind,
            reply,
        }
    }

    /// An answer through an interaction's `responder`.
    pub(crate) fn responder(responder: &'a Responder, kind: ReplyKind, reply: Reply) -> Self {
        Self {
            answer: Answer::Responder(responder),
            kind,
            reply,
        }
    }

    /// Changes the reply with `change`, for options the builder has no
    /// method for.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, silent: bool) -> Result {
    /// ctx.reply("Done.")
    ///     .with(|reply| if silent { reply.ephemeral() } else { reply })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply) -> Self {
        self.reply = change(self.reply);
        self
    }

    /// The reply as built so far.
    pub fn reply(&self) -> &Reply {
        &self.reply
    }

    /// Sets the text of the message; see [`Reply::content`].
    pub fn content(self, content: impl Into<Str>) -> Self {
        self.with(|reply| reply.content(content))
    }

    /// Makes the message visible only to the user who used the command;
    /// see [`Reply::ephemeral`]. An update of a component's message
    /// cannot change its visibility, so it ignores this. For a prefix
    /// command it follows
    /// [`PrefixConfig::ephemeral`](super::prefix::PrefixConfig::ephemeral).
    pub fn ephemeral(self) -> Self {
        self.with(Reply::ephemeral)
    }

    /// Adds an embed; see [`Reply::embed`].
    pub fn embed(self, embed: RichEmbed) -> Self {
        self.with(|reply| reply.embed(embed))
    }

    /// Adds every embed of `embeds`, in order; see [`Reply::embed`].
    pub fn embeds(self, embeds: impl IntoIterator<Item = RichEmbed>) -> Self {
        self.with(|reply| embeds.into_iter().fold(reply, Reply::embed))
    }

    /// Removes every embed; see [`Reply::clear_embeds`].
    pub fn clear_embeds(self) -> Self {
        self.with(Reply::clear_embeds)
    }

    /// Adds a top-level component; see [`Reply::component`].
    pub fn component(self, component: impl Into<Component>) -> Self {
        self.with(|reply| reply.component(component))
    }

    /// Adds every component of `components`, in order; see
    /// [`Reply::component`].
    pub fn components<C: Into<Component>>(self, components: impl IntoIterator<Item = C>) -> Self {
        self.with(|reply| components.into_iter().fold(reply, Reply::component))
    }

    /// Removes every component; see [`Reply::clear_components`].
    pub fn clear_components(self) -> Self {
        self.with(Reply::clear_components)
    }

    /// Attaches a file; see [`Reply::file`].
    pub fn file(self, file: Upload) -> Self {
        self.with(|reply| reply.file(file))
    }

    /// Attaches a poll; see [`Reply::poll`].
    pub fn poll(self, poll: Poll) -> Self {
        self.with(|reply| reply.poll(poll))
    }

    /// Lets the message ping `target`; see [`Reply::ping`].
    pub fn ping(self, target: Mention) -> Self {
        self.with(|reply| reply.ping(target))
    }

    /// Sets who the message may ping; see [`Reply::mentions`].
    pub fn mentions(self, mentions: AllowedMentions) -> Self {
        self.with(|reply| reply.mentions(mentions))
    }

    /// Adds message flags such as [`MessageFlags::SUPPRESS_EMBEDS`]; see
    /// [`Reply::flags`].
    pub fn flags(self, flags: MessageFlags) -> Self {
        self.with(|reply| reply.flags(flags))
    }

    /// Sends the message as text-to-speech; see [`Reply::tts`].
    pub fn tts(self) -> Self {
        self.with(Reply::tts)
    }
}

impl<'a> IntoFuture for ReplyBuilder<'a> {
    type Output = Result<ReplyHandle>;
    type IntoFuture = BoxFuture<'a, Result<ReplyHandle>>;

    /// Sends the answer.
    ///
    /// # Errors
    ///
    /// For an interaction, as for [`Responder::reply`],
    /// [`Responder::followup`] or [`Responder::update`]. For a prefix
    /// command, as for
    /// [`ChannelIdExt::send`](crate::ext::ChannelIdExt::send), and
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for an ephemeral answer under
    /// [`EphemeralFallback::Error`](super::prefix::EphemeralFallback::Error).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let responder = match self.answer {
                Answer::Responder(responder) => responder,
                Answer::Ctx(ctx) => match ctx.shared_interaction() {
                    Some(interaction) => &interaction.responder,
                    None => return send_prefix(ctx, self.kind, self.reply).await,
                },
            };
            let handle = match self.kind {
                ReplyKind::Reply => responder.reply(self.reply).await?,
                ReplyKind::Followup => responder.followup(self.reply).await?,
                ReplyKind::Update => responder.update(self.reply).await?,
            };
            Ok(handle)
        })
    }
}

/// Sends a prefix command's answer as a channel message.
async fn send_prefix(ctx: &Ctx, kind: ReplyKind, reply: Reply) -> Result<ReplyHandle> {
    let Some(source) = ctx.message_source() else {
        return Err(Error::internal(
            "the context answers neither an interaction nor a message",
        ));
    };
    if kind == ReplyKind::Update {
        return Err(Error::needs_interaction());
    }
    let message = source.send(ctx, reply, kind == ReplyKind::Reply).await?;
    Ok(ReplyHandle::channel(ctx.clone(), message))
}

/// What a [`ReplyHandle`] answers through.
#[derive(Clone)]
enum Origin {
    /// An interaction: its responder holds the token.
    Interaction(Responder),
    /// A prefix command: its context holds the channel and the REST
    /// client.
    Prefix(Ctx),
}

/// How the message of a [`ReplyHandle`] is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// The interaction's original response (`@original`): the first
    /// answer, or the message a component update changed.
    Original,
    /// A message sent or edited with the interaction token, by ID: a
    /// followup, or a component's message edited after another answer.
    Webhook(MessageId),
    /// A channel message sent with the bot token.
    Channel(ChannelId, MessageId),
}

/// The message an answer sent, to edit, delete or fetch later: what
/// awaiting [`Ctx::reply`] and the other answers gives.
///
/// It works the same for every kind of answer:
///
/// - an interaction's first answer, or the "thinking..." placeholder it
///   filled in, is reached as the original response with the interaction
///   token;
/// - a followup, with the interaction token by its ID;
/// - a prefix command's answer is a channel message, reached with the bot
///   token.
///
/// The interaction token works for 15 minutes after the interaction
/// arrived. After that a public message whose ID and channel are known
/// (see [`cached_message`](Self::cached_message)) is changed with the bot
/// token, which needs the bot to see the channel; an ephemeral message
/// can no longer be changed, so those calls fail with
/// [`ResponseError::TokenExpired`].
///
/// Cloning gives another handle to the same message; it is cheap (an
/// `Arc` inside) and `'static`, so a handle can be kept, or moved into a
/// task, after the handler returned.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
///
/// /// Shows a short-lived note
/// #[command]
/// async fn note(ctx: Ctx) -> Result {
///     let handle = ctx.reply("This note goes away.").await?;
///     let message = handle.message().await?;
///     handle.edit(format!("Note {} goes away.", message.id)).await?;
///     handle.delete().await?;
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct ReplyHandle {
    inner: Arc<HandleInner>,
}

struct HandleInner {
    origin: Origin,
    target: Target,
    /// Whether the message was sent ephemeral.
    ephemeral: bool,
    /// The message as last sent, edited or fetched through the handle.
    message: Mutex<Option<Message>>,
}

impl fmt::Debug for ReplyHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The interaction token stays out of the output.
        f.debug_struct("ReplyHandle")
            .field("target", &self.inner.target)
            .field("ephemeral", &self.inner.ephemeral)
            .field("message_id", &self.message_id())
            .finish_non_exhaustive()
    }
}

impl ReplyHandle {
    /// A handle to the interaction's original response.
    pub(crate) fn original(
        responder: Responder,
        ephemeral: bool,
        message: Option<Message>,
    ) -> Self {
        Self::new(
            Origin::Interaction(responder),
            Target::Original,
            ephemeral,
            message,
        )
    }

    /// A handle to `message`, sent or edited with the interaction token.
    pub(crate) fn webhook(responder: Responder, ephemeral: bool, message: Message) -> Self {
        let target = Target::Webhook(message.id);
        Self::new(
            Origin::Interaction(responder),
            target,
            ephemeral,
            Some(message),
        )
    }

    /// A handle to the message `id`, edited with the interaction token,
    /// whose current state is `message` when known.
    pub(crate) fn webhook_id(
        responder: Responder,
        id: MessageId,
        message: Option<Message>,
    ) -> Self {
        Self::new(
            Origin::Interaction(responder),
            Target::Webhook(id),
            false,
            message,
        )
    }

    /// A handle to a prefix command's channel `message`.
    pub(crate) fn channel(ctx: Ctx, message: Message) -> Self {
        let target = Target::Channel(message.channel_id, message.id);
        Self::new(Origin::Prefix(ctx), target, false, Some(message))
    }

    fn new(origin: Origin, target: Target, ephemeral: bool, message: Option<Message>) -> Self {
        Self {
            inner: Arc::new(HandleInner {
                origin,
                target,
                ephemeral,
                message: Mutex::new(message),
            }),
        }
    }

    /// Whether the message answers an interaction (and is reached with
    /// its token), not a prefix command.
    pub fn is_interaction(&self) -> bool {
        matches!(self.inner.origin, Origin::Interaction(_))
    }

    /// Whether the message is ephemeral: seen only by the user who used
    /// the command.
    pub fn is_ephemeral(&self) -> bool {
        self.inner.ephemeral
            || self
                .cached()
                .is_some_and(|message| message.flags.contains(MessageFlags::EPHEMERAL))
    }

    /// The message's ID, when known without a request: always for a
    /// followup and a prefix command's answer; for an interaction's first
    /// answer once Discord returned the message (it does for a REST
    /// callback, not for an answer in the body of an
    /// [HTTP-mode](crate#feature-flags) response). [`message`](Self::message)
    /// fetches it otherwise.
    pub fn message_id(&self) -> Option<MessageId> {
        match self.inner.target {
            Target::Webhook(id) | Target::Channel(_, id) => Some(id),
            Target::Original => self.cached().map(|message| message.id),
        }
    }

    /// The message as it was last sent, edited or fetched through this
    /// handle, without a request; `None` when Discord has not returned it
    /// yet. Changes made elsewhere (by another handle to another message,
    /// a moderator, Discord) do not show here; [`fetch`](Self::fetch) reads
    /// the current state.
    pub fn cached_message(&self) -> Option<Message> {
        self.cached()
    }

    /// The message: the one known to the handle (see
    /// [`cached_message`](Self::cached_message)), or else fetched from
    /// Discord once and kept.
    ///
    /// # Errors
    ///
    /// As for [`fetch`](Self::fetch).
    pub async fn message(&self) -> Result<Message> {
        if let Some(message) = self.cached() {
            return Ok(message);
        }
        self.fetch().await
    }

    /// Fetches the message's current state from Discord and keeps it.
    ///
    /// # Errors
    ///
    /// [`ResponseError::TokenExpired`] when the interaction token expired
    /// and the message cannot be reached with the bot token;
    /// otherwise when Discord rejects the request, for example because the
    /// message was deleted.
    pub async fn fetch(&self) -> Result<Message> {
        let message = match self.route()? {
            Route::Original(responder, application, token) => {
                responder
                    .http()
                    .api()
                    .get_original_interaction_response(application, token)
                    .await?
            }
            Route::Webhook(responder, application, token, id) => {
                responder
                    .http()
                    .api()
                    .get_followup_message(application, token, id)
                    .await?
            }
            Route::Bot(http, channel, id) => http.api().get_message(channel, id).await?,
        };
        self.store(Some(message.clone()));
        Ok(message)
    }

    /// Edits the message: only what `reply` sets changes. Files in `reply`
    /// replace the message's attachments; without files they are kept.
    /// The visibility of a sent message cannot change, so
    /// [`ephemeral`](Reply::ephemeral) is ignored. Returns the edited
    /// message.
    ///
    /// The edit passes the client's
    /// [outgoing middleware](crate::middleware::point::Outgoing) first, as
    /// [`OutgoingKind::MessageEdit`].
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the edit
    /// (nothing is sent then); a validation error when the message breaks
    /// one of Discord's limits or carries a poll (a sent message cannot
    /// get one); [`ResponseError::TokenExpired`] when the interaction
    /// token expired and the message cannot be reached with the bot
    /// token; otherwise when Discord rejects the edit, for example
    /// because the message was deleted.
    pub async fn edit(&self, reply: impl Into<Reply>) -> Result<Message> {
        let chain = match &self.inner.origin {
            Origin::Interaction(responder) => responder.outgoing_chain(),
            Origin::Prefix(ctx) => ctx.outgoing_chain(),
        };
        let mut reply =
            crate::ext::run_outgoing(chain, OutgoingKind::MessageEdit, reply.into()).await?;
        reply.validate_edit()?;
        let files = reply.take_files();
        let message = match self.route()? {
            Route::Original(responder, application, token) => {
                responder
                    .http()
                    .api()
                    .update_original_interaction_response(application, token, &reply.into())
                    .files(&files)
                    .await?
            }
            Route::Webhook(responder, application, token, id) => {
                responder
                    .http()
                    .api()
                    .update_followup_message(application, token, id, &reply.into())
                    .files(&files)
                    .await?
            }
            Route::Bot(http, channel, id) => {
                http.api()
                    .update_message(channel, id, reply.into())
                    .files(&files)
                    .await?
            }
        };
        self.store(Some(message.clone()));
        Ok(message)
    }

    /// Deletes the message.
    ///
    /// # Errors
    ///
    /// [`ResponseError::TokenExpired`] when the interaction token expired
    /// and the message cannot be reached with the bot token; otherwise
    /// when Discord rejects the request, for example because the message
    /// was deleted already.
    pub async fn delete(&self) -> Result {
        match self.route()? {
            Route::Original(responder, application, token) => {
                responder
                    .http()
                    .api()
                    .delete_original_interaction_response(application, token)
                    .await?;
            }
            Route::Webhook(responder, application, token, id) => {
                responder
                    .http()
                    .api()
                    .delete_followup_message(application, token, id)
                    .await?;
            }
            Route::Bot(http, channel, id) => http.api().delete_message(channel, id).await?,
        }
        self.store(None);
        Ok(())
    }

    /// Sends another message after this one: a followup of the same
    /// interaction, or for a prefix command a message in the invoking
    /// message's channel. Await it for the new message's handle.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx) -> Result {
    /// let first = ctx.reply("Working on it...").await?;
    /// first.followup("Step one is done.").ephemeral().await?;
    /// # Ok(()) }
    /// ```
    pub fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        match &self.inner.origin {
            Origin::Interaction(responder) => {
                ReplyBuilder::responder(responder, ReplyKind::Followup, reply.into())
            }
            Origin::Prefix(ctx) => ReplyBuilder::ctx(ctx, ReplyKind::Followup, reply.into()),
        }
    }

    fn cached(&self) -> Option<Message> {
        self.inner
            .message
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn store(&self, message: Option<Message>) {
        *self
            .inner
            .message
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = message;
    }

    /// How the message is reached now: with the interaction token while
    /// it works, else with the bot token when the message is public and
    /// its channel known.
    fn route(&self) -> Result<Route<'_>> {
        let responder = match &self.inner.origin {
            Origin::Prefix(ctx) => {
                let Target::Channel(channel, id) = self.inner.target else {
                    return Err(Error::internal(
                        "a prefix answer is always a channel message",
                    ));
                };
                return Ok(Route::Bot(ctx.http(), channel, id));
            }
            Origin::Interaction(responder) => responder,
        };
        if let Some((application, token)) = responder.live_credentials() {
            return Ok(match self.inner.target {
                Target::Original => Route::Original(responder, application, token),
                Target::Webhook(id) => Route::Webhook(responder, application, token, id),
                Target::Channel(channel, id) => Route::Bot(responder.http(), channel, id),
            });
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction tokens are valid for 15 minutes"; an ephemeral
        // message exists only for the token and cannot be reached with
        // the bot token.
        let message = self.cached().filter(|_| !self.is_ephemeral());
        match message {
            Some(message) => Ok(Route::Bot(responder.http(), message.channel_id, message.id)),
            None => Err(ResponseError::TokenExpired.into()),
        }
    }
}

/// The request path for one call of a [`ReplyHandle`].
enum Route<'a> {
    /// `@original` with the interaction token.
    Original(&'a Responder, rda_model::id::ApplicationId, &'a str),
    /// A message by ID with the interaction token.
    Webhook(
        &'a Responder,
        rda_model::id::ApplicationId,
        &'a str,
        MessageId,
    ),
    /// A channel message with the bot token.
    Bot(&'a rda_http::client::Http, ChannelId, MessageId),
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn a_handle_can_be_kept_and_shared() {
        fn shareable<T: Clone + fmt::Debug + Send + Sync + 'static>() {}
        shareable::<ReplyHandle>();
    }
}
