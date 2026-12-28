//! [`Ctx`], the context a command runs with, and extractors: parameters
//! filled from the context instead of from the command's options.
//!
//! A `#[command]` takes either `Ctx` or the raw [`IncomingInteraction`] as its
//! first parameter. Every later parameter is an option, an
//! [`Args`](super::command::Args) group or an extractor ([`Extract`]), such
//! as [`State`]:
//!
//! ```
//! use rda::interaction::ctx::{Ctx, State};
//!
//! struct Greeting(String);
//!
//! /// Says hello
//! #[rda::command]
//! async fn hello(ctx: Ctx, State(greeting): State<Greeting>, name: String) -> rda::Result {
//!     ctx.reply(format!("{}, {name}!", greeting.0)).await?;
//!     Ok(())
//! }
//!
//! # fn routes(router: rda::interaction::router::Router) -> rda::interaction::router::Router {
//! router.state(Greeting("Hello".into())).register(hello)
//! # }
//! ```

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_model::id::{ChannelId, GenericId, GuildId, InteractionId, UserId};
use rda_model::interaction::{InteractionDetails, Parsed};
use rda_model::message::Message;
use rda_model::permissions::Permissions;
use rda_model::user::Locale;

use super::IncomingInteraction;
use super::command::Options;
use super::needs::StateNeeds;
use super::reply::{ReplyBuilder, ReplyHandle, ReplyKind};
use super::worker::Invoker;
use crate::context::FromContext;
use crate::error::{Error, Result};
use crate::sync::SharedAny;

pub use super::guild_state::GuildState;

/// The message for a guild-only operation used outside a guild.
pub const GUILD_ONLY: &str = "This only works in a server.";

/// The message for a DM-only command used in a server.
pub(crate) const DM_ONLY: &str = "This only works in DMs.";

/// The English text of the error for a user who is not in a voice
/// channel, from [`Ctx::voice_channel`].
#[cfg(feature = "cache")]
const NOT_IN_VOICE: &str = "You are not in a voice channel.";

/// Shared values provided with [`Router::state`](super::router::Router::state),
/// one per type. Each is stored as an `Arc<T>`, so a lookup clones the
/// `Arc` out of a borrow (an `Arc<dyn Any>` without `Send + Sync`, as on
/// wasm32, cannot be downcast directly).
#[derive(Clone, Default)]
pub(crate) struct States(Arc<HashMap<TypeId, Arc<SharedAny>>>);

impl States {
    /// Adds `value`, replacing an earlier value of the same type.
    pub(crate) fn insert<T: MaybeSend + MaybeSync + 'static>(&mut self, value: T) {
        Arc::make_mut(&mut self.0).insert(TypeId::of::<T>(), Arc::new(Arc::new(value)));
    }

    /// Changes the value of type `T`, made with `T::default()` when there is
    /// none; `false` when it is in use already.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn update<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) -> bool {
        let value = Arc::make_mut(&mut self.0)
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(Arc::new(T::default())));
        let value = Arc::get_mut(value)
            .and_then(|value| value.downcast_mut::<Arc<T>>())
            .and_then(Arc::get_mut);
        let Some(value) = value else { return false };
        change(value);
        true
    }

    /// Whether there is a value of the type `id`.
    #[cfg_attr(
        not(any(
            all(feature = "gateway", not(target_arch = "wasm32")),
            feature = "http-mode"
        )),
        allow(dead_code)
    )]
    pub(crate) fn contains(&self, id: TypeId) -> bool {
        self.0.contains_key(&id)
    }

    /// What to do about the type `id`, called `name`, that has no value.
    #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
    pub(crate) fn missing(id: TypeId, name: &str) -> String {
        #[cfg(feature = "cache")]
        if id == TypeId::of::<rda_cache::Cache>() {
            return "the cache is shared as `Arc<Cache>`: take an `Arc<Cache>` parameter, or \
                    use `ctx.cache()`, instead of `State<Cache>`"
                .to_owned();
        }
        format!(
            "no state of type `{name}` was provided; add it with `.state(..)` on the client \
             builder (or the router)"
        )
    }

    /// The value of type `T`.
    pub(crate) fn get<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
        let value = self.0.get(&TypeId::of::<T>()).ok_or_else(|| {
            Error::not_provided(Self::missing(TypeId::of::<T>(), type_name::<T>()))
        })?;
        let value = value
            .downcast_ref::<Arc<T>>()
            .cloned()
            .ok_or_else(|| Error::internal("state map holds a value of the wrong type"))?;
        Ok(State(value))
    }

    /// The value of type `T`, borrowed.
    pub(crate) fn peek<T: MaybeSend + MaybeSync + 'static>(&self) -> Option<&T> {
        let value = self.0.get(&TypeId::of::<T>())?;
        value.downcast_ref::<Arc<T>>().map(|value| &**value)
    }
}

impl fmt::Debug for States {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("States")
            .field("count", &self.0.len())
            .finish()
    }
}

/// A shared value provided with
/// [`Router::state`](super::router::Router::state), as a command
/// parameter or from [`Ctx::state`].
///
/// It derefs to the value, which is shared (an `Arc` inside), so cloning a
/// `State` is cheap and the value does not have to be `Clone`. For a value
/// that changes, put the synchronization inside it (an atomic, a mutex or a
/// database pool).
///
/// The field is public so a parameter can destructure it:
/// `State(db): State<Db>` gives the `Arc<Db>`.
pub struct State<T: ?Sized>(pub Arc<T>);

impl<T: ?Sized> State<T> {
    /// The shared value itself.
    pub fn into_inner(self) -> Arc<T> {
        self.0
    }
}

impl<T: ?Sized> Clone for State<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: ?Sized> Deref for State<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for State<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

pub use super::extension::Extension;

/// Where a command use came from: see [`Ctx::origin`].
///
/// A command registered with `#[command(prefix)]` runs both as a slash
/// command and from a message such as `!roll 20`; the handler gets the
/// same [`Ctx`] either way and can tell the two apart here.
///
/// # Examples
///
/// ```
/// use rda::interaction::ctx::{Ctx, Origin};
///
/// fn source(ctx: &Ctx) -> &'static str {
///     match ctx.origin() {
///         Origin::Interaction(_) => "a slash command",
///         Origin::Message(_) => "a message",
///         _ => "something else",
///     }
/// }
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Origin<'a> {
    /// An interaction: a slash command, a context-menu command, or a
    /// component or modal (through their contexts).
    Interaction(&'a IncomingInteraction),
    /// A message that invoked a prefix command (`#[command(prefix)]`),
    /// as Discord sent it in `MESSAGE_CREATE`.
    Message(&'a rda_model::gateway::MessageCreate),
}

impl<'a> Origin<'a> {
    /// Whether the use came from an interaction.
    pub fn is_interaction(&self) -> bool {
        matches!(self, Self::Interaction(_))
    }

    /// Whether the use came from a message (a prefix command).
    pub fn is_message(&self) -> bool {
        matches!(self, Self::Message(_))
    }

    /// The interaction, if the use came from one.
    pub fn interaction(&self) -> Option<&'a IncomingInteraction> {
        match self {
            Self::Interaction(interaction) => Some(interaction),
            Self::Message(_) => None,
        }
    }

    /// The invoking message, if the use came from a prefix command.
    pub fn message(&self) -> Option<&'a rda_model::gateway::MessageCreate> {
        match self {
            Self::Message(message) => Some(message),
            Self::Interaction(_) => None,
        }
    }
}

/// The context of a command: the interaction it answers (or, for a prefix
/// command, the message that invoked it), with shortcuts for replying, the
/// invoking user and guild, and shared state.
///
/// A `Ctx` is cheap to clone (an `Arc` inside) and `'static`, so it can be
/// moved into a spawned task. Every clone answers the same use.
///
/// For a prefix command ([`origin`](Self::origin) is
/// [`Origin::Message`]) the answers become channel messages:
/// [`reply`](Self::reply) replies to the invoking message,
/// [`followup`](Self::followup) posts in its channel,
/// [`defer`](Self::defer) shows the typing indicator, ephemeral answers
/// follow [`PrefixConfig::ephemeral`](super::prefix::PrefixConfig::ephemeral),
/// and what must answer the invocation itself with an interaction
/// (modals, Activities) fails with
/// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction).
/// Components on the messages it sends work as for a slash command: a
/// click is an interaction, so Views, waits for a component, paginators
/// and confirmations answer it, and a click can open a modal.
#[derive(Clone)]
pub struct Ctx {
    source: Source,
    invoker: Arc<Invoker>,
    channel: ChannelId,
}

/// What a [`Ctx`] answers.
#[derive(Clone)]
enum Source {
    Interaction(Arc<IncomingInteraction>),
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    Message(Arc<super::prefix::MessageSource>),
}

impl Ctx {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Object": `member` (with `user`) in a guild, `user` in a
    // DM; only PING interactions have neither. change-log.mdx (2022):
    // interactions contain a partial `channel` object with its `id`; a
    // PING, which has no context, is the only interaction without one.
    /// The context for `interaction`.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the interaction names no user or no
    /// channel, which Discord only does for PING interactions.
    pub fn new(interaction: IncomingInteraction) -> Result<Self> {
        let invoker = interaction
            .invoker()
            .cloned()
            .ok_or_else(|| Error::internal("the interaction has no user"))?;
        let channel = interaction
            .core
            .channel_id
            .ok_or_else(|| Error::internal("the interaction names no channel"))?;
        Ok(Self {
            source: Source::Interaction(Arc::new(interaction)),
            invoker,
            channel,
        })
    }

    /// The context of a prefix command invoked by `source`'s message.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn from_message(source: super::prefix::MessageSource) -> Self {
        let message = &source.message;
        // discord: developers/resources/message.mdx, "Message Create": a
        // guild message carries the author's `member` without its user.
        let member = message.guild_id.zip(message.member.as_ref());
        let member = member.and_then(|(guild_id, member)| {
            // The same fields as an interaction's membership, so it reads
            // as one; `None` (no membership) if that ever fails.
            let mut json = rda_model::json::to_vec(member).ok()?;
            let member = rda_model::json::from_slice(&mut json).ok()?;
            Some(super::resolved::Member {
                guild_id,
                user: message.author.clone(),
                member,
                permissions: None,
            })
        });
        let invoker = Arc::new(Invoker {
            user: message.author.clone(),
            member,
            cooldowns: std::sync::Mutex::default(),
            extensions: super::extension::Extensions::default(),
            #[cfg(feature = "gateway")]
            prompts: std::sync::atomic::AtomicU32::default(),
        });
        Self {
            invoker,
            channel: source.message.channel_id,
            source: Source::Message(Arc::new(source)),
        }
    }

    /// Where this use came from: an interaction, or a message that invoked
    /// a prefix command. See [`Origin`].
    pub fn origin(&self) -> Origin<'_> {
        match &self.source {
            Source::Interaction(interaction) => Origin::Interaction(interaction),
            Source::Message(source) => Origin::Message(&source.message),
        }
    }

    /// The interaction this context answers, or `None` for a prefix
    /// command ([`Origin::Message`]), which has no interaction.
    ///
    /// Commands with the `prefix` key and command middleware
    /// ([`point::Command`](crate::middleware::point::Command)) run for
    /// both kinds of use, so they should prefer the accessors that work
    /// for both ([`command_name`](Self::command_name),
    /// [`user_id`](Self::user_id), [`guild_id`](Self::guild_id),
    /// [`channel_id`](Self::channel_id), [`locale`](Self::locale)) and the
    /// answers ([`reply`](Self::reply), [`followup`](Self::followup),
    /// [`defer`](Self::defer)), and match on [`origin`](Self::origin) for
    /// the rest. In a slash-only command `?` with
    /// [`Error::needs_interaction`] turns the `None` into an error the
    /// user sees as "This only works with the slash command.".
    ///
    /// Component and modal contexts
    /// ([`ComponentCtx`](super::component::ComponentCtx),
    /// [`ModalCtx`](super::modal::ModalCtx)) always answer an interaction:
    /// their own `interaction()` returns it directly.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::ctx::Ctx;
    /// use rda::middleware;
    ///
    /// let audit = middleware::command(async |ctx: Ctx, next| {
    ///     let interaction_id = ctx.interaction().map(|interaction| interaction.core.id);
    ///     let _ = interaction_id; // `None` for a prefix use
    ///     next.run(ctx).await
    /// });
    /// # let _ = audit;
    /// ```
    pub fn interaction(&self) -> Option<&IncomingInteraction> {
        self.shared_interaction().map(|interaction| &**interaction)
    }

    /// The interaction, shared, for the contexts that wrap a `Ctx`.
    pub(crate) fn shared_interaction(&self) -> Option<&Arc<IncomingInteraction>> {
        match &self.source {
            Source::Interaction(interaction) => Some(interaction),
            Source::Message(_) => None,
        }
    }

    /// The message source, for a prefix command.
    pub(crate) fn message_source(&self) -> Option<&super::prefix::MessageSource> {
        match &self.source {
            Source::Message(source) => Some(source),
            Source::Interaction(_) => None,
        }
    }

    /// The route this use went to.
    fn route_origin(&self) -> Option<&Arc<super::router::RouteOrigin>> {
        match &self.source {
            Source::Interaction(interaction) => interaction.origin.as_ref(),
            Source::Message(source) => Some(&source.origin),
        }
    }

    /// The route whose settings the Views opened here get: the one this use
    /// went to, or for a click or form that a wait took, that of the
    /// handler that waited.
    pub(crate) fn opener(&self) -> Option<&Arc<super::router::RouteOrigin>> {
        self.route_origin()
            .or_else(|| self.interaction()?.opener.as_ref())
    }

    /// What every context of this use shares.
    pub(crate) fn this_use(&self) -> &Arc<super::one_use::OneUse> {
        match &self.source {
            Source::Interaction(interaction) => &interaction.this_use,
            Source::Message(source) => &source.this_use,
        }
    }

    /// Whether the answers are ephemeral unless the handler says otherwise.
    #[cfg(feature = "gateway")]
    pub(crate) fn answers_privately(&self) -> bool {
        match &self.source {
            Source::Interaction(interaction) => interaction.responder.is_ephemeral_by_default(),
            Source::Message(source) => source.ephemeral_by_default,
        }
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it (see [`shards`](crate::shards)). Empty
    /// when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(self.states())
    }

    /// The time between the shard of this server's last heartbeat and
    /// Discord's answer, the number a `/ping` command shows; the average of
    /// all shards outside a server. `None` until the first answer, within about 41
    /// seconds of connecting, and when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_from(self.states(), self.guild_id().ok())
    }

    /// The shared values.
    pub(crate) fn states(&self) -> &States {
        match &self.source {
            Source::Interaction(interaction) => &interaction.states,
            Source::Message(source) => &source.states,
        }
    }

    /// The values stored for this use.
    pub(crate) fn extensions(&self) -> &super::extension::Extensions {
        &self.invoker.extensions
    }

    /// The tracker for tasks this use spawns: the interaction's worker's,
    /// or for a prefix command the one the client gave the router.
    pub(crate) fn tracker(&self) -> crate::sync::TaskTracker {
        match &self.source {
            Source::Interaction(interaction) => interaction.responder.tracker().clone(),
            Source::Message(source) => super::background::tracker_or_new(&source.states),
        }
    }

    /// The client's outgoing middleware; `None` when there are none.
    pub(crate) fn outgoing_chain(
        &self,
    ) -> Option<&crate::middleware::Chain<crate::middleware::point::Outgoing>> {
        match &self.source {
            Source::Interaction(interaction) => interaction.responder.outgoing_chain(),
            Source::Message(source) => source.outgoing.as_ref(),
        }
    }

    /// The name a shared cooldown without its own name is counted under:
    /// the command's name, with the kind before it for a context menu
    /// command.
    fn cooldown_name(&self) -> String {
        use rda_model::interaction::ApplicationCommandType;

        let name = match (self.command_name(), self.route_origin()) {
            (Some(command), _) => command,
            (None, Some(origin)) => &origin.label,
            (None, None) => "unnamed",
        };
        let kind = match &self.source {
            Source::Interaction(interaction) => interaction.core.command_type,
            Source::Message(_) => None,
        };
        match kind {
            Some(ApplicationCommandType::User) => format!("user/{name}"),
            Some(ApplicationCommandType::Message) => format!("message/{name}"),
            _ => name.to_owned(),
        }
    }

    /// The name of the command, as registered (not an alias).
    pub fn command_name(&self) -> Option<&str> {
        match &self.source {
            Source::Interaction(interaction) => interaction.core.name.as_deref(),
            Source::Message(source) => Some(&source.command),
        }
    }

    /// The prefix a prefix command was invoked with, as typed: `"!"` for
    /// `!roll 20`, `"bot "` for a prefix with a space, or the bot's
    /// mention followed by a space (`"<@80351110224678912> "`) for
    /// `@Bot roll 20`, so that `format!("{prefix}roll")` reads as the user
    /// would type it. `None` for an interaction.
    ///
    /// Use it to show commands the way the user writes them, such as in a
    /// usage message; with several prefixes (or a per-server one) it is
    /// the one this user just used.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows how to roll
    /// #[command(prefix)]
    /// async fn how(ctx: Ctx) -> Result {
    ///     let prefix = ctx.prefix().unwrap_or("/");
    ///     ctx.reply(format!("Type `{prefix}roll 20` to roll a d20.")).await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn prefix(&self) -> Option<&str> {
        match &self.source {
            Source::Interaction(_) => None,
            Source::Message(source) => Some(&source.trigger),
        }
    }

    /// Whether this is a prefix command that already ran for an earlier
    /// text of the same message and runs again because the user edited it
    /// ([`PrefixConfig::edit_tracking`](super::prefix::PrefixConfig::edit_tracking)).
    ///
    /// Use it to do only what an edit should do again, for example to
    /// change the entry the first run made instead of adding another one.
    /// A command runs again only with the key `rerun_on_edit`
    /// ([`PrefixSpec::rerun_on_edit`](super::prefix::PrefixSpec::rerun_on_edit)).
    ///
    /// `false` for interactions, without edit tracking, for the first run,
    /// and when the message ran another command before or none (a typo in
    /// the name, a parameter that could not be read, a check that refused
    /// the use).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn add_note(_ctx: &Ctx, _text: &str) -> Result { Ok(()) }
    /// # async fn change_note(_ctx: &Ctx, _text: &str) -> Result { Ok(()) }
    /// /// Saves a note
    /// #[command(prefix)]
    /// async fn note(ctx: Ctx, #[option(rest)] text: String) -> Result {
    ///     if ctx.is_rerun() {
    ///         change_note(&ctx, &text).await?;
    ///     } else {
    ///         add_note(&ctx, &text).await?;
    ///     }
    ///     ctx.reply("Saved.").await?;
    ///     Ok(())
    /// }
    /// # let _ = note;
    /// ```
    pub fn is_rerun(&self) -> bool {
        self.message_source().is_some_and(|source| source.rerun)
    }

    /// What the user typed to invoke the command, without its options:
    /// the prefix and the command's (and subcommands') names as typed,
    /// aliases included (`"!r"`, `"!cfg put"`, `"<@80351110224678912> roll"`),
    /// or for a slash command its full name (`"/config set"`). For a
    /// context menu command it is the command's name.
    ///
    /// Use it in usage and error messages, so they show the form the user
    /// knows:
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Rolls a die
    /// #[command(prefix, aliases = ["r"])]
    /// async fn roll(ctx: Ctx, sides: Option<i64>) -> Result {
    ///     let Some(sides) = sides else {
    ///         ctx.reply(format!("Usage: `{} <sides>`", ctx.invocation())).await?;
    ///         return Ok(());
    ///     };
    ///     ctx.reply(format!("You rolled a {}.", sides / 2)).await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn invocation(&self) -> String {
        use rda_model::interaction::ApplicationCommandType;

        match &self.source {
            Source::Interaction(interaction) => {
                let name = interaction.core.name.as_deref().unwrap_or_default();
                if matches!(
                    interaction.core.command_type,
                    Some(ApplicationCommandType::User | ApplicationCommandType::Message)
                ) {
                    return name.to_owned();
                }
                let mut invocation = format!("/{name}");
                for part in Options::of(interaction).subcommand() {
                    invocation.push(' ');
                    invocation.push_str(part);
                }
                invocation
            }
            Source::Message(source) => {
                let content = source.message.content.as_str();
                // The arguments are what is left of the text after the
                // trigger and the names, so the text before them is the
                // invocation as typed.
                match content.strip_suffix(source.arguments.as_str()) {
                    Some(typed) if !typed.trim().is_empty() => typed.trim().to_owned(),
                    _ => format!("{}{}", source.trigger, source.command),
                }
            }
        }
    }

    /// The REST client, for Discord calls the context has no helper for.
    ///
    /// The client is the raw transport layer: it knows nothing of the
    /// client that runs this handler. Messages sent with it directly
    /// (`channel.send(ctx.http(), ..)` or `ctx.http().api()`) skip the
    /// client's outgoing middleware and with it the client-wide
    /// `allowed_mentions` default, so they ping nobody unless the message
    /// itself allows it; and the helpers called with it skip the
    /// permission preflight. Pass the context to the helpers instead
    /// (`channel.send(&ctx, ..)`, see [`ext`](crate::ext)) to keep both.
    pub fn http(&self) -> &rda_http::client::Http {
        match &self.source {
            Source::Interaction(interaction) => interaction.responder.http(),
            Source::Message(source) => &source.http,
        }
    }

    /// The interaction itself, without copying if this is the only clone
    /// of the context.
    ///
    /// # Errors
    ///
    /// The context itself, unchanged, when it answers a prefix command
    /// ([`Origin::Message`]), which has no interaction.
    pub fn into_interaction(self) -> std::result::Result<IncomingInteraction, Self> {
        match self.source {
            Source::Interaction(interaction) => {
                Ok(Arc::try_unwrap(interaction).unwrap_or_else(|shared| (*shared).clone()))
            }
            source @ Source::Message(_) => Err(Self {
                source,
                invoker: self.invoker,
                channel: self.channel,
            }),
        }
    }

    /// The ID of the user who used the command; the same as
    /// `ctx.user().id`.
    pub fn user_id(&self) -> UserId {
        self.invoker.user.id
    }

    /// The user who used the command: the interaction's user, or the
    /// author of the message that invoked a prefix command. Discord sends
    /// it with every use, so reading it makes no request and is never
    /// stale. Take an [`Author`] parameter to get it as a command
    /// parameter instead.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Says hello
    /// #[command]
    /// async fn hello(ctx: Ctx) -> Result {
    ///     ctx.reply(format!("Hello, {}!", ctx.user().username)).await?;
    ///     Ok(())
    /// }
    /// # let _ = hello;
    /// ```
    pub fn user(&self) -> &rda_model::user::User {
        &self.invoker.user
    }

    /// The server membership of the user who used the command, as Discord
    /// sent it with the use: nickname, roles, join date and, for an
    /// interaction, the member's [permissions](super::resolved::Member::permissions)
    /// in the channel (overwrites included). Reading it makes no request
    /// and is never stale.
    ///
    /// For a prefix command the membership comes from the message, which
    /// carries no permissions. Use `.ok()` where a DM is fine too.
    ///
    /// This is the same [`Member`](super::resolved::Member) type a USER
    /// option reads as. For the cached member or a member of someone else,
    /// use [`resolve`]`().member(..)`.
    ///
    #[cfg_attr(feature = "cache", doc = "[`resolve`]: Self::resolve")]
    #[cfg_attr(not(feature = "cache"), doc = "[`resolve`]: crate#feature-flags")]
    ///
    /// # Errors
    ///
    /// A user [`Error`] ("This only works in a server.") outside a
    /// server, so `?` answers the user; also for a message sent by a
    /// webhook, which has no member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows your name in this server
    /// #[command(guild_only)]
    /// async fn whoami(ctx: Ctx) -> Result {
    ///     let member = ctx.member()?;
    ///     ctx.reply(format!("You are {}.", member.display_name())).await?;
    ///     Ok(())
    /// }
    /// # let _ = whoami;
    /// ```
    pub fn member(&self) -> Result<&super::resolved::Member> {
        self.invoker
            .member
            .as_ref()
            .ok_or_else(|| Error::user_text(crate::texts::GUILD_ONLY, GUILD_ONLY))
    }

    /// The snowflake ID of this use: the interaction's ID, or the ID of
    /// the message that invoked a prefix command. It is different for
    /// every use and carries the time of the use, so it serves as a key
    /// for per-use data (a custom ID that must be unique, a log line) or
    /// as a seed.
    ///
    /// [`interaction_id`](Self::interaction_id) gives the typed
    /// interaction ID where only an interaction will do.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Rolls a six-sided die
    /// #[command]
    /// async fn roll(ctx: Ctx) -> Result {
    ///     // Not random, but different for every use.
    ///     let number = ctx.id().get() % 6 + 1;
    ///     ctx.reply(format!("You rolled a {number}.")).await?;
    ///     Ok(())
    /// }
    /// # let _ = roll;
    /// ```
    pub fn id(&self) -> GenericId {
        match &self.source {
            Source::Interaction(interaction) => interaction.core.id.cast(),
            Source::Message(source) => source.message.id.cast(),
        }
    }

    /// What the custom IDs of the next confirmation or paginator start with:
    /// different for each one of this handler. `kind` says which it is.
    #[cfg(feature = "gateway")]
    pub(crate) fn next_prompt(&self, kind: &str) -> String {
        let before = self
            .invoker
            .prompts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A command that runs again after an edit has the same message.
        let run = self.run().map_or(0, |run| run.number());
        match (before, run) {
            (0, 0) => format!("rda:{kind}:{}:", self.id()),
            (_, 0) => format!("rda:{kind}:{}.{before}:", self.id()),
            _ => format!("rda:{kind}:{}.{before}.{run}:", self.id()),
        }
    }

    /// Which run of a prefix command this is, with edit tracking.
    pub(crate) fn run(&self) -> Option<&super::prefix::edits::Run> {
        self.message_source()?.run.as_ref()
    }

    /// The ID of the interaction this context answers; `None` for a
    /// prefix command, which has no interaction. See also
    /// [`id`](Self::id), which has a value for both.
    pub fn interaction_id(&self) -> Option<InteractionId> {
        self.interaction().map(|interaction| interaction.core.id)
    }

    /// The guild the command was used in.
    ///
    /// # Errors
    ///
    /// A user [`Error`] ("This only works in a server.") outside a guild,
    /// so `?` answers the user. Make the whole command guild-only with
    /// `#[command(guild_only)]` to hide it from DMs instead.
    pub fn guild_id(&self) -> Result<GuildId> {
        self.maybe_guild_id()
            .ok_or_else(|| Error::user_text(crate::texts::GUILD_ONLY, GUILD_ONLY))
    }

    /// The cached custom model `M` of the user who used the command, in
    /// the guild it was used in: a slim member representation registered
    /// with [`CachePolicy::member_model`](rda_cache::CachePolicy::member_model).
    /// `None` outside a guild, with the cache off, when `M` was never
    /// registered, or when its member policy did not select the user.
    ///
    /// Lower-level equivalent: take `Arc<Cache>` as a parameter and call
    /// [`Cache::member_model`](rda_cache::Cache::member_model).
    #[cfg(feature = "cache")]
    pub fn member_model<M: rda_cache::CacheModel<rda_cache::CachedMember>>(
        &self,
    ) -> Option<Arc<M>> {
        cache_from(self.states())
            .ok()?
            .member_model::<M>(self.maybe_guild_id()?, self.user_id())
    }

    /// The guild, if the command was used in one.
    pub(crate) fn maybe_guild_id(&self) -> Option<GuildId> {
        match &self.source {
            Source::Interaction(interaction) => interaction.core.guild_id,
            Source::Message(source) => source.message.guild_id,
        }
    }

    /// The channel the command, component or modal was used in: the
    /// interaction's channel, or the channel of the message that invoked
    /// a prefix command. Discord names it for every use, so reading it
    /// makes no request and it is always there (a DM is a channel too).
    pub fn channel_id(&self) -> ChannelId {
        self.channel
    }

    /// The guild the command was used in, with its metadata, roles,
    /// emojis and stickers, looked up through [`resolve`](Self::resolve): from the client's
    /// cache when it holds the guild (no request), else from the external
    /// store, else with a REST request each time (a guild fetched over
    /// REST is not added to the cache).
    ///
    /// A cached guild is as current as the gateway events the bot
    /// received; a fetched one as of the request. Use it for display and
    /// lookups; for the guild's ID alone, [`guild_id`](Self::guild_id)
    /// costs nothing. Take a [`CurrentGuild`] parameter to get it as a
    /// command parameter instead.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows the server's name
    /// #[command]
    /// async fn server(ctx: Ctx) -> Result {
    ///     let guild = ctx.guild().await?;
    ///     ctx.reply(format!("This is {}.", guild.name)).await?;
    ///     Ok(())
    /// }
    /// # let _ = server;
    /// ```
    ///
    /// # Errors
    ///
    /// A user [`Error`] ("This only works in a server.") outside a guild,
    /// as for [`guild_id`](Self::guild_id); otherwise as for
    /// [`Resolver::guild`](crate::resolve::Resolver::guild), such as a
    /// REST error for a guild the bot is not in (a user-installed app's
    /// command used in a foreign server).
    #[cfg(feature = "cache")]
    pub async fn guild(&self) -> Result<Arc<rda_model::guild::Guild>> {
        let guild = self.guild_id()?;
        self.resolve().guild(guild).await
    }

    /// The channel the command was used in: a server channel, a thread,
    /// or a DM.
    ///
    /// A server channel or thread is looked up through
    /// [`resolve`](Self::resolve): from the client's cache when it holds
    /// it (no request), else from the external store, else with a REST
    /// request, whose answer is offered to the cache. A DM, which the
    /// cache does not keep, always costs a REST request. As with
    /// [`guild`](Self::guild), a cached channel is as current as the
    /// gateway events the bot received. The value is a copy; for the ID
    /// alone, [`channel_id`](Self::channel_id) costs nothing. Take a
    /// [`CurrentChannel`] parameter to get it as a command parameter
    /// instead.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows where you are
    /// #[command]
    /// async fn here(ctx: Ctx) -> Result {
    ///     let text = match ctx.channel().await? {
    ///         Channel::Guild(channel) => format!("You are in #{}.", channel.name),
    ///         Channel::Thread(thread) => format!("You are in the thread {}.", thread.name),
    ///         _ => "You are in a DM.".to_owned(),
    ///     };
    ///     ctx.reply(text).await?;
    ///     Ok(())
    /// }
    /// # let _ = here;
    /// ```
    ///
    /// # Errors
    ///
    /// As for [`Resolver::channel`](crate::resolve::Resolver::channel)
    /// and [`Resolver::thread`](crate::resolve::Resolver::thread), such as
    /// a REST error for a channel the bot cannot see.
    #[cfg(feature = "cache")]
    pub async fn channel(&self) -> Result<rda_model::channel::Channel> {
        use rda_model::channel::{Channel, ChannelType};

        let channel = self.channel_id();
        if self.maybe_guild_id().is_none() {
            return Ok(self.http().api().get_channel(channel).await?);
        }
        let resolver = self.resolve();
        match self.channel_kind() {
            Some(kind) if kind.is_thread() => {
                Ok(Channel::Thread((*resolver.thread(channel).await?).clone()))
            }
            Some(
                ChannelType::GuildText
                | ChannelType::GuildVoice
                | ChannelType::GuildCategory
                | ChannelType::GuildAnnouncement
                | ChannelType::GuildStageVoice
                | ChannelType::GuildDirectory
                | ChannelType::GuildForum
                | ChannelType::GuildMedia,
            ) => Ok(Channel::Guild((*resolver.channel(channel).await?).clone())),
            // A kind Discord did not send or RDA does not know: ask for
            // the channel as whatever it is.
            _ => Ok(self.http().api().get_channel(channel).await?),
        }
    }

    /// The voice channel the user who used the command is in, in the
    /// server it was used in: the channel a music or voice command joins.
    ///
    /// The user's voice state is looked up through
    /// [`resolve`](Self::resolve): from the client's cache when it keeps
    /// members' voice states (`CachePolicy::default().voice_states(true)`,
    /// no request), else from the external store, else with a REST
    /// request (`GET /guilds/{guild}/voice-states/{user}`), so it also
    /// works with voice states not cached. A cached voice state is as
    /// current as the gateway events the bot received.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Tells you where you are
    /// #[command(guild_only)]
    /// async fn where_am_i(ctx: Ctx) -> Result {
    ///     // Answers "You are not in a voice channel." for users who are not.
    ///     let channel = ctx.voice_channel().await?;
    ///     ctx.reply(format!("You are in {}.", channel.mention())).await?;
    ///     Ok(())
    /// }
    /// # let _ = where_am_i;
    /// ```
    ///
    /// # Errors
    ///
    /// A user [`Error`] ("This only works in a server.") outside a
    /// server, as for [`guild_id`](Self::guild_id); a user [`Error`]
    /// ("You are not in a voice channel.", framework text
    /// `rda-not-in-voice`, translated like the other framework texts)
    /// when the user is in none, so `?` answers the user; otherwise as
    /// for [`Resolver::voice_state`](crate::resolve::Resolver::voice_state),
    /// such as a REST error when Discord refuses to tell (for example for
    /// a channel the bot cannot see).
    #[cfg(feature = "cache")]
    pub async fn voice_channel(&self) -> Result<ChannelId> {
        let guild = self.guild_id()?;
        let state = self.resolve().voice_state(guild, self.user_id()).await?;
        state
            .and_then(|state| state.channel_id)
            .ok_or_else(|| Error::user_text(crate::texts::NOT_IN_VOICE, NOT_IN_VOICE))
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `channel` is the partial channel the
    // interaction was sent from; developers/events/gateway-events.mdx,
    // "Message Create": the optional `channel_type` of the message's
    // channel.
    /// The kind of channel the command was used in, if Discord said.
    #[cfg(feature = "cache")]
    fn channel_kind(&self) -> Option<rda_model::channel::ChannelType> {
        match &self.source {
            Source::Interaction(interaction) => interaction
                .payload
                .get("channel")?
                .get("type")?
                .as_i64()
                .map(rda_model::channel::ChannelType::from_value),
            Source::Message(source) => source.message.channel_type,
        }
    }

    /// The interaction's typed top-level fields (see
    /// [`IncomingInteraction::details`]): languages, the app's permissions, the
    /// context and the authorizing installations. `None` for a prefix
    /// command, which has no interaction.
    pub fn details(&self) -> Option<&InteractionDetails> {
        match &self.source {
            Source::Interaction(interaction) => Some(interaction.details()),
            Source::Message(_) => None,
        }
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `locale` (the user's selected language, on
    // every interaction but PING) and `guild_locale` (in a guild).
    /// The language the user has Discord set to (`Locale::EnUs`,
    /// `Locale::De`, ...; [`Locale::value`] gives the tag such as `"de"`).
    /// `None` if Discord sent none or sent something that is not a
    /// locale, which never stops the command, and always for a prefix
    /// command (messages carry no locale).
    pub fn locale(&self) -> Option<&Locale> {
        self.details()?.locale.as_ref()
    }

    /// The guild's preferred language; `None` outside a guild and for
    /// prefix commands. Use it for messages the whole server sees, and
    /// [`locale`](Self::locale) for messages only the user sees.
    pub fn guild_locale(&self) -> Option<&Locale> {
        self.details()?.guild_locale.as_ref()
    }

    /// The permissions the app has where the command was used: in the
    /// channel of a server, or the fixed set Discord grants in DMs. Check
    /// it before an action the bot may not be allowed to take there.
    /// `None` when Discord sent none or an unreadable value, and for
    /// prefix commands.
    pub fn app_permissions(&self) -> Option<Permissions> {
        self.details()?.app_permissions
    }

    /// The permissions of the user who ran the command, in the channel it
    /// was used in, overwrites included: the counterpart of
    /// [`app_permissions`](Self::app_permissions) for the user. Use
    /// [`Member::has_permission`](super::resolved::Member::has_permission)
    /// on [`member`](Self::member) to check one, with Administrator
    /// counting as all.
    ///
    /// `None` outside a server (Discord sends no member in DMs), when
    /// Discord sent none or an unreadable value, and for prefix commands
    /// (a message carries no permissions; check them from the cache).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows what you may do here
    /// #[command(guild_only)]
    /// async fn my_permissions(ctx: Ctx) -> Result {
    ///     let names = match ctx.user_permissions() {
    ///         Some(permissions) => permissions.names().to_string(),
    ///         None => "unknown".to_owned(),
    ///     };
    ///     ctx.reply(format!("Your permissions here: {names}")).ephemeral().await?;
    ///     Ok(())
    /// }
    /// # let _ = my_permissions;
    /// ```
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `member` (sent in a guild) includes
    // `permissions`, the member's permissions in the channel.
    pub fn user_permissions(&self) -> Option<Permissions> {
        self.member().ok()?.permissions
    }

    /// The permissions of member `user` in channel or thread `channel` of
    /// the guild this was used in, overwrites, timeout and implicit rules
    /// included: [`Resolver::permissions_in`](crate::resolve::Resolver::permissions_in)
    /// with the interaction's guild. The pieces come from the cache when
    /// it has them, else from the external store or Discord.
    ///
    /// For the user who used the interaction, in its own channel,
    /// [`user_permissions`](Self::user_permissions) reads the same answer
    /// from the payload without a lookup.
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild; the
    /// errors of [`Resolver::permissions_in`](crate::resolve::Resolver::permissions_in),
    /// such as `404` when `user` is not a member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Tells whether a member can read a channel
    /// #[command(guild_only)]
    /// async fn can_read(ctx: Ctx, member: UserId, channel: ChannelId) -> Result {
    ///     let permissions = ctx.permissions_in(member, channel).await?;
    ///     let can = permissions.contains(Permissions::VIEW_CHANNEL);
    ///     ctx.reply(format!("{}: {can}", member.mention())).ephemeral().await?;
    ///     Ok(())
    /// }
    /// # let _ = can_read;
    /// ```
    #[cfg(feature = "cache")]
    pub async fn permissions_in(&self, user: UserId, channel: ChannelId) -> Result<Permissions> {
        let guild = self.guild_id()?;
        self.resolve().permissions_in(guild, user, channel).await
    }

    /// The typed `message` from the client's translations
    /// ([`ClientBuilder::locales`](crate::client::ClientBuilder::locales))
    /// in the user's language. The structs come from
    /// [`i18n!`](crate::i18n!), so a misspelled key or a missing argument
    /// does not compile. Falls back to the default locale; returns the key
    /// itself when no translation has it or the client has no
    /// translations, so a gap shows up in the reply.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// rda::i18n!("locales"); // rolled = { $user } rolled a { $number }.
    ///
    /// let name = ctx.user_id().mention().to_string();
    /// ctx.reply(ctx.t(msg::Rolled { user: &name, number })).await?;
    /// ```
    #[cfg(feature = "i18n")]
    pub fn t<M: crate::i18n::Message>(&self, message: M) -> String {
        self.t_key(M::KEY, &message.args())
    }

    /// The message `key` in the user's language, with `args` filled in:
    /// [`t`](Self::t) for keys only known at run time.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, number: i64) -> rda::error::Result<()> {
    /// let name = ctx.user_id().mention().to_string();
    /// ctx.reply(ctx.t_key("rolled", &[("user", name.into()), ("number", number.into())]))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "i18n")]
    pub fn t_key(&self, key: &str, args: &[(&str, crate::i18n::Arg<'_>)]) -> String {
        match self.state::<crate::i18n::Locales>() {
            Ok(locales) => locales.message(self.locale(), key, args),
            Err(_) => key.to_owned(),
        }
    }

    /// The typed `message` from the client's translations in the guild's
    /// preferred language ([`guild_locale`](Self::guild_locale)): for
    /// text the whole server sees, such as a public announcement, where
    /// [`t`](Self::t) would pick the language of the user who ran the
    /// command.
    ///
    /// Falls back to the default locale outside a guild, for a prefix
    /// command (which has no guild locale) and when the guild's language
    /// has no translation; returns the key itself when no translation has
    /// it or the client has no translations.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// rda::i18n!("locales"); // event-starts = The event starts in { $minutes } minutes.
    ///
    /// let text = ctx.t_guild(msg::EventStarts { minutes: 10 });
    /// channel.send(&ctx, text).await?;
    /// ```
    #[cfg(feature = "i18n")]
    pub fn t_guild<M: crate::i18n::Message>(&self, message: M) -> String {
        match self.state::<crate::i18n::Locales>() {
            Ok(locales) => locales.translate(self.guild_locale(), &message),
            Err(_) => M::KEY.to_owned(),
        }
    }

    /// For a context-menu command, the ID of the user or message the menu
    /// was opened on; `None` for other commands. Take a [`Target`]
    /// parameter for the user or message itself.
    pub fn target_id(&self) -> Option<GenericId> {
        self.command_data()?.target_id
    }

    /// The typed command data of a slash or context-menu command, or an
    /// autocomplete request: the name, the option tree, the target and
    /// the resolved objects. `None` for a prefix command and for
    /// components and modals.
    pub fn command_data(&self) -> Option<&rda_model::interaction::CommandData> {
        match &self.source {
            Source::Interaction(interaction) => interaction.data().as_command(),
            Source::Message(_) => None,
        }
    }

    /// The command's options (see [`Options`]). A prefix command has
    /// none here: its parameters are read from the message text.
    pub fn options(&self) -> Options<'_> {
        match &self.source {
            Source::Interaction(interaction) => Options::of(interaction),
            Source::Message(_) => Options::empty(),
        }
    }

    /// The option `name` as a `T`: `Option<T>` for an optional option
    /// (`None` when the user left it out). For commands without macros;
    /// `#[command]` parameters read their options by themselves.
    ///
    /// # Errors
    ///
    /// As for [`Options::get`]: a required option that is missing or of
    /// another type.
    pub fn option<T: super::command::SlashOption>(&self, name: &str) -> Result<T> {
        self.options().get(name)
    }

    /// Waits for the first gateway event of type `E` that `filter`
    /// accepts, such as the user's next message; see
    /// [`EventCtx::wait_for`](crate::event::EventCtx::wait_for). Needs a
    /// gateway [`Client`](crate::client::Client); the event's intents must
    /// be enabled.
    #[cfg(feature = "gateway")]
    pub fn wait_for<E, F>(&self, filter: F) -> crate::event::WaitFor<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + MaybeSend + 'static,
    {
        crate::event::wait_for(self.states(), filter)
    }

    /// Waits for the next message the invoking user sends in this channel,
    /// for a command that asks something in chat. `.await` gives the
    /// message, or `None` when the time runs out (set it with
    /// [`timeout`](crate::event::WaitFor::timeout)).
    ///
    /// The message is not taken away from anybody: every wait of the user in
    /// this channel gets it, so when they use the command twice, one message
    /// answers both. Add `concurrency = per_member(1)` to a command that asks
    /// in chat. The bot's handlers get the message too, and an answer that
    /// starts with the prefix (`!stop`) also runs that command.
    ///
    /// The wait starts at the call, so call it before you ask. The client
    /// needs the intent for messages (`GUILD_MESSAGES`, or
    /// `DIRECT_MESSAGES` in DMs), and `MESSAGE_CONTENT` to read the text in
    /// a server. To ask without that intent, open a
    /// [modal](Self::show_modal).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Guess the number
    /// #[command]
    /// async fn guess(ctx: Ctx) -> Result {
    ///     let answer = ctx.wait_for_message().timeout(secs(30));
    ///     ctx.reply("I think of a number from 1 to 10. Which one?").await?;
    ///     match answer.await? {
    ///         Some(message) if message.content.trim() == "7" => {
    ///             message.reply("Right!").await?;
    ///         }
    ///         Some(message) => {
    ///             message.reply("No, it was 7.").await?;
    ///         }
    ///         None => {
    ///             ctx.followup("Too slow!").await?;
    ///         }
    ///     }
    ///     Ok(())
    /// }
    /// ```
    #[cfg(feature = "gateway")]
    pub fn wait_for_message(&self) -> crate::event::WaitFor<crate::event::MessageCreate> {
        let (user, channel) = (self.user_id(), self.channel_id());
        self.wait_for(move |message: &crate::event::MessageCreate| {
            message.author.id == user && message.channel_id == channel
        })
    }

    /// Collects every gateway event of type `E` that `filter` accepts
    /// until a limit is reached; see
    /// [`EventCtx::collect`](crate::event::EventCtx::collect).
    #[cfg(feature = "gateway")]
    pub fn collect<E, F>(&self, filter: F) -> crate::event::Collect<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + MaybeSend + 'static,
    {
        crate::event::collect(self.states(), filter)
    }

    #[cfg(feature = "gateway")]
    /// Waits for the next click (or select choice) on `source`: a sent
    /// [`Message`] or its ID (any component on it), or a custom ID (that
    /// component on any message); see
    /// [`ComponentSource`](super::collect::ComponentSource). `.await` gives
    /// the click as a [`ComponentCtx`](super::component::ComponentCtx) to
    /// answer, or `None` when the time ran out (five minutes unless set
    /// with [`timeout`](super::collect::WaitForComponent::timeout)) or the
    /// client shut down.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Rolls a die until you stop
    /// #[command]
    /// async fn roll(ctx: Ctx) -> Result {
    ///     let again = Component::row([Button::primary("Again", "roll-again")]);
    ///     let sent = ctx
    ///         .reply("You rolled a 4.")
    ///         .component(again)
    ///         .await?
    ///         .message()
    ///         .await?;
    ///     // Only the user who ran the command; others' clicks go on to
    ///     // the handlers.
    ///     if let Some(click) = ctx
    ///         .wait_for_component(&sent)
    ///         .only_invoker()
    ///         .timeout(secs(30))
    ///         .await?
    ///     {
    ///         click.update("You rolled a 2.").await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// The wait is registered at the `.await`, with every filter set by
    /// then, so no click is taken under a filter that was still being
    /// set; clicks before that go to the handlers. Its timeout counts
    /// from this call. A click the wait takes does not reach any
    /// `#[component]` handler. Without a user filter
    /// ([`only_invoker`](super::collect::WaitForComponent::only_invoker) or
    /// [`user`](super::collect::WaitForComponent::user)) anyone's click
    /// counts. The wait counts against the invoking user's limit of open
    /// waits (16 by default).
    ///
    /// A wait by custom ID takes the clicks on every message with that
    /// custom ID, also those sent by other uses of the same command at
    /// the same time. Wait on the sent message, as above, or put
    /// something unique to this use (such as the interaction's ID) into
    /// the custom ID.
    ///
    /// Errors (outside a gateway client, too many open waits) surface at
    /// the `.await`.
    pub fn wait_for_component(
        &self,
        source: impl Into<super::collect::ComponentSource>,
    ) -> super::collect::WaitForComponent {
        super::collect::WaitForComponent::new(self, source.into())
    }

    #[cfg(feature = "gateway")]
    /// Collects clicks (and select choices) on `source` until a limit is
    /// reached: [`max`](super::collect::CollectComponents::max) clicks,
    /// the [`timeout`](super::collect::CollectComponents::timeout)
    /// (default five minutes), an
    /// [`idle`](super::collect::CollectComponents::idle) gap, or the
    /// client's shutdown. Like [`wait_for_component`](Self::wait_for_component)
    /// it takes clicks before the handlers do, from its registration at
    /// the `.await` or [`stream`](super::collect::CollectComponents::stream)
    /// on, and accepts the same filters; a collection by custom ID is
    /// shared by every message with that custom ID in the same way.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Counts clicks for a minute
    /// #[command]
    /// async fn clicker(ctx: Ctx) -> Result {
    ///     let button = Component::row([Button::primary("Click", "clicker-click")]);
    ///     let sent = ctx
    ///         .reply("Clicks: 0")
    ///         .component(button)
    ///         .await?
    ///         .message()
    ///         .await?;
    ///     let mut clicks = ctx
    ///         .collect_components(&sent)
    ///         .timeout(mins(1))
    ///         .max(100)
    ///         .stream()?;
    ///     let mut count = 0;
    ///     while let Some(click) = clicks.next().await {
    ///         count += 1;
    ///         click.update(format!("Clicks: {count}")).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// Errors (outside a gateway client, too many open waits) surface at
    /// the `.await` or at [`stream`](super::collect::CollectComponents::stream).
    pub fn collect_components(
        &self,
        source: impl Into<super::collect::ComponentSource>,
    ) -> super::collect::CollectComponents {
        super::collect::CollectComponents::new(self, source.into())
    }

    /// The client's open in-memory Views, for counting them or for opening
    /// one whose render you send yourself, such as in another channel.
    /// [`reply_view`](Self::reply_view) covers the rest, a View anyone may
    /// click included.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the interaction did not come through an
    /// interaction worker (every [`Client`] has one), or for a prefix
    /// command when no client is running. A prefix command's View works
    /// like a slash command's: each click is an interaction of its own,
    /// which the View's action answers.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
    pub fn views(&self) -> Result<super::view::Views> {
        let views = match &self.source {
            Source::Interaction(interaction) => interaction.views.clone(),
            Source::Message(source) => {
                super::background::components_of(&source.states).map(|found| found.views)
            }
        };
        let views = views.map(|views| views.opened_by(self.opener().cloned()));
        views.ok_or_else(|| {
            Error::internal(
                "Views need the interaction worker's View store; run the bot with `Client`",
            )
        })
    }

    /// Opens `view`, owned by the invoking user (others' clicks get an
    /// ephemeral "This menu isn't yours."), and returns its first render
    /// to send: change it before sending, for example to make it
    /// ephemeral with `.ephemeral()`, then pass it to
    /// [`reply`](Self::reply) or a component's `update`. The View's
    /// actions see the same shared values as this handler.
    ///
    /// The View closes after five minutes without clicks (or its own
    /// [`timeout`](super::view::View::timeout)), and with the process; a
    /// View whose render is never sent closes the same way.
    ///
    /// # Errors
    ///
    /// As for [`views`](Self::views), and an internal error when the
    /// render names an action that is not the View's.
    pub fn open_view(&self, view: impl super::view::View) -> Result<Reply> {
        let views = self.views()?;
        views.open_with_states(view, Some(self.user_id()), Some(self.states().clone()))
    }

    /// Opens `view` and answers with its first render, once awaited. Clicks
    /// on its components run the View's actions, one at a time, and update the
    /// message to the new render.
    ///
    /// The View is the invoking user's: others get "This menu isn't yours.".
    /// Before the `.await`, [`anyone`](ReplyView::anyone) lets everyone click,
    /// [`ephemeral`](ReplyView::ephemeral) shows it to the user only, and
    /// [`with`](ReplyView::with) changes the message.
    ///
    /// The [`ViewHandle`](super::view::ViewHandle) it gives changes the View
    /// from outside its actions, closes it, waits for its end, and has its
    /// [`message`](super::view::ViewHandle::message). Drop it when you need
    /// none of that: the View stays open.
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`views`](Self::views) and
    /// [`reply`](Self::reply). When the reply cannot be sent, the View is
    /// closed again, since nobody can click it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// struct Duel {
    ///     players: [UserId; 2],
    ///     moves: u32,
    /// }
    ///
    /// #[view(timeout = mins(2), disable_on_timeout)]
    /// impl Duel {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(format!("Moves: {}", self.moves)).button("Move", Self::go);
    ///     }
    ///
    ///     #[check]
    ///     fn players_only(&self, ctx: &ComponentCtx) -> Result {
    ///         ensure!(self.players.contains(&ctx.user_id()), "You are not playing.");
    ///         Ok(())
    ///     }
    ///
    ///     #[action]
    ///     async fn go(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.moves += 1;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// /// Challenges somebody
    /// #[command]
    /// async fn duel(ctx: Ctx, opponent: UserId) -> Result {
    ///     let players = [ctx.user_id(), opponent];
    ///     ctx.reply_view(Duel { players, moves: 0 }).anyone().await?;
    ///     Ok(())
    /// }
    /// # let _ = duel;
    /// ```
    pub fn reply_view<V: super::view::View>(&self, view: V) -> ReplyView<'_, V> {
        ReplyView {
            ctx: self,
            view,
            owner: Some(self.user_id()),
            changes: Vec::new(),
        }
    }

    /// Answers with `reply`, the first render of View `id`; closes the View
    /// again when that fails.
    async fn send_view(
        &self,
        views: super::view::Views,
        id: u64,
        reply: Reply,
    ) -> Result<ReplyHandle> {
        let sent = self.reply(reply).await;
        match &sent {
            Ok(_) => {
                if let Some(run) = self.run() {
                    run.owns_view(views, id);
                }
            }
            Err(_) => views.close(id),
        }
        sent
    }

    /// Records a use against `cooldown`, keyed by this interaction's user,
    /// server and channel as the cooldown's scope says.
    ///
    /// A [shared](super::cooldown::Cooldown::shared) cooldown is counted
    /// in the client's [`Store`](crate::store::Store) under its
    /// [name](super::cooldown::Cooldown::named), or the command's name
    /// when it has none (`user/` or `message/` before the name of a
    /// context menu command, so it does not share the count of a slash
    /// command with the same name). In a click or a submitted form it is
    /// named after what was used instead: `component/` or `modal/` and the
    /// handler's custom ID prefix, `flow/` and the flow's name, or `view/`
    /// and the View's type. In a click a handler waited for there is
    /// nothing to name it after (`unnamed`), so give such a cooldown a
    /// name. A cooldown declared on a command
    /// (`#[command(cooldown = ..)]`) is also named after the command's
    /// Rust type, so a group and its subcommands are counted apart; that
    /// name changes when the command's function is renamed or moved to
    /// another module, which starts its counts afresh. Without a store, or when the store
    /// fails, the use is counted in this process and a warning is logged.
    ///
    /// # Errors
    ///
    /// A user error of kind
    /// [`ErrorKind::Cooldown`](crate::error::ErrorKind::Cooldown) when the
    /// allowance is used up; the error of the function given to
    /// [`Cooldown::limit_by`](super::cooldown::Cooldown::limit_by) when it
    /// fails.
    pub async fn check_cooldown(&self, cooldown: &super::cooldown::Cooldown) -> Result {
        self.check_cooldown_for(cooldown, self.cooldown_key(cooldown))
            .await
    }

    /// [`check_cooldown`](Self::check_cooldown) against a key of your
    /// choice instead of the one the cooldown's scope makes: another
    /// user's, or [`CooldownKey::Custom`](super::cooldown::CooldownKey)
    /// for a role, a category or anything else with a number.
    ///
    /// # Errors
    ///
    /// As for [`check_cooldown`](Self::check_cooldown).
    // The limit is chosen for this interaction's user, whatever the key.
    pub async fn check_cooldown_for(
        &self,
        cooldown: &super::cooldown::Cooldown,
        key: super::cooldown::CooldownKey,
    ) -> Result {
        match cooldown.held(self).await? {
            Some(held) => self.check_cooldown_held(cooldown, held, key).await,
            None => Ok(()),
        }
    }

    /// Records a use of `key` against `cooldown` with the limit `held`.
    async fn check_cooldown_held(
        &self,
        cooldown: &super::cooldown::Cooldown,
        held: super::cooldown::Held,
        key: super::cooldown::CooldownKey,
    ) -> Result {
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let checked = cooldown.check_shared_held(held, &**store.kv(), &name, key);
            match checked.await {
                Ok(checked) => return checked.map_err(Error::cooldown),
                Err(error) => cooldown.fell_back(&error),
            }
        }
        cooldown
            .check_held(held, key, self.http().clock().mono())
            .map_err(Error::cooldown)
    }

    /// How long this interaction's user has to wait before `cooldown`
    /// allows another use; [`Duration::ZERO`] when it does now. Counts
    /// nothing, so it can tell before anything is done.
    ///
    /// # Errors
    ///
    /// An error when a [shared](super::cooldown::Cooldown::shared)
    /// cooldown cannot be read from the store, or the function given to
    /// [`Cooldown::limit_by`](super::cooldown::Cooldown::limit_by) fails.
    pub async fn cooldown_left(&self, cooldown: &super::cooldown::Cooldown) -> Result<Duration> {
        match cooldown.held(self).await? {
            Some(held) => self.cooldown_left_held(cooldown, held).await,
            None => Ok(Duration::ZERO),
        }
    }

    /// [`cooldown_left`](Self::cooldown_left) with the limit `held`.
    async fn cooldown_left_held(
        &self,
        cooldown: &super::cooldown::Cooldown,
        held: super::cooldown::Held,
    ) -> Result<Duration> {
        let key = self.cooldown_key(cooldown);
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let left = cooldown.time_left_shared_held(held, &**store.kv(), &name, key);
            return left.await.map_err(Error::from);
        }
        Ok(cooldown.time_left_held(held, key, self.http().clock().mono()))
    }

    /// Gives this interaction's user their whole allowance of `cooldown`
    /// back, one checked with [`check_cooldown`](Self::check_cooldown).
    /// For the cooldown a command declares, use
    /// [`reset_cooldowns`](Self::reset_cooldowns).
    ///
    /// # Errors
    ///
    /// An error when a [shared](super::cooldown::Cooldown::shared)
    /// cooldown cannot be reset in the store.
    pub async fn reset_cooldown(&self, cooldown: &super::cooldown::Cooldown) -> Result {
        let key = self.cooldown_key(cooldown);
        cooldown.reset_key(key);
        if let Some((store, name)) = self.shared_cooldown(cooldown) {
            let reset = cooldown.reset_shared(&**store.kv(), &name, key).await;
            reset.map_err(Error::from)?;
        }
        Ok(())
    }

    /// Resets all cooldowns this command declares (`cooldown = ..` on it
    /// and on the group above it), so that the user may try again at once:
    /// for a use that led to nothing, such as one with nothing to claim.
    ///
    /// The whole allowance comes back, also the uses before this one. The
    /// key is that of the cooldown's scope: with `per_guild`, the whole
    /// server may use the command again.
    ///
    /// # Errors
    ///
    /// As for [`reset_cooldown`](Self::reset_cooldown).
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn restock() -> Option<u32> { None }
    /// use rda::prelude::*;
    ///
    /// /// Claims today's gift
    /// #[command(cooldown = per_user(hours(24)))]
    /// async fn gift(ctx: Ctx) -> Result {
    ///     let Some(number) = restock().await else {
    ///         ctx.reset_cooldowns().await?;
    ///         ctx.reply("No gifts left, try again later.").ephemeral().await?;
    ///         return Ok(());
    ///     };
    ///     ctx.reply(format!("You got gift {number}!")).await?;
    ///     Ok(())
    /// }
    /// ```
    pub async fn reset_cooldowns(&self) -> Result {
        let counted = self
            .invoker
            .cooldowns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cooldown in counted {
            self.reset_cooldown(&cooldown).await?;
        }
        Ok(())
    }

    /// Counts a use against the cooldowns the command declares and remembers
    /// them for [`reset_cooldowns`](Self::reset_cooldowns). With several, all
    /// are looked at first: a use that one of them refuses costs nothing in
    /// the others.
    pub(crate) async fn count_uses(&self, declared: &[Arc<super::cooldown::Cooldown>]) -> Result {
        let mut held = Vec::with_capacity(declared.len());
        for cooldown in declared {
            if let Some(limit) = cooldown.held(self).await? {
                held.push((cooldown, limit));
            }
        }
        if held.len() > 1 {
            let mut longest = Duration::ZERO;
            for (cooldown, limit) in &held {
                match self.cooldown_left_held(cooldown, *limit).await {
                    Ok(left) => longest = longest.max(left),
                    // The store fails: the use is counted in the process.
                    Err(error) => cooldown.fell_back(&error),
                }
            }
            if !longest.is_zero() {
                return Err(Error::cooldown(longest));
            }
        }
        for (cooldown, limit) in held {
            let key = self.cooldown_key(cooldown);
            self.check_cooldown_held(cooldown, limit, key).await?;
            self.invoker
                .cooldowns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Arc::clone(cooldown));
        }
        Ok(())
    }

    /// What a use by this interaction counts against in `cooldown`.
    fn cooldown_key(&self, cooldown: &super::cooldown::Cooldown) -> super::cooldown::CooldownKey {
        cooldown.key(
            self.user_id(),
            self.maybe_guild_id(),
            Some(self.channel_id()),
        )
    }

    /// The store a shared cooldown is counted in and its name there;
    /// `None` for one counted in this process, also because the client has
    /// no store.
    fn shared_cooldown(
        &self,
        cooldown: &super::cooldown::Cooldown,
    ) -> Option<(State<crate::store::Store>, String)> {
        if cooldown.cooldown_store() != super::cooldown::CooldownStore::Shared {
            return None;
        }
        let Ok(store) = self.states().get::<crate::store::Store>() else {
            cooldown.fell_back(&"the client has no store");
            return None;
        };
        let name = match cooldown.name() {
            Some(name) => name.to_owned(),
            None => self.cooldown_name(),
        };
        Some((store, name))
    }

    /// Takes a slot in `limit` for this interaction's user, server and
    /// channel, as the limit's scope says; waits for one if the limit
    /// queues. Keep the permit while the work runs.
    ///
    /// # Errors
    ///
    /// The user error [`ALREADY_RUNNING`](super::concurrency::ALREADY_RUNNING)
    /// when the limit is full and does not queue.
    pub async fn acquire(
        &self,
        limit: &super::concurrency::Concurrency,
    ) -> Result<super::concurrency::ConcurrencyPermit> {
        let permit = limit.acquire(self.concurrency_key(limit)).await;
        permit.ok_or_else(already_running)
    }

    /// What this use counts against in `limit`.
    fn concurrency_key(
        &self,
        limit: &super::concurrency::Concurrency,
    ) -> super::cooldown::CooldownKey {
        limit.key(
            self.user_id(),
            self.maybe_guild_id(),
            Some(self.channel_id()),
        )
    }

    /// [`acquire`](Self::acquire) for a limit declared on a handler. This
    /// use never waits for itself there (a group and its subcommand may
    /// share the limit), nor for a form its user closed. A handler that
    /// takes slots itself may want several, so it gets one each time.
    pub(crate) async fn acquire_declared(
        &self,
        limit: &super::concurrency::Concurrency,
    ) -> Result<super::concurrency::ConcurrencyPermit> {
        let clock = self
            .interaction()
            .map(|interaction| interaction.responder.clock());
        let key = self.concurrency_key(limit);
        let permit = limit
            .acquire_for(key, self.this_use(), self.user_id(), clock)
            .await;
        permit.ok_or_else(already_running)
    }

    /// [`acquire`](Self::acquire) for the limit a command declared with
    /// the `concurrency` key; `id` names the command.
    pub(crate) async fn command_concurrency(
        &self,
        id: std::any::TypeId,
        make: impl FnOnce() -> super::concurrency::Concurrency,
    ) -> Result<super::concurrency::ConcurrencyPermit> {
        let limits = self
            .states()
            .get::<super::concurrency::CommandConcurrency>()?;
        let limit = limits.get(id, make);
        self.acquire_declared(&limit).await
    }

    /// [`count_uses`](Self::count_uses) for the cooldowns a command declared
    /// with the `cooldown` key; `id` names the command.
    ///
    /// An unnamed shared cooldown is named after the command and its type
    /// (`type_name`), so a group and each of its subcommands keep counts
    /// of their own even though they share the top-level command's name.
    /// The second one of a command gets a number as well.
    pub(crate) async fn command_cooldowns(
        &self,
        id: std::any::TypeId,
        type_name: &'static str,
        make: impl FnOnce() -> Vec<super::cooldown::Cooldown>,
    ) -> Result {
        let cooldowns = self.states().get::<super::cooldown::CommandCooldowns>()?;
        let declared = cooldowns.get(id, || {
            let mut declared = make();
            for (index, cooldown) in declared.iter_mut().enumerate() {
                if cooldown.name().is_none()
                    && cooldown.cooldown_store() == super::cooldown::CooldownStore::Shared
                {
                    let mut name = format!("{}/{type_name}", self.cooldown_name());
                    if index > 0 {
                        name = format!("{name}/{}", index + 1);
                    }
                    cooldown.set_name(name);
                }
            }
            declared
        });
        self.count_uses(&declared).await
    }

    /// The shared value of type `T`, provided with
    /// [`Router::state`](super::router::Router::state). Prefer a
    /// [`State<T>`] parameter; this is for helpers and hand-written
    /// handlers.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when no value of type `T` was provided.
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
        self.states().get()
    }

    /// Answers the command, whatever its state: the first answer, the
    /// deferred placeholder, or a followup message once answered.
    ///
    /// `reply` is text (`&str`, `String`) or a whole [`Reply`]; chain more
    /// options on the returned [`ReplyBuilder`] (`.ephemeral()`,
    /// `.embed(..)`, `.component(..)`, ...) and `.await` it to send. The
    /// result is a [`ReplyHandle`] to the sent message, the same for every
    /// kind of answer, to [`edit`](ReplyHandle::edit),
    /// [`delete`](ReplyHandle::delete) or [`fetch`](ReplyHandle::message)
    /// it later.
    ///
    /// For a prefix command it sends a message replying to the invoking
    /// one (without pinging its author), every time. An ephemeral answer
    /// (`.ephemeral()`, or a command with the `ephemeral` key) follows
    /// [`PrefixConfig::ephemeral`](super::prefix::PrefixConfig::ephemeral).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Rolls a die
    /// #[command]
    /// async fn roll(ctx: Ctx) -> Result {
    ///     let handle = ctx.reply("Rolling...").ephemeral().await?;
    ///     handle.edit("You rolled a 4.").await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// An [`Embed`](crate::builders::Embed) is a reply too:
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows the server's numbers
    /// #[command]
    /// async fn stats(ctx: Ctx) -> Result {
    ///     ctx.reply(
    ///         Embed::new()
    ///             .title("Stats")
    ///             .inline_field("Members", "42")
    ///             .inline_field("Online", "7")
    ///             .color(Color::BLURPLE),
    ///     )
    ///     .await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Responder::reply`](super::Responder::reply);
    /// for a prefix command, as for
    /// [`ChannelIdExt::send`](crate::ext::ChannelIdExt::send), and
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for an ephemeral answer under
    /// [`EphemeralFallback::Error`](super::prefix::EphemeralFallback::Error).
    pub fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        ReplyBuilder::ctx(self, ReplyKind::Reply, reply.into())
    }

    /// Sends an additional message after the first answer; awaited, a
    /// [`ReplyHandle`] to it. For a prefix command, a message in the
    /// invoking message's channel that is not a reply.
    ///
    /// # Errors
    ///
    /// At the `.await`: as for
    /// [`Responder::followup`](super::Responder::followup), or for a
    /// prefix command as for [`reply`](Self::reply).
    pub fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        ReplyBuilder::ctx(self, ReplyKind::Followup, reply.into())
    }

    /// Shows "thinking…" before long work; the next [`reply`](Self::reply)
    /// replaces it. Usually unnecessary: an unanswered command is deferred
    /// after 2.5 s. The placeholder is ephemeral when the command is.
    ///
    /// For a prefix command it shows the typing indicator in the channel
    /// instead, which Discord shows for up to 10 seconds or until the bot
    /// sends a message. A prefix command is never deferred automatically.
    ///
    /// # Errors
    ///
    /// As for [`Responder::defer`](super::Responder::defer). For a prefix
    /// command it does not fail: the typing indicator is only a hint, so
    /// a failure to show it is logged and ignored.
    pub async fn defer(&self) -> Result {
        match &self.source {
            Source::Interaction(interaction) => {
                let responder = &interaction.responder;
                Ok(responder.defer(responder.is_ephemeral_by_default()).await?)
            }
            Source::Message(source) => {
                source.typing().await;
                Ok(())
            }
        }
    }

    /// Opens `form` (usually `MyModal::form(handler::id(..))`, see
    /// [`modal`](super::modal)) as the answer. It must be the first answer,
    /// within 3 seconds of the use.
    ///
    /// # Errors
    ///
    /// As for [`Responder::modal`](super::Responder::modal), including when
    /// the command was already answered or deferred;
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for a prefix command, since only an interaction can open a modal.
    pub async fn show_modal(&self, form: rda_http::builders::modal::Form) -> Result {
        match &self.source {
            Source::Interaction(interaction) => Ok(interaction.responder.modal(form).await?),
            Source::Message(_) => Err(Error::needs_interaction()),
        }
    }

    /// A clickable mention of the slash command `command`, such as
    /// `</roll:123>`, which fills in the command when a user clicks it.
    ///
    /// # Errors
    ///
    /// An internal error when `command` is not a slash command or has no ID
    /// yet (see [`CommandIds::mention`](super::mention::CommandIds::mention)).
    pub fn mention_command<C: super::command::Command>(&self, command: C) -> Result<String> {
        self.command_ids()?.mention(&command.spec(), None)
    }

    /// A clickable mention of the subcommand `path` (`"add"` or
    /// `"group add"`) of the slash command `command`: `</tag add:123>`.
    ///
    /// # Errors
    ///
    /// As for [`mention_command`](Self::mention_command).
    pub fn mention_subcommand<C: super::command::Command>(
        &self,
        command: C,
        path: &str,
    ) -> Result<String> {
        self.command_ids()?.mention(&command.spec(), Some(path))
    }

    /// The command ID registry the client provides.
    fn command_ids(&self) -> Result<State<super::mention::CommandIds>> {
        self.states()
            .get::<super::mention::CommandIds>()
            .map_err(|_| {
                Error::internal(
                    "command mentions need the IDs of the commands, which a client learns when \
                     it syncs them; give an HTTP bot a `CommandIds::from_commands(..)` with \
                     `HttpBotBuilder::state`",
                )
            })
    }

    /// Launches the app's Activity as the answer, typically in the handler
    /// of an entry point command (`#[command(entry_point)]`). It must be the
    /// first answer, and the app must have Activities enabled.
    ///
    /// # Errors
    ///
    /// As for [`Responder::launch_activity`](super::Responder::launch_activity);
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for a prefix command.
    pub async fn launch_activity(&self) -> Result {
        match &self.source {
            Source::Interaction(interaction) => Ok(interaction.responder.launch_activity().await?),
            Source::Message(_) => Err(Error::needs_interaction()),
        }
    }

    /// [`launch_activity`](Self::launch_activity), and returns the ID of the
    /// Activity instance that the user launched or joined: the key for what
    /// the people in it share. `None` when Discord launched it without
    /// telling the ID, as it does for HTTP interactions; see
    /// [`Responder::launch_activity_instance`](super::Responder::launch_activity_instance).
    ///
    /// # Errors
    ///
    /// As for [`launch_activity`](Self::launch_activity).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// Open the game
    /// #[command(entry_point, name = "Launch")]
    /// async fn launch(ctx: Ctx) -> Result {
    ///     if let Some(instance) = ctx.launch_activity_instance().await? {
    ///         println!("{} plays in {instance}", ctx.user_id());
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = launch;
    /// ```
    pub async fn launch_activity_instance(&self) -> Result<Option<String>> {
        match &self.source {
            Source::Interaction(interaction) => {
                Ok(interaction.responder.launch_activity_instance().await?)
            }
            Source::Message(_) => Err(Error::needs_interaction()),
        }
    }

    /// [`defer`](Self::defer), with an answer only the user sees: the next
    /// [`reply`](Self::reply) is private too, without being marked. For a
    /// prefix command it is the same as [`defer`](Self::defer).
    ///
    /// # Errors
    ///
    /// As for [`Responder::defer`](super::Responder::defer).
    pub async fn defer_ephemeral(&self) -> Result {
        match &self.source {
            Source::Interaction(interaction) => Ok(interaction.responder.defer(true).await?),
            Source::Message(_) => self.defer().await,
        }
    }
}

/// The error of a use over a limit that does not queue.
fn already_running() -> Error {
    Error::user_text(
        crate::texts::ALREADY_RUNNING,
        super::concurrency::ALREADY_RUNNING,
    )
}

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("name", &self.command_name())
            .field("from_message", &self.origin().is_message())
            .field("user_id", &self.user_id())
            .finish_non_exhaustive()
    }
}

/// A command parameter filled from the [`Ctx`] instead of an option.
///
/// Implement it for your own types to share lookups between commands. A
/// value that needs nothing of the command itself, such as a pair of shared
/// states, implements [`FromContext`] instead and then works in events,
/// tasks, jobs and flows too.
///
/// ```
/// use rda::interaction::ctx::{Ctx, Extract};
///
/// /// The invoking user's guild, or a user error in DMs.
/// struct InGuild(rda_model::id::GuildId);
///
/// impl Extract for InGuild {
///     async fn extract(ctx: &Ctx) -> rda::Result<Self> {
///         Ok(Self(ctx.guild_id()?))
///     }
/// }
/// ```
///
/// A failed extraction stops the command; a user error is shown to the
/// user.
///
/// # Optional parameters
///
/// `Option<E>` makes any extractor optional. It is `None` when there is
/// nothing to give:
///
/// - the extractor failed with a [user error](Error::is_user), such as the
///   one of a [`CurrentGuild`](crate#feature-flags) in a direct message;
/// - what it looked up does not exist, or the bot cannot see it
///   ([`Error::is_not_found`], [`MissingAccess`]);
/// - the bot was not given it: the shared state, the store or the cache.
///
/// Every other error, such as a store or a request that failed, still stops
/// the command. The answer is not known then, and a command that goes on
/// with `None` would treat a server with settings as one without.
///
/// [`MissingAccess`]: crate::error::ErrorKind::MissingAccess
pub trait Extract: Sized {
    /// Builds the value for one use of a command.
    ///
    /// # Errors
    ///
    /// Any [`Error`]; the command does not run.
    fn extract(ctx: &Ctx) -> impl Future<Output = Result<Self>> + MaybeSend;

    /// Names the shared values the parameter cannot do without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(needs: &mut StateNeeds) {
        let _ = needs;
    }
}

/// What every context has: [`State<T>`], the REST client, the cache, the
/// resolver and your own [`FromContext`] types.
impl<T: FromContext> Extract for T {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        T::from_context(ctx)
    }

    fn needs_states(needs: &mut StateNeeds) {
        <T as FromContext>::needs_states(needs);
    }
}

/// The cache stored in `states` by the client.
#[cfg(feature = "cache")]
pub(crate) fn cache_from(states: &States) -> Result<Arc<rda_cache::Cache>> {
    states
        .get::<Arc<rda_cache::Cache>>()
        .map(|state| Arc::clone(&*state.0))
        .map_err(|_| cache_off())
}

/// The error for a handler that wants the cache of a client without one.
#[cfg(feature = "cache")]
pub(crate) fn cache_off() -> Error {
    Error::not_provided(
        "the cache is off; remove `ClientBuilder::without_cache` to use it in handlers (a bot \
         without a gateway connection has none)",
    )
}

/// The user or message a context-menu command was used on: take
/// `Target<User>` in a `user_menu` command and `Target<Message>` in a
/// `message_menu` command. It derefs to the value.
///
/// Discord sends the target with the interaction, so reading it makes no
/// request. A message target carries its content even without the Message
/// Content intent.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::ctx::Target;
/// use rda::model::user::User;
/// use rda::prelude::*;
///
/// #[command(user_menu = "Show name")]
/// async fn show_name(ctx: Ctx, target: Target<User>) -> Result {
///     ctx.reply(format!("That is {}.", target.username)).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Target<T>(pub T);

impl<T> Deref for Target<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Target<T> {
    /// The target value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

/// The menu target from `data.resolved`, keyed by `data.target_id`.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Data": `target_id` with the target in `resolved` for user
// and message commands.
fn resolved_target<'a, M: 'a, T: Clone + 'a>(
    ctx: &'a Ctx,
    map: impl FnOnce(
        &'a rda_model::interaction::ResolvedData,
    ) -> &'a std::collections::BTreeMap<rda_model::id::Id<M>, Parsed<T>>,
    what: &str,
) -> Result<T> {
    let data = ctx.command_data();
    let target = data.and_then(|data| map(&data.resolved).get(&data.target_id?.cast()));
    match target {
        Some(Parsed::Value(target)) => Ok(target.clone()),
        Some(Parsed::Unparsed(_)) => Err(Error::internal(format!(
            "the {what} target could not be read: Discord sent a shape this version of RDA \
             does not know"
        ))),
        None => Err(Error::internal(format!(
            "`Target<{what}>` is only for {what} context-menu commands"
        ))),
    }
}

impl Extract for Target<rda_model::user::User> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        resolved_target(ctx, |resolved| &resolved.users, "user").map(Target)
    }
}

/// The user together with their membership of the server. A user error
/// says so when they are not (or no longer) a member, and outside a
/// server; `Option<Target<Member>>` is `None` in both cases.
impl Extract for Target<super::resolved::Member> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        // The error for a message menu or a slash command is the user's.
        let user = Target::<rda_model::user::User>::extract(ctx).await?.0;
        let guild = ctx.guild_id()?;
        let resolved = ctx.command_data().map(|data| &data.resolved);
        let resolved = super::resolved::Resolved::new(resolved, Some(guild));
        super::resolved::Member::find(user.id, &resolved)
            .map_err(|error| Error::internal(error.to_string()))?
            .map(Target)
            .ok_or_else(|| {
                Error::user_text(
                    crate::texts::NOT_A_MEMBER,
                    "This user is not in this server.",
                )
            })
    }
}

impl Extract for Target<Message> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        resolved_target(ctx, |resolved| &resolved.messages, "message").map(Target)
    }
}

/// The user who used the command, as a parameter: the same as
/// [`Ctx::user`], which Discord sends with every use, so it makes no
/// request. It derefs to the [`User`](rda_model::user::User).
///
/// A [`User`](rda_model::user::User) parameter is a USER option the user
/// fills in; `Author` is always the one who used the command. It works in
/// commands (prefix commands included: the message's author), component
/// and modal handlers.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::ctx::Author;
/// use rda::prelude::*;
///
/// /// Says hello
/// #[command]
/// async fn hello(ctx: Ctx, author: Author) -> Result {
///     ctx.reply(format!("Hello, {}!", author.username)).await?;
///     Ok(())
/// }
/// # let _ = hello;
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Author(pub rda_model::user::User);

impl Deref for Author {
    type Target = rda_model::user::User;

    fn deref(&self) -> &rda_model::user::User {
        &self.0
    }
}

impl Author {
    /// The user.
    pub fn into_inner(self) -> rda_model::user::User {
        self.0
    }
}

impl From<&Author> for rda_model::id::UserId {
    /// The ID of the user who used the command.
    fn from(author: &Author) -> Self {
        author.0.id
    }
}

impl Extract for Author {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        Ok(Self(ctx.user().clone()))
    }
}

/// The guild the command was used in, as a parameter: the same as
/// [`Ctx::guild`], from the client's cache when it holds the guild, else
/// from the external store, else with a REST request. It derefs to the
/// [`Guild`](rda_model::guild::Guild).
///
/// Outside a guild the command does not run: the user gets "This only
/// works in a server.", as from [`Ctx::guild_id`]. Add `guild_only` to
/// the command (`#[command(guild_only)]`) to hide it from DMs as well.
/// `Option<CurrentGuild>` is `None` instead, outside a guild and in one the
/// bot is not in.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::ctx::CurrentGuild;
/// use rda::prelude::*;
///
/// /// Shows the server's name
/// #[command(guild_only)]
/// async fn server(ctx: Ctx, guild: CurrentGuild) -> Result {
///     ctx.reply(format!("This is {}.", guild.name)).await?;
///     Ok(())
/// }
/// # let _ = server;
/// ```
#[cfg(feature = "cache")]
#[derive(Clone, Debug)]
pub struct CurrentGuild(pub Arc<rda_model::guild::Guild>);

#[cfg(feature = "cache")]
impl Deref for CurrentGuild {
    type Target = rda_model::guild::Guild;

    fn deref(&self) -> &rda_model::guild::Guild {
        &self.0
    }
}

#[cfg(feature = "cache")]
impl CurrentGuild {
    /// The guild, shared.
    pub fn into_inner(self) -> Arc<rda_model::guild::Guild> {
        self.0
    }
}

#[cfg(feature = "cache")]
impl Extract for CurrentGuild {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        ctx.guild().await.map(Self)
    }
}

/// The channel the command was used in, as a parameter: the same as
/// [`Ctx::channel`] (a server channel or thread from the cache when it
/// holds it, else from the external store or REST; a DM always from
/// REST). It derefs to the [`Channel`](rda_model::channel::Channel).
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::ctx::CurrentChannel;
/// use rda::prelude::*;
///
/// /// Tells whether this channel is a thread
/// #[command]
/// async fn is_thread(ctx: Ctx, channel: CurrentChannel) -> Result {
///     let thread = matches!(*channel, Channel::Thread(_));
///     ctx.reply(format!("Thread: {thread}")).await?;
///     Ok(())
/// }
/// # let _ = is_thread;
/// ```
#[cfg(feature = "cache")]
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentChannel(pub rda_model::channel::Channel);

#[cfg(feature = "cache")]
impl Deref for CurrentChannel {
    type Target = rda_model::channel::Channel;

    fn deref(&self) -> &rda_model::channel::Channel {
        &self.0
    }
}

#[cfg(feature = "cache")]
impl CurrentChannel {
    /// The channel.
    pub fn into_inner(self) -> rda_model::channel::Channel {
        self.0
    }
}

#[cfg(feature = "cache")]
impl Extract for CurrentChannel {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        ctx.channel().await.map(Self)
    }
}

impl<E: Extract> Extract for Option<E> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        E::extract(ctx).await.map(Some).or_else(Error::absent)
    }
}

/// An [`Extract`]or that works for prefix commands too, not only for
/// interactions: it reads nothing an interaction alone has (options,
/// resolved data, a context-menu target, a modal).
///
/// A command with the `prefix` key (`#[command(prefix)]`) runs from
/// messages as well, so each of its extractor parameters must implement
/// this; an interaction-only extractor such as [`Target`] does not
/// compile there:
///
/// ```compile_fail
/// use rda::interaction::ctx::{Ctx, Target};
/// use rda::model::user::User;
///
/// /// Shows a name
/// #[rda::command(prefix)]
/// async fn name(ctx: Ctx, target: Target<User>) -> rda::Result {
///     Ok(())
/// }
/// ```
///
/// Implement it for your own extractor when its
/// [`extract`](Extract::extract) only uses what every [`Ctx`] has (the
/// user, guild and channel IDs, shared state, the REST client):
///
/// ```
/// use rda::interaction::ctx::{Ctx, Extract, HybridExtract};
///
/// /// The invoking user's guild, or a user error in DMs.
/// struct InGuild(rda_model::id::GuildId);
///
/// impl Extract for InGuild {
///     async fn extract(ctx: &Ctx) -> rda::Result<Self> {
///         Ok(Self(ctx.guild_id()?))
///     }
/// }
///
/// impl HybridExtract for InGuild {}
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` only works for interactions, so a `prefix` command can't take it",
    label = "not usable in a prefix command",
    note = "remove `prefix` from the command, or implement `HybridExtract` for an extractor \
            that only uses what every `Ctx` has"
)]
pub trait HybridExtract: Extract {}

impl<T: FromContext> HybridExtract for T {}

impl HybridExtract for Author {}

#[cfg(feature = "cache")]
impl HybridExtract for CurrentGuild {}

#[cfg(feature = "cache")]
impl HybridExtract for CurrentChannel {}

impl<E: HybridExtract> HybridExtract for Option<E> {}

/// What a handler can take as its first parameter: [`Ctx`],
/// [`ComponentCtx`](crate::interaction::component::ComponentCtx),
/// [`ModalCtx`](crate::interaction::modal::ModalCtx) or the raw
/// [`IncomingInteraction`].
///
/// `#[command]`, `#[component]` and `#[modal]` functions and the
/// macro-free [`CommandBuilder`](crate::interaction::builder::CommandBuilder)
/// handlers accept these types first; the parameters after it are
/// [`Extract`] types. The trait is sealed: how a context is converted is
/// internal to RDA, so it cannot be implemented outside this crate.
#[diagnostic::on_unimplemented(
    message = "a handler's first parameter must be its context, not `{Self}`",
    label = "not a handler context",
    note = "commands take `Ctx`, buttons and menus `ComponentCtx`, forms `ModalCtx`; every \
            handler can also take `Ctx` or `IncomingInteraction`"
)]
pub trait Entry: sealed::EntryImpl {}

/// The internal half of [`Entry`]: a public trait in a private module, so
/// other crates can only reach it through generated code.
pub(crate) mod sealed {
    use super::Ctx;
    use crate::error::Result;

    /// Converts the context of a handler into its first parameter.
    #[diagnostic::on_unimplemented(
        message = "a handler's first parameter must be its context, not `{Self}`",
        label = "not a handler context",
        note = "commands take `Ctx`, buttons and menus `ComponentCtx`, forms `ModalCtx`; every \
                handler can also take `Ctx` or `IncomingInteraction`"
    )]
    pub trait EntryImpl: Sized {
        /// Converts the context into the parameter.
        ///
        /// # Errors
        ///
        /// `Error::needs_interaction` when the parameter needs an
        /// interaction and the context answers a prefix command.
        fn from_ctx(ctx: Ctx) -> Result<Self>;
    }
}

impl Entry for Ctx {}

impl sealed::EntryImpl for Ctx {
    fn from_ctx(ctx: Ctx) -> Result<Self> {
        Ok(ctx)
    }
}

impl Entry for IncomingInteraction {}

impl sealed::EntryImpl for IncomingInteraction {
    fn from_ctx(ctx: Ctx) -> Result<Self> {
        take_interaction(ctx)
    }
}

/// The interaction `ctx` answers, for generated code.
///
/// # Errors
///
/// [`Error::needs_interaction`] for a prefix command.
pub(crate) fn require_interaction(ctx: &Ctx) -> Result<&IncomingInteraction> {
    ctx.interaction().ok_or_else(Error::needs_interaction)
}

/// The interaction `ctx` answers, taken out of it, for generated code.
///
/// # Errors
///
/// [`Error::needs_interaction`] for a prefix command.
pub(crate) fn take_interaction(ctx: Ctx) -> Result<IncomingInteraction> {
    ctx.into_interaction()
        .map_err(|_| Error::needs_interaction())
}

/// A View about to be sent, from [`Ctx::reply_view`]: say who may click it,
/// then `.await` it for its [`ViewHandle`](super::view::ViewHandle).
#[must_use = "a View opens only when it is awaited"]
pub struct ReplyView<'a, V> {
    ctx: &'a Ctx,
    view: V,
    owner: Option<UserId>,
    changes: Vec<ChangeReply<'a>>,
}

/// A change to a View's first render.
pub(super) type ChangeReply<'a> = Box<dyn crate::sync::SendFnOnce<Reply, Reply> + 'a>;

impl<V> fmt::Debug for ReplyView<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyView")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl<'a, V> ReplyView<'a, V> {
    /// Lets everyone who sees the message click. To let only some of them,
    /// give the View a [`check`](super::view::View::check) as well.
    pub fn anyone(mut self) -> Self {
        self.owner = None;
        self
    }

    /// Lets `user` click instead of the invoking user: others get "This
    /// menu isn't yours.".
    pub fn user(mut self, user: impl Into<rda_model::id::UserId>) -> Self {
        self.owner = Some(user.into());
        self
    }

    /// Shows the message only to the invoking user.
    pub fn ephemeral(self) -> Self {
        self.with(Reply::ephemeral)
    }

    /// Changes the first render before it is sent, for what
    /// [`Ui`](super::view::Ui) does not have, such as who it pings. Later
    /// renders do not get the change.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply + MaybeSend + 'a) -> Self {
        self.changes.push(Box::new(change));
        self
    }
}

impl<'a, V: super::view::View> IntoFuture for ReplyView<'a, V> {
    type Output = Result<super::view::ViewHandle<V>>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    /// Opens the View and sends it.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::reply_view`].
    fn into_future(self) -> Self::IntoFuture {
        let Self {
            ctx,
            view,
            owner,
            changes,
        } = self;
        let opened = ctx
            .views()
            .and_then(|views| {
                let (id, reply) = views.open_slot(view, owner, Some(ctx.states().clone()))?;
                Ok((views, id, reply))
            })
            .map(|(views, id, mut reply)| {
                for change in changes {
                    reply = change(reply);
                }
                (views, id, reply)
            });
        Box::pin(async move {
            let (views, id, reply) = opened?;
            // Before it is sent: a click may close it at once.
            let handle = views.handle(id).ok_or_else(|| {
                Error::internal("the View's time without clicks was over before it was sent")
            })?;
            ctx.send_view(views, id, reply).await?;
            Ok(handle)
        })
    }
}
