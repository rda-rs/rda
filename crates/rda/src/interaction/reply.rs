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
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::RichEmbed;
use rda_http::builders::component::{Button, Component, Select};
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
    delete_after: Option<Duration>,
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
            delete_after: None,
        }
    }

    /// An answer through an interaction's `responder`.
    pub(crate) fn responder(responder: &'a Responder, kind: ReplyKind, reply: Reply) -> Self {
        Self {
            answer: Answer::Responder(responder),
            kind,
            reply,
            delete_after: None,
        }
    }

    /// Deletes the answer after the time `after`, counted from when it was
    /// sent; for short notes that clean themselves up. The handler does not
    /// wait for it. See [`ReplyHandle::delete_after`] for what happens at a
    /// shutdown and for long waits.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx) -> Result {
    /// ctx.reply("Saved.").delete_after(secs(5)).await?;
    /// # Ok(()) }
    /// ```
    pub fn delete_after(mut self, after: Duration) -> Self {
        self.delete_after = Some(after);
        self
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

    /// Makes the message ephemeral if `condition` is true and public if it
    /// is false; see [`Reply::ephemeral_if`]. Use it when the visibility is
    /// decided at runtime, such as by a `hidden` option of the command.
    /// The same limits as for [`ephemeral`](Self::ephemeral) apply.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, hidden: bool) -> Result {
    /// ctx.reply("Your settings were saved.")
    ///     .ephemeral_if(hidden)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn ephemeral_if(self, condition: bool) -> Self {
        self.with(|reply| reply.ephemeral_if(condition))
    }

    /// Adds an embed, an [`Embed`](rda_http::builders::Embed) or a
    /// [`RichEmbed`]; see [`Reply::embed`].
    pub fn embed(self, embed: impl Into<RichEmbed>) -> Self {
        self.with(|reply| reply.embed(embed))
    }

    /// Adds every embed of `embeds`, in order; see [`Reply::embed`].
    pub fn embeds<E: Into<RichEmbed>>(self, embeds: impl IntoIterator<Item = E>) -> Self {
        self.with(|reply| reply.embeds(embeds))
    }

    /// Removes every embed; see [`Reply::clear_embeds`].
    pub fn clear_embeds(self) -> Self {
        self.with(Reply::clear_embeds)
    }

    /// Adds a top-level component; see [`Reply::component`].
    pub fn component(self, component: impl Into<Component>) -> Self {
        self.with(|reply| reply.component(component))
    }

    /// Adds a button, next to the one before it; see [`Reply::button`].
    pub fn button(self, button: Button) -> Self {
        self.with(|reply| reply.button(button))
    }

    /// Adds buttons in a row of their own; see [`Reply::buttons`].
    pub fn buttons(self, buttons: impl IntoIterator<Item = Button>) -> Self {
        self.with(|reply| reply.buttons(buttons))
    }

    /// Adds a select menu; see [`Reply::select`].
    pub fn select(self, select: Select) -> Self {
        self.with(|reply| reply.select(select))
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

    /// Attaches every file of `files`, in order; see
    /// [`Reply::files`].
    pub fn files(self, files: impl IntoIterator<Item = Upload>) -> Self {
        self.with(|reply| reply.files(files))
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

    /// Sends the message as text-to-speech if `condition` is true and as a
    /// normal message if it is false; see [`Reply::tts_if`].
    pub fn tts_if(self, condition: bool) -> Self {
        self.with(|reply| reply.tts_if(condition))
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
            // A View whose render this is learns its message, for its
            // timeout.
            let shown = match self.answer {
                Answer::Ctx(ctx) => super::view::Views::shown_in(&self.reply)
                    .and_then(|id| Some((ctx.views().ok()?, id))),
                Answer::Responder(_) => None,
            };
            let handle = self.send().await?;
            if let Some((views, id)) = shown {
                views.sent(id, &handle);
            }
            Ok(handle)
        })
    }
}

impl ReplyBuilder<'_> {
    /// Sends the answer.
    async fn send(self) -> Result<ReplyHandle> {
        let (responder, ctx) = match self.answer {
            Answer::Responder(responder) => (responder, None),
            Answer::Ctx(ctx) => match ctx.shared_interaction() {
                Some(interaction) => (&interaction.responder, Some(ctx)),
                None => {
                    let handle = send_prefix(ctx, self.kind, self.reply).await?;
                    if let Some(after) = self.delete_after {
                        handle.delete_after(after)?;
                    }
                    return Ok(handle);
                }
            },
        };
        let handle = match self.kind {
            ReplyKind::Reply => responder.reply(self.reply).await?,
            ReplyKind::Followup => responder.followup(self.reply).await?,
            ReplyKind::Update => responder.update(self.reply).await?,
        };
        if let Some(ctx) = ctx {
            // The handle is new, so nothing has set its context yet.
            let _ = handle.inner.context.set(ctx.clone());
        }
        if let Some(after) = self.delete_after {
            handle.delete_after(after)?;
        }
        Ok(handle)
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
    /// The handler context the answer was sent through, for waiting for
    /// clicks and for followups; unset for an answer sent through a bare
    /// [`Responder`].
    context: OnceLock<Ctx>,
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

    /// A handle to the same message that does not keep the handler's
    /// context (and with it the client's shared values) alive, where it can
    /// do without.
    pub(crate) fn detached(&self) -> Self {
        match &self.inner.origin {
            Origin::Interaction(responder) => Self::new(
                Origin::Interaction(responder.clone()),
                self.inner.target,
                self.inner.ephemeral,
                self.cached_message(),
            ),
            Origin::Prefix(_) => self.clone(),
        }
    }

    fn new(origin: Origin, target: Target, ephemeral: bool, message: Option<Message>) -> Self {
        let context = OnceLock::new();
        if let Origin::Prefix(ctx) = &origin {
            let _ = context.set(ctx.clone());
        }
        Self {
            inner: Arc::new(HandleInner {
                origin,
                target,
                ephemeral,
                message: Mutex::new(message),
                context,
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
        reply.validate_edit_for(self.http())?;
        let files = reply.take_files();
        let message = match self.route()? {
            Route::Original(responder, application, token) => {
                responder
                    .http()
                    .api()
                    .update_original_interaction_response(application, token, reply.into())
                    .idempotent()
                    .files(&files)
                    .await?
            }
            Route::Webhook(responder, application, token, id) => {
                responder
                    .http()
                    .api()
                    .update_followup_message(application, token, id, reply.into())
                    .idempotent()
                    .files(&files)
                    .await?
            }
            Route::Bot(http, channel, id) => {
                http.api()
                    .update_message(channel, id, reply.into())
                    .idempotent()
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

    /// Deletes the message after the time `after`, in the background: the
    /// call returns at once.
    ///
    /// The wait is kept in memory. A bot that shuts down deletes the message
    /// right away, and one that crashes leaves it; for hours or days, use a
    /// durable job (`rda::jobs`). Discord lets the bot delete an ephemeral answer
    /// only within 15 minutes of the command. A failed deletion is logged,
    /// since the message is often gone already.
    ///
    /// # Errors
    ///
    /// An internal error when the context belongs to no client that could
    /// wait.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx) -> Result {
    /// let note = ctx.reply("Working on it...").await?;
    /// note.edit("Done.").await?;
    /// note.delete_after(secs(5))?;
    /// # Ok(()) }
    /// ```
    pub fn delete_after(&self, after: Duration) -> Result {
        let handle = self.clone();
        let work = async move { handle.delete().await };
        match (self.inner.context.get(), &self.inner.origin) {
            (Some(ctx), _) | (None, Origin::Prefix(ctx)) => {
                crate::helpers::later::later(ctx, after, work)
            }
            // Sent by an error handler or through the responder itself.
            (None, Origin::Interaction(responder)) => {
                crate::helpers::later::later_in(responder.tracker(), responder.http(), after, work);
                Ok(())
            }
        }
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
        match (self.inner.context.get(), &self.inner.origin) {
            (Some(ctx), _) | (None, Origin::Prefix(ctx)) => {
                ReplyBuilder::ctx(ctx, ReplyKind::Followup, reply.into())
            }
            (None, Origin::Interaction(responder)) => {
                ReplyBuilder::responder(responder, ReplyKind::Followup, reply.into())
            }
        }
    }

    /// Waits for the next click (or select choice) on this message.
    /// `.await` gives the click as a
    /// [`ComponentCtx`](super::component::ComponentCtx) to answer, or
    /// `None` when nobody clicked within the timeout (five minutes unless
    /// set with [`timeout`](super::collect::WaitForComponent::timeout)) or
    /// the client shut down.
    ///
    /// It is [`Ctx::wait_for_component`] on this message, with the same
    /// filters: without
    /// [`only_invoker`](super::collect::WaitForComponent::only_invoker) or
    /// [`user`](super::collect::WaitForComponent::user), anyone's click
    /// counts. The wait begins with this call, so a click right before the
    /// `.await` is not lost; a click it takes does not reach any
    /// `#[component]` handler.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Asks before deleting
    /// #[command]
    /// async fn purge(ctx: Ctx) -> Result {
    ///     let confirm = Component::row([Button::danger("Delete", "purge-confirm")]);
    ///     let question = ctx.reply("Delete everything?").component(confirm).await?;
    ///     let click = question.wait_for_click().only_invoker().timeout(secs(30)).await?;
    ///     if let Some(click) = click {
    ///         click.update("Deleted.").clear_components().await?;
    ///     } else {
    ///         question.edit(Reply::new().content("Cancelled.").clear_components()).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Ctx::wait_for_component`] (which works
    /// for a prefix command's answer too: the click is an interaction);
    /// and an internal error when the handle did not come from a handler's
    /// context (an answer sent through a bare [`Responder`] or
    /// [`ErrorCtx`](super::router::ErrorCtx)) or the message's ID is
    /// unknown (an answer in the body of an HTTP-mode response, where
    /// waits do not work anyway).
    #[cfg(feature = "gateway")]
    pub fn wait_for_click(&self) -> super::collect::WaitForComponent {
        super::collect::WaitForComponent::registered(self.register_wait())
    }

    /// Collects clicks (and select choices) on this message until a limit
    /// is reached: [`max`](super::collect::CollectComponents::max) clicks,
    /// the [`timeout`](super::collect::CollectComponents::timeout) (default
    /// five minutes), an [`idle`](super::collect::CollectComponents::idle)
    /// gap, or the client's shutdown. `.await` it for every click at the
    /// end, or take them one at a time with
    /// [`stream`](super::collect::CollectComponents::stream).
    ///
    /// It is [`Ctx::collect_components`] on this message, with the same
    /// filters and limits.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Counts clicks for a minute
    /// #[command]
    /// async fn clicker(ctx: Ctx) -> Result {
    ///     let button = Component::row([Button::primary("Click", "clicker")]);
    ///     let counter = ctx.reply("Clicks: 0").component(button).await?;
    ///     let mut clicks = counter.clicks().timeout(mins(1)).stream()?;
    ///     let mut count = 0;
    ///     while let Some(click) = clicks.next().await {
    ///         count += 1;
    ///         click.update(format!("Clicks: {count}")).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await` or at
    /// [`stream`](super::collect::CollectComponents::stream): as for
    /// [`wait_for_click`](Self::wait_for_click).
    #[cfg(feature = "gateway")]
    pub fn clicks(&self) -> super::collect::CollectComponents {
        super::collect::CollectComponents::registered(self.register_wait())
    }

    /// Waits for the next reaction on this message that `filter` accepts.
    /// `.await` gives the reaction, or `None` when none came within the
    /// timeout (five minutes unless set with
    /// [`timeout`](crate::event::WaitFor::timeout)) or the client shut
    /// down. Anyone's reaction counts; check
    /// [`user_id`](rda_model::gateway::MessageReactionAdd::user_id) in
    /// `filter` to take only the invoker's, and
    /// [`emoji`](rda_model::gateway::MessageReactionAdd::emoji) (with
    /// [`MessageReactionEmoji::is`](rda_model::message::MessageReactionEmoji::is))
    /// for the emoji.
    ///
    /// The bot's own reactions are skipped, so it can add the reactions
    /// to choose from first: a reaction by the message's author (the bot)
    /// does not count, when the handle knows the message or Discord names
    /// its author (it does for guild messages). The wait is registered
    /// now, so a reaction added before the `.await` is not missed.
    ///
    /// Reactions arrive only with the Guild Message Reactions intent
    /// (Direct Message Reactions in DMs); without it the wait runs out.
    /// Ephemeral messages cannot get reactions.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Asks with reactions
    /// #[command]
    /// async fn vote(ctx: Ctx) -> Result {
    ///     let question = ctx.reply("Ship it today?").await?;
    ///     let message = question.message().await?;
    ///     message.react(&ctx, "✅").await?;
    ///     message.react(&ctx, "❌").await?;
    ///     let invoker = ctx.user_id();
    ///     let answer = question
    ///         .wait_for_reaction(move |reaction| {
    ///             reaction.user_id == invoker && (reaction.emoji.is("✅") || reaction.emoji.is("❌"))
    ///         })
    ///         .timeout(secs(30))
    ///         .await?;
    ///     match answer {
    ///         Some(reaction) if reaction.emoji == "✅" => question.followup("Shipping.").await?,
    ///         Some(_) => question.followup("Not today.").await?,
    ///         None => question.followup("No answer.").await?,
    ///     };
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Ctx::wait_for`](crate::interaction::ctx::Ctx::wait_for)
    /// (outside a gateway client, or too many open waits); an internal
    /// error when the handle did not come from a handler's context, the
    /// message's ID is unknown (fetch it with [`message`](Self::message)
    /// first), or the message is ephemeral.
    #[cfg(feature = "gateway")]
    pub fn wait_for_reaction<F>(
        &self,
        filter: F,
    ) -> crate::event::WaitFor<crate::event::ReactionAdd>
    where
        F: Fn(&crate::event::ReactionAdd) -> bool + rda_base::rt::MaybeSend + 'static,
    {
        use crate::event::WaitFor;
        let Some(ctx) = self.inner.context.get() else {
            return WaitFor::failed(Error::internal(
                "waiting for reactions needs a handle from a handler's `reply`, `followup` or \
                 `update`; use `ctx.wait_for::<ReactionAdd, _>(..)` instead",
            ));
        };
        if self.is_ephemeral() {
            return WaitFor::failed(Error::internal(
                "an ephemeral message cannot get reactions, so no reaction can be waited for",
            ));
        }
        let Some(message) = self.message_id() else {
            return WaitFor::failed(Error::internal(
                "the message's ID is unknown, so its reactions cannot be told apart; fetch it \
                 with `handle.message().await?` first",
            ));
        };
        let author = self.cached().map(|sent| sent.author.id);
        ctx.wait_for(move |reaction: &crate::event::ReactionAdd| {
            reaction.message_id == message
                && author.or(reaction.message_author_id) != Some(reaction.user_id)
                && filter(reaction)
        })
    }

    /// Registers a wait for clicks on the message.
    #[cfg(feature = "gateway")]
    fn register_wait(&self) -> Result<super::collect::Pending> {
        let Some(ctx) = self.inner.context.get() else {
            return Err(Error::internal(
                "waiting for clicks needs a handle from a handler's `reply`, `followup` or \
                 `update`; use `ctx.wait_for_component(..)` with the message instead",
            ));
        };
        let Some(message) = self.message_id() else {
            return Err(Error::internal(
                "the message's ID is unknown, so its clicks cannot be told apart; fetch it with \
                 `handle.message().await?` and use `ctx.wait_for_component(&message)`",
            ));
        };
        super::collect::register(ctx, super::collect::ComponentSource::Message(message))
    }

    /// The REST client the message is edited with.
    pub(crate) fn http(&self) -> &rda_http::client::Http {
        match &self.inner.origin {
            Origin::Prefix(ctx) => ctx.http(),
            Origin::Interaction(responder) => responder.http(),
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
