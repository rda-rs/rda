//! What a command handler can take as a parameter.

use std::future::Future;
use std::ops::Deref;
#[cfg(feature = "cache")]
use std::sync::Arc;

use rda_base::rt::MaybeSend;
use rda_model::interaction::Parsed;
use rda_model::message::Message;

use super::super::IncomingInteraction;
use super::super::needs::StateNeeds;
use super::Ctx;
#[cfg(feature = "cache")]
use super::States;
use super::sealed;
use crate::context::FromContext;
use crate::error::{Error, Result};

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
///
/// [`State<T>`]: super::State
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
impl Extract for Target<crate::interaction::resolved::Member> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        // The error for a message menu or a slash command is the user's.
        let user = Target::<rda_model::user::User>::extract(ctx).await?.0;
        let guild = ctx.guild_id()?;
        let resolved = ctx.command_data().map(|data| &data.resolved);
        let resolved = crate::interaction::resolved::Resolved::new(resolved, Some(guild));
        crate::interaction::resolved::Member::find(user.id, &resolved)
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
