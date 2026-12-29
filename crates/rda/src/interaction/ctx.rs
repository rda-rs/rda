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

use std::fmt;
use std::sync::Arc;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use std::time::Duration;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_model::id::{ChannelId, GenericId, GuildId, InteractionId, UserId};
use rda_model::interaction::InteractionDetails;
use rda_model::permissions::Permissions;
use rda_model::user::Locale;

use super::IncomingInteraction;
use super::command::Options;
use super::reply::{ReplyBuilder, ReplyKind};
use super::worker::Invoker;
use crate::error::{Error, Result};

mod extract;
mod limits;
mod reply_view;
mod states;
mod waits;

pub use super::extension::Extension;
pub use super::guild_state::GuildState;
pub use extract::{Author, Entry, Extract, HybridExtract, Target};
#[cfg(feature = "cache")]
pub use extract::{CurrentChannel, CurrentGuild};
#[cfg(feature = "cache")]
pub(crate) use extract::{cache_from, cache_off};
pub(crate) use extract::{require_interaction, take_interaction};
pub use reply_view::ReplyView;
pub use states::State;
pub(crate) use states::States;

/// The message for a guild-only operation used outside a guild.
pub const GUILD_ONLY: &str = "This only works in a server.";

/// The message for a DM-only command used in a server.
pub(crate) const DM_ONLY: &str = "This only works in DMs.";

/// The English text of the error for a user who is not in a voice
/// channel, from [`Ctx::voice_channel`].
#[cfg(feature = "cache")]
const NOT_IN_VOICE: &str = "You are not in a voice channel.";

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

    /// The REST client, for Discord calls the context has no helper for:
    /// `ctx.http().api()` has every endpoint, sent as you write it.
    ///
    /// Passed to a helper (`channel.send(&ctx.http(), ..)`) it does what the
    /// context does: the message passes the client's outgoing middleware
    /// and gets its `allowed_mentions` default, and the permission
    /// preflight runs. `ctx.http().clone()` is a plain
    /// [`Http`](rda_http::client::Http) to keep; see
    /// [`ContextHttp`](crate::context::ContextHttp).
    pub fn http(&self) -> crate::context::ContextHttp<'_> {
        crate::context::ContextHttp::new(self.client(), self.outgoing_chain(), self.states())
    }

    /// The REST client itself.
    pub(crate) fn client(&self) -> &rda_http::client::Http {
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
    /// kind of answer, to [`edit`](crate::interaction::reply::ReplyHandle::edit),
    /// [`delete`](crate::interaction::reply::ReplyHandle::delete) or [`fetch`](crate::interaction::reply::ReplyHandle::message)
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
    ///
    /// [`ReplyHandle`]: crate::interaction::reply::ReplyHandle
    /// [`ReplyHandle::message`]: crate::interaction::reply::ReplyHandle::message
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
    ///
    /// [`ReplyHandle`]: crate::interaction::reply::ReplyHandle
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

impl fmt::Debug for Ctx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("name", &self.command_name())
            .field("from_message", &self.origin().is_message())
            .field("user_id", &self.user_id())
            .finish_non_exhaustive()
    }
}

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

/// A change to a View's first render.
pub(super) type ChangeReply<'a> = Box<dyn crate::sync::SendFnOnce<Reply, Reply> + 'a>;
