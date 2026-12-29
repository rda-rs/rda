//! Traits shared by the handler contexts, for helper functions that work
//! with any of them.
//!
//! Every context type has its own methods, and nearly all that these traits
//! name are also inherent methods of each type, so a handler rarely needs
//! the traits (they are in the [prelude](crate::prelude)). They are for
//! helpers written once for several kinds of handlers:
//!
//! - [`Context`]: every context ([`Ctx`], [`ComponentCtx`], [`ModalCtx`],
//!   [`AutocompleteCtx`], [`ErrorCtx`], and with the gateway `EventCtx`,
//!   `TaskCtx`, `JobCtx` and `Flow`): the REST client, the shared state,
//!   the time, background tasks that stop with the bot, a server's
//!   settings, the storage for large data, and (feature `i18n`) the bot's
//!   translations. A context can also be handed to every helper that sends
//!   something (`channel.send(ctx, ..)`), as each is [`AsHttp`].
//! - [`InteractionContext`]: the contexts that answer a user ([`Ctx`],
//!   [`ComponentCtx`], [`ModalCtx`]): who used it, where, and the replies.
//! - [`CanOpenModal`]: the contexts whose answer may be a modal ([`Ctx`],
//!   [`ComponentCtx`]); a modal submission cannot answer with another
//!   modal.
//! - [`CanUpdate`]: the contexts that can answer by changing the message
//!   they came from ([`ComponentCtx`], [`ModalCtx`]), for a panel that
//!   buttons and forms redraw.
//!
//! [`FromContext`] is what a `#[task]` or `#[job]` can take as a parameter.
//!
//! The context traits are sealed: they are implemented by RDA's contexts only, so
//! methods can be added to them without breaking anyone.
//!
//! # Examples
//!
//! ```
//! use rda::prelude::*;
//!
//! struct Db;
//!
//! impl Db {
//!     fn greeting(&self) -> &'static str {
//!         "Welcome back!"
//!     }
//! }
//!
//! /// Answers with the greeting, from a command, a button or a modal.
//! async fn greet(ctx: &impl InteractionContext) -> Result {
//!     let db = ctx.state::<Db>()?;
//!     ctx.reply(db.greeting()).ephemeral().await?;
//!     Ok(())
//! }
//!
//! /// Greets you
//! #[command]
//! async fn hello(ctx: Ctx) -> Result {
//!     greet(&ctx).await
//! }
//!
//! #[component("greet")]
//! async fn greet_button(ctx: ComponentCtx) -> Result {
//!     greet(&ctx).await
//! }
//! # let _ = (hello, greet_button);
//! ```
//!
//! # Background tasks
//!
//! Every context can [`spawn`](Context::spawn) work that outlives the
//! handler. The task belongs to the bot: when the client shuts down,
//! [`cancelled`](Context::cancelled) completes and the shutdown waits for
//! the task, so it can stop between two steps instead of being cut off.
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Counts to a hundred, slowly
//! #[command]
//! async fn count(ctx: Ctx) -> Result {
//!     ctx.reply("Counting in the background.").await?;
//!     let stop = ctx.cancelled();
//!     ctx.spawn(async move {
//!         let work = async {
//!             for _ in 0..100 {
//!                 // .. one step of slow work ..
//!             }
//!         };
//!         tokio::select! {
//!             () = stop => {}
//!             () = work => {}
//!         }
//!     });
//!     Ok(())
//! }
//! # let _ = count;
//! ```
//!
//! [`Ctx`]: crate::interaction::ctx::Ctx
//! [`ComponentCtx`]: crate::interaction::component::ComponentCtx
//! [`ModalCtx`]: crate::interaction::modal::ModalCtx
//! [`AutocompleteCtx`]: crate::interaction::autocomplete::AutocompleteCtx
//! [`ErrorCtx`]: crate::interaction::router::ErrorCtx

use std::future::Future;
#[cfg(feature = "cache")]
use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync, TaskHandle};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::permissions::Permissions;
use rda_model::timestamp::Timestamp;
use rda_model::user::{Locale, User};

use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::background;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::{Ctx, State};
use crate::interaction::modal::ModalCtx;
use crate::interaction::needs::StateNeeds;
use crate::interaction::reply::ReplyBuilder;
use crate::interaction::resolved::Member;
use crate::interaction::router::ErrorCtx;

mod http;

pub use http::ContextHttp;

mod sealed {
    /// Keeps the context traits to RDA's own contexts.
    pub trait Sealed {}
}

/// What every handler context has: the REST client and the bot's shared
/// state. See the [module](self) for the types that implement it.
pub trait Context: sealed::Sealed + AsHttp + MaybeSend + MaybeSync + 'static {
    /// The REST client: the client's, or for a task runner or job worker
    /// started by hand, the one it was given.
    ///
    /// Passed to a helper (`channel.send(&ctx.http(), ..)`) it does what the
    /// context does: the message passes the client's outgoing middleware
    /// and gets its `allowed_mentions` default, and the permission
    /// preflight runs. `ctx.http().clone()` is a plain [`Http`] to keep; see
    /// [`ContextHttp`].
    fn http(&self) -> ContextHttp<'_>;

    /// The shared value of type `T`, given to the client with
    /// [`state`](crate::interaction::router::Router::state) (on the client
    /// builder or a router): the same value a `State<T>` handler parameter
    /// gets.
    ///
    /// # Errors
    ///
    /// An internal error when no value of type `T` was provided.
    fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>>;

    /// The current time, from the client's clock, which a test can set: for
    /// a time to compare with, or a `<t:..>` mention.
    fn now(&self) -> Timestamp {
        timestamp_now(&**self.http().clock())
    }

    /// Loads the settings `T` of `guild` from the bot's store; the defaults
    /// when the guild has changed nothing. Commands can take a
    /// [`GuildConfig<T>`](crate::config::GuildConfig) parameter instead.
    ///
    /// # Errors
    ///
    /// An internal error when the client has no store, when the store
    /// fails, or when the saved settings cannot be read as `T`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn guild_config<T: crate::config::ConfigSection>(
        &self,
        guild: GuildId,
    ) -> impl Future<Output = Result<crate::config::GuildConfig<T>>> + MaybeSend + '_ {
        crate::config::load_guild_config(self.state(), guild)
    }

    /// Storage for large data, such as transcripts, recordings and exports:
    /// [`Store::blobs`](crate::store::Store::blobs) of the bot's store.
    ///
    /// # Errors
    ///
    /// An internal error when the client has no store; the store's error
    /// when it was not told where to put blobs (`Store::blobs_in`).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Saves this channel's last messages
    /// #[command(guild_only)]
    /// async fn archive(ctx: Ctx) -> Result {
    ///     ctx.defer().await?;
    ///     let channel = ctx.channel_id();
    ///     let transcript = rda::ext::transcript(&ctx, channel).limit(500).await?;
    ///     let name = format!("transcripts/{channel}.html");
    ///     ctx.blobs()?.put(&name, transcript.to_html()).await?;
    ///     ctx.reply("Saved.").await?;
    ///     Ok(())
    /// }
    /// # let _ = archive;
    /// ```
    fn blobs(&self) -> Result<crate::store::Blobs> {
        let store = self.state::<crate::store::Store>().map_err(|_| {
            crate::Error::internal(
                "`ctx.blobs()` needs a store: give the client one with `ClientBuilder::store`",
            )
        })?;
        Ok(store.blobs()?)
    }

    /// Starts `task` in the background, tracked by the bot: when the
    /// client (or the HTTP-mode endpoint) shuts down,
    /// [`cancelled`](Self::cancelled) completes and the shutdown waits
    /// for the task to finish; see `Ctx::spawn`. A task runner or job
    /// worker started by hand does the same when it is stopped.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime; handlers
    /// always run inside one.
    fn spawn<F>(&self, task: F) -> TaskHandle
    where
        F: Future<Output = ()> + MaybeSend + 'static;

    /// Completes when the bot begins to shut down: the signal for
    /// [spawned](Self::spawn) tasks and long loops to stop. See
    /// `Ctx::cancelled`. In a task or job it also completes when that run
    /// should stop for a reason of its own, such as a lost lease.
    fn cancelled(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<Self>;

    /// Completes when the bot begins to shut down, also in a task or job:
    /// for work left for later that goes on when the run was told to stop.
    #[doc(hidden)]
    fn bot_stops(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<Self>;

    /// The typed `message` from the client's translations, in the user's
    /// language where the context has a user (an interaction), else in
    /// the default locale; the key itself when no translation has it.
    /// See `Ctx::t`.
    #[cfg(feature = "i18n")]
    fn t<M: crate::i18n::Message>(&self, message: M) -> String;

    /// A [`Resolver`](crate::resolve::Resolver) that looks guild data up
    /// in the client's cache, then in the client's external store, then
    /// at Discord; see `Ctx::resolve`.
    #[cfg(feature = "cache")]
    fn resolve(&self) -> crate::resolve::Resolver {
        crate::resolve::Resolver::from_context(self)
    }

    /// The client's in-memory cache, the same as an `Arc<Cache>` handler
    /// parameter. [`resolve`](Self::resolve) also finds what is not cached.
    ///
    /// # Errors
    ///
    /// An internal error when the cache was turned off, and for a bot
    /// without a gateway connection, which has none.
    #[cfg(feature = "cache")]
    fn cache(&self) -> Result<Arc<rda_cache::Cache>> {
        self.state::<Arc<rda_cache::Cache>>()
            .map(|cache| Arc::clone(&*cache))
            .map_err(|_| crate::interaction::ctx::cache_off())
    }

    /// Whether the plugin `P` is on in `guild`: for the events and tasks of
    /// a [toggleable](crate::plugin::App::toggleable) plugin, which run in
    /// every server. Its commands and components ask by themselves.
    ///
    /// The answer is the server's own setting
    /// ([`PluginToggles`](crate::plugin::PluginToggles)), else the default
    /// given to `toggleable`. A plugin added by another toggleable plugin is
    /// off where that one is.
    ///
    /// # Errors
    ///
    /// An internal error when `P` is not one of the bot's plugins or is not
    /// toggleable, and when the bot has no store; the store's error when it
    /// cannot be read.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct Levels;
    ///
    /// impl Plugin for Levels {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.toggleable(Toggle::Off).on(async |message: MessageCreate, ctx: EventCtx| {
    ///             let Some(guild) = message.guild_id else { return Ok(()) };
    ///             if ctx.plugin_enabled::<Levels>(guild).await? {
    ///                 // .. count the message ..
    ///             }
    ///             Ok(())
    ///         });
    ///         Ok(())
    ///     }
    /// }
    /// ```
    fn plugin_enabled<P: crate::plugin::Plugin>(
        &self,
        guild: GuildId,
    ) -> impl Future<Output = Result<bool>> + MaybeSend + '_ {
        crate::plugin::toggle::plugin_enabled::<P>(self, guild)
    }

    /// The bot's recurring tasks, to [control](crate::tasks::TaskControl)
    /// one of them: `ctx.tasks().get("refresh")` pauses, resumes, runs or
    /// reschedules the task `refresh`. Empty when the bot has no tasks.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn tasks(&self) -> crate::tasks::Tasks {
        self.state::<crate::tasks::Tasks>()
            .map(|tasks| crate::tasks::Tasks::clone(&tasks))
            .unwrap_or_default()
    }
}

/// What the contexts that answer a user have: who used the command,
/// component or modal, where, and the replies. Implemented by
/// [`Ctx`], [`ComponentCtx`] and [`ModalCtx`].
pub trait InteractionContext: Context {
    /// The ID of the user who used it.
    fn user_id(&self) -> UserId;

    /// The user who used it; see [`Ctx::user`].
    fn user(&self) -> &User;

    /// The server membership of the user who used it; see [`Ctx::member`].
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild, so
    /// `?` answers the user.
    fn member(&self) -> Result<&Member>;

    /// The guild it was used in.
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild, so
    /// `?` answers the user.
    fn guild_id(&self) -> Result<GuildId>;

    /// A reason for the audit log that says who asked for the action, as the
    /// log itself names the bot: `alex (80351110224678912): spam`, or
    /// `alex (80351110224678912)` without a `reason`.
    ///
    /// For `.reason(..)` on a request, which cuts it to Discord's limit of 512
    /// characters.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// Kicks a member
    /// #[command(guild_only, permissions = KICK_MEMBERS)]
    /// async fn kick(
    ///     ctx: Ctx,
    ///     #[option(desc = "Who to kick")] member: Member,
    ///     #[option(desc = "Why")] reason: Option<String>,
    /// ) -> Result {
    ///     ctx.guild_id()?
    ///         .kick(&ctx, member.id())
    ///         .reason(ctx.audit_reason(reason.as_deref()))
    ///         .await?;
    ///     ctx.reply("Done.").ephemeral().await?;
    ///     Ok(())
    /// }
    /// # let _ = kick;
    /// ```
    fn audit_reason(&self, reason: Option<&str>) -> String {
        let user = self.user();
        match reason.map(str::trim).filter(|reason| !reason.is_empty()) {
            Some(reason) => format!("{} ({}): {reason}", user.username, user.id),
            None => format!("{} ({})", user.username, user.id),
        }
    }

    /// The channel it was used in; see [`Ctx::channel_id`].
    fn channel_id(&self) -> ChannelId;

    /// The language the user has Discord set to; `None` when Discord sent
    /// none, and for a prefix command (see [`Ctx::locale`]).
    fn locale(&self) -> Option<&Locale>;

    /// The guild's preferred language, for messages the whole server sees;
    /// see [`Ctx::guild_locale`].
    fn guild_locale(&self) -> Option<&Locale>;

    /// The permissions of the user who used it, in the channel it was used
    /// in; `None` outside a guild and for a prefix command. See
    /// [`Ctx::user_permissions`].
    fn user_permissions(&self) -> Option<Permissions>;

    /// The permissions the app has where it was used; `None` for a prefix
    /// command. See [`Ctx::app_permissions`].
    fn app_permissions(&self) -> Option<Permissions>;

    /// The voice channel the user is in; see [`Ctx::voice_channel`].
    ///
    /// # Errors
    ///
    /// A user error outside a guild and for a user who is in none, so `?`
    /// answers the user; otherwise as for [`Ctx::voice_channel`].
    #[cfg(feature = "cache")]
    fn voice_channel(&self) -> impl Future<Output = Result<ChannelId>> + MaybeSend + '_;

    /// Answers, whatever the state: the first answer, the deferred
    /// placeholder, or a followup once answered. Chain options on the
    /// returned [`ReplyBuilder`] and `.await` it; see [`Ctx::reply`].
    ///
    /// # Errors
    ///
    /// At the `.await`, as for [`Ctx::reply`].
    fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_>;

    /// Sends a followup message after the first answer; see
    /// [`Ctx::followup`].
    ///
    /// # Errors
    ///
    /// At the `.await`, as for [`Ctx::followup`].
    fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_>;

    /// Acknowledges the use and shows a loading state, for work that takes
    /// longer than 3 seconds; see [`Ctx::defer`].
    ///
    /// # Errors
    ///
    /// As for [`Ctx::defer`].
    fn defer(&self) -> impl Future<Output = Result> + MaybeSend + '_;
}

/// The contexts whose answer may be a modal: [`Ctx`] and
/// [`ComponentCtx`]. A modal submission ([`ModalCtx`]) cannot answer with
/// another modal, so it does not implement this.
pub trait CanOpenModal: InteractionContext {
    /// Opens the modal `M` and waits for the user to send it; see
    /// [`Ctx::modal`].
    #[cfg(feature = "gateway")]
    fn modal<M: crate::interaction::modal::Modal>(
        &self,
    ) -> crate::interaction::modal::ModalRequest<'_, M>;

    /// Opens `form` as the answer; see [`Ctx::show_modal`].
    ///
    /// # Errors
    ///
    /// As for [`Ctx::show_modal`].
    fn show_modal(
        &self,
        form: rda_http::builders::modal::Form,
    ) -> impl Future<Output = Result> + MaybeSend + '_;
}

/// The contexts that can answer by changing the message they came from:
/// [`ComponentCtx`] and [`ModalCtx`] (for a modal opened from a component).
///
/// Use it for the drawing half of a panel, which its buttons, menus and
/// forms share:
///
/// ```
/// use rda::prelude::*;
///
/// async fn show(ctx: &impl CanUpdate, volume: u8) -> Result {
///     let buttons = Component::row([Button::primary("louder", "Louder")]);
///     ctx.update(Reply::new().content(format!("Volume: {volume}")).component(buttons)).await?;
///     Ok(())
/// }
///
/// #[component("louder")]
/// async fn louder(ctx: ComponentCtx) -> Result {
///     show(&ctx, 11).await
/// }
/// # let _ = louder;
/// ```
pub trait CanUpdate: InteractionContext {
    /// Edits the message the component is on, as the answer; see
    /// [`ComponentCtx::update`] and [`ModalCtx::update`].
    ///
    /// # Errors
    ///
    /// At the `.await`, as for these.
    fn update(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_>;
}

impl CanUpdate for ComponentCtx {
    fn update(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        ComponentCtx::update(self, reply)
    }
}

impl CanUpdate for ModalCtx {
    fn update(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        ModalCtx::update(self, reply)
    }
}

/// A value made from any context: what every handler can take as a
/// parameter, a command as well as an event, a `#[task]`, a `#[job]` and a
/// `#[flow]`.
///
/// Implemented for [`State<T>`](State), the REST client [`Http`] and, with
/// the `cache` feature, `Arc<Cache>` and `Resolver`.
/// Implement it for a type of your own to give several handlers the same few
/// values at once; that one implementation is enough for all of them, also
/// for commands with a prefix form.
///
/// It reads what every context has, and does not wait for anything. For a
/// parameter that belongs to one kind of handler, such as the server a
/// command was used in, or that makes a request, implement
/// [`Extract`](crate::interaction::ctx::Extract) (commands, components and
/// forms) or `FromEventCtx` (events) instead. A type has one of them, not
/// both.
///
/// Every handler takes `Option` of one too: it is `None` when there is no
/// such value, such as `Option<State<T>>` in a bot that provided no `T`, and
/// nothing warns about the missing value then.
///
/// # Examples
///
/// ```
/// use rda::context::FromContext;
/// use rda::prelude::*;
///
/// struct Db;
///
/// /// What most tasks here need.
/// struct Services {
///     db: State<Db>,
///     http: Http,
/// }
///
/// impl FromContext for Services {
///     fn from_context(ctx: &impl Context) -> Result<Self> {
///         Ok(Self { db: ctx.state()?, http: ctx.http().clone() })
///     }
/// }
///
/// #[task(every = hours(1))]
/// async fn clean_up(ctx: TaskCtx, services: Services) -> Result {
///     let _ = (&services.db, &services.http);
///     Ok(())
/// }
///
/// /// Shows how full the database is
/// #[command]
/// async fn usage(ctx: Ctx, services: Services) -> Result {
///     let _ = &services.db;
///     Ok(())
/// }
/// # let _ = (clean_up, usage);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a parameter of a task, job or flow",
    label = "not made from the context",
    note = "after `ctx: TaskCtx` (the payload of a job, the `Flow`) come shared values: `State<T>`, \
            `Arc<Cache>`, `Resolver`, `Http`, or a type of yours that implements `FromContext`"
)]
pub trait FromContext: Sized {
    /// Builds the value for one use of the handler.
    ///
    /// # Errors
    ///
    /// Any error; the handler does not run then, and the
    /// error goes where its own errors go.
    fn from_context(ctx: &impl Context) -> Result<Self>;

    /// Names the shared values the parameter cannot do without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(needs: &mut StateNeeds) {
        let _ = needs;
    }
}

/// What a `#[task]`, `#[job]` or `#[flow]` takes after its context: a
/// [`FromContext`] value or `Option` of one. Not a public API: the generated
/// code calls it, so that `FromContext` itself has no `Option` impl, which
/// would overlap with the one of `Extract`.
#[doc(hidden)]
pub trait ContextParam: Sized {
    /// Builds the parameter.
    ///
    /// # Errors
    ///
    /// As [`FromContext::from_context`].
    fn context_param(ctx: &impl Context) -> Result<Self>;
}

impl<T: FromContext> ContextParam for T {
    fn context_param(ctx: &impl Context) -> Result<Self> {
        T::from_context(ctx)
    }
}

impl<T: FromContext> ContextParam for Option<T> {
    fn context_param(ctx: &impl Context) -> Result<Self> {
        T::from_context(ctx).map(Some).or_else(Error::absent)
    }
}

impl<T: MaybeSend + MaybeSync + 'static> FromContext for State<T> {
    fn from_context(ctx: &impl Context) -> Result<Self> {
        ctx.state()
    }

    fn needs_states(needs: &mut StateNeeds) {
        needs.state::<T>();
    }
}

/// The REST client, as from [`Context::http`].
impl FromContext for Http {
    fn from_context(ctx: &impl Context) -> Result<Self> {
        Ok(ctx.http().client().clone())
    }
}

/// The client's in-memory cache, as from [`Context::cache`].
#[cfg(feature = "cache")]
impl FromContext for Arc<rda_cache::Cache> {
    fn from_context(ctx: &impl Context) -> Result<Self> {
        ctx.cache()
    }
}

/// The lookup chain, as from [`Context::resolve`].
#[cfg(feature = "cache")]
impl FromContext for crate::resolve::Resolver {
    fn from_context(ctx: &impl Context) -> Result<Self> {
        Ok(ctx.resolve())
    }
}

/// Implements [`Context`] for a type with inherent methods of the same
/// names, and the methods in `own`.
macro_rules! context {
    ($type:ty) => {
        context!($type, {
            fn bot_stops(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
                <$type>::cancelled(self)
            }
        });
    };
    ($type:ty, { $($own:tt)* }) => {
        impl sealed::Sealed for $type {}

        impl Context for $type {
            fn http(&self) -> ContextHttp<'_> {
                <$type>::http(self)
            }

            $($own)*

            fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
                <$type>::state(self)
            }

            fn spawn<F>(&self, task: F) -> TaskHandle
            where
                F: Future<Output = ()> + MaybeSend + 'static,
            {
                <$type>::spawn(self, task)
            }

            fn cancelled(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
                <$type>::cancelled(self)
            }

            #[cfg(feature = "i18n")]
            fn t<M: crate::i18n::Message>(&self, message: M) -> String {
                <$type>::t(self, message)
            }
        }
    };
}

/// Adds the inherent `spawn` and `cancelled` to a context type whose
/// tasks go into the tracker `$tracker` computes from `$ctx`.
macro_rules! tasks {
    ($type:ty, |$ctx:ident| $tracker:expr) => {
        tasks!($type, |$ctx| $tracker, |task| task, "");
    };
    ($type:ty, |$ctx:ident| $tracker:expr, |$task:ident| $tracked:expr, $answer:literal) => {
        impl $type {
            /// Starts `task` in the background, tracked by the bot, and
            /// returns its handle; dropping the handle leaves the task
            /// running, [`abort`](TaskHandle::abort) stops it.
            ///
            /// Use it for work that outlives the handler: a slow export
            /// after a quick "on it" answer, a follow-up message later.
            /// Unlike a bare `tokio::spawn`, the task belongs to the bot:
            /// when the client (or the HTTP-mode endpoint) shuts down,
            #[doc = concat!("[`cancelled`](", stringify!($type), "::cancelled)")]
            /// completes, and the shutdown waits for the task (up to its
            /// time limit) before the process exits. A task that runs
            /// longer than a moment should select on `cancelled` and stop.
            /// Clone what the task needs (the context is cheap to clone)
            /// and move it in.
            ///
            #[doc = $answer]
            ///
            /// The task keeps the default request priority of the code
            /// that spawns it (see
            /// [`Priority::scope`](rda_http::client::Priority::scope)): a
            /// task spawned from a job still sends at `Background`.
            ///
            /// The task runs in the tracker of the worker that received
            /// the interaction, or for prefix commands, events, tasks and
            /// jobs the tracker of the running client. In HTTP mode with a
            /// handler of your own, call `InteractionHandler::shutdown`
            /// before the process exits so it can wait for the task.
            ///
            /// # Panics
            ///
            /// On native targets, when called outside a tokio runtime;
            /// handlers always run inside one.
            pub fn spawn<F>(&self, task: F) -> TaskHandle
            where
                F: Future<Output = ()> + MaybeSend + 'static,
            {
                let ($ctx, $task) = (self, task);
                background::spawn(&$tracker, $tracked)
            }

            /// Completes when the bot begins to shut down (the client or
            /// the HTTP-mode endpoint stops), at once if it already
            /// has. The future owns what it needs, so it can be moved into
            #[doc = concat!("a [spawned](", stringify!($type), "::spawn) task")]
            /// and raced against its work; see the
            /// [module](crate::context#background-tasks) for an example.
            pub fn cancelled(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
                let $ctx = self;
                background::cancelled(&$tracker)
            }
        }
    };
}

tasks!(
    Ctx,
    |ctx| ctx.tracker(),
    |task| ctx.track(task),
    "The task may send the command's answer: when the handler returned \
     without one while a task that was given a context runs, the answer is \
     only missing once the task ended."
);
tasks!(
    ComponentCtx,
    |ctx| Ctx::tracker(ctx),
    |task| Ctx::track(ctx, task),
    ""
);
tasks!(
    ModalCtx,
    |ctx| Ctx::tracker(ctx),
    |task| Ctx::track(ctx, task),
    "The task may answer the form: when the handler returned without an \
     answer while a task that was given a context runs, the answer is only \
     missing once the task ended."
);
tasks!(AutocompleteCtx, |ctx| ctx.ctx().tracker());
tasks!(ErrorCtx, |ctx| ctx.tracker());
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
tasks!(crate::event::EventCtx, |ctx| background::tracker_or_new(
    ctx.states()
));
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
tasks!(crate::flow::Flow, |ctx| ctx
    .interaction()
    .responder
    .tracker()
    .clone());

/// Adds the inherent `spawn` and `cancelled` to a context of a task runner
/// or job worker, whose run can be told to stop apart from the bot.
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
macro_rules! run_tasks {
    ($type:ty, $what:literal, $by:literal, $lost:literal) => {
        impl $type {
            /// Starts `task` in the background, tracked by the client that
            /// runs this
            #[doc = concat!($what, ",")]
            /// and returns its handle; dropping the handle leaves the task
            /// running, [`abort`](TaskHandle::abort) stops it. When the
            /// client shuts down,
            #[doc = concat!("[`cancelled`](", stringify!($type), "::cancelled)")]
            /// completes and the shutdown waits for the task (up to its
            /// time limit). The task keeps the default request priority
            /// of the code that spawns it. See [`Ctx::spawn`].
            ///
            #[doc = $by]
            ///
            /// # Panics
            ///
            /// On native targets, when called outside a tokio runtime;
            /// runs always happen inside one.
            pub fn spawn<F>(&self, task: F) -> TaskHandle
            where
                F: Future<Output = ()> + MaybeSend + 'static,
            {
                background::spawn(&background::tracker_or_new(self.states()), task)
            }

            /// Completes when this
            #[doc = concat!($what, " should stop, at once if it already should:")]
            /// the bot begins to shut down (or a runner or worker started
            /// by hand is stopped), or
            #[doc = concat!($lost, ".")]
            /// The future owns what it needs, so it can be moved into a
            #[doc = concat!("[spawned](", stringify!($type), "::spawn) task")]
            /// and raced against its work, which then stops for the same
            /// reasons, also after the run itself has ended.
            #[doc = concat!("[`stopping`](", stringify!($type), "::stopping)")]
            /// is the same signal for the run itself.
            pub fn cancelled(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
                let run = self.stop().clone();
                let bot = background::tracker_or_new(self.states());
                async move {
                    crate::race::first(run.cancelled(), bot.cancellation().cancelled()).await;
                }
            }
        }
    };
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
run_tasks!(
    crate::tasks::TaskCtx,
    "task",
    "A [`Runner`](crate::tasks::Runner) started by hand tracks the task \
     itself: it tells it to stop when it is stopped, and waits for it for \
     its grace period.",
    "a [singleton](crate::tasks::TaskScope::Singleton) lost its lease, so \
     that another process may run the task now"
);
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
run_tasks!(
    crate::jobs::JobCtx,
    "job",
    "A worker started by hand tracks the task itself: it tells it to stop \
     when it is stopped, and waits for it for its grace period. A \
     [`Drain`](crate::jobs::Drain) waits for the task until its time \
     budget is used up, then tells it to stop.",
    "the worker lost the job's claim, so that another worker may run it now"
);

/// Adds the inherent `resolve` and `cache` to a context type with inherent
/// `http` and `state` methods.
#[cfg(feature = "cache")]
macro_rules! resolver {
    ($type:ty, $path:literal) => {
        impl $type {
            /// A [`Resolver`](crate::resolve::Resolver) for guild data
            /// the handler needs but the event or interaction did not
            /// carry: it answers from the client's cache when the guild is
            /// cached and ready, else from the external store given with
            /// [`external_store`](crate::interaction::router::Router::external_store),
            /// else with a REST request. A channel or role fetched from
            /// Discord is added to the cache, so the next lookup is local.
            ///
            /// The resolver is cheap to build and to clone, and holds no
            /// data of its own, so it can be kept and reused. With the cache
            /// off (and in HTTP mode, which has no gateway cache) it starts
            /// at the external store, and without a store it asks Discord.
            ///
            /// # Examples
            ///
            /// ```no_run
            #[doc = concat!("# async fn run(ctx: ", $path, ", guild: rda::model::id::GuildId, role: rda::model::id::RoleId) -> rda::Result {")]
            /// let role = ctx.resolve().role(guild, role).await?;
            /// println!("{}", role.name);
            /// # Ok(()) }
            /// ```
            pub fn resolve(&self) -> crate::resolve::Resolver {
                crate::resolve::Resolver::from_context(self)
            }

            /// The client's in-memory [`Cache`](rda_cache::Cache), the same
            /// as an `Arc<Cache>` handler parameter, for helpers that get
            /// only the context. It answers from memory and says nothing
            /// about what is not cached; [`resolve`](Self::resolve) asks
            /// Discord then.
            ///
            /// # Errors
            ///
            /// An internal error when the cache was turned off, and for a
            /// bot without a gateway connection, which has none.
            pub fn cache(&self) -> Result<Arc<rda_cache::Cache>> {
                Context::cache(self)
            }
        }
    };
}

#[cfg(feature = "cache")]
resolver!(Ctx, "rda::interaction::ctx::Ctx");
// `ComponentCtx` and `ModalCtx` deref to `Ctx`, but the trait's `resolve`
// would be found before `Ctx::resolve`.
#[cfg(feature = "cache")]
resolver!(ComponentCtx, "rda::interaction::component::ComponentCtx");
#[cfg(feature = "cache")]
resolver!(ModalCtx, "rda::interaction::modal::ModalCtx");
#[cfg(feature = "cache")]
resolver!(
    AutocompleteCtx,
    "rda::interaction::autocomplete::AutocompleteCtx"
);
#[cfg(feature = "cache")]
resolver!(ErrorCtx, "rda::interaction::router::ErrorCtx");
#[cfg(all(feature = "cache", feature = "gateway", not(target_arch = "wasm32")))]
resolver!(crate::event::EventCtx, "rda::event::EventCtx");
#[cfg(all(feature = "cache", feature = "gateway", not(target_arch = "wasm32")))]
resolver!(crate::tasks::TaskCtx, "rda::tasks::TaskCtx");
#[cfg(all(feature = "cache", feature = "gateway", not(target_arch = "wasm32")))]
resolver!(crate::jobs::JobCtx, "rda::jobs::JobCtx");
#[cfg(all(feature = "cache", feature = "flows", not(target_arch = "wasm32")))]
resolver!(crate::flow::Flow, "rda::flow::Flow");

/// Adds the inherent `t` to a context type whose texts `$translator`
/// picks from `$ctx`.
#[cfg(feature = "i18n")]
macro_rules! translations {
    ($type:ty, $who:literal, |$ctx:ident| $translator:expr) => {
        impl $type {
            /// The typed `message` from the client's translations
            /// ([`ClientBuilder::locales`](crate#feature-flags)),
            #[doc = $who]
            /// The structs come from [`i18n!`](crate::i18n!), so a
            /// misspelled key or a missing argument does not compile.
            /// Falls back to the default locale; returns the key itself
            /// when no translation has it or the client has no
            /// translations, so a gap shows up in the text.
            pub fn t<M: crate::i18n::Message>(&self, message: M) -> String {
                let $ctx = self;
                $translator.show_app(&crate::texts::Text::from_message(&message))
            }
        }
    };
}

/// Adds the inherent `t` to a context that derefs to a [`Ctx`]: the
/// trait's `t` would otherwise be found before `Ctx::t`.
#[cfg(feature = "i18n")]
macro_rules! ctx_translations {
    ($type:ty) => {
        impl $type {
            /// The typed `message` from the client's translations in the
            /// user's language; see [`Ctx::t`].
            pub fn t<M: crate::i18n::Message>(&self, message: M) -> String {
                Ctx::t(self, message)
            }
        }
    };
}

#[cfg(feature = "i18n")]
ctx_translations!(ComponentCtx);
#[cfg(feature = "i18n")]
ctx_translations!(ModalCtx);
#[cfg(feature = "i18n")]
translations!(
    AutocompleteCtx,
    "in the language of the user who is typing.",
    |ctx| crate::texts::Translator::new(&ctx.interaction().states, &ctx.interaction().payload)
);
#[cfg(feature = "i18n")]
translations!(
    ErrorCtx,
    "in the language of the user the error happened to (the default \
     locale for a prefix command).",
    |ctx| ctx.translator()
);
#[cfg(all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32")))]
translations!(
    crate::event::EventCtx,
    "in the default locale: an event has no user language.",
    |ctx| crate::texts::Translator::without_locale(ctx.states())
);
#[cfg(all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32")))]
translations!(
    crate::tasks::TaskCtx,
    "in the default locale: a task has no user language.",
    |ctx| crate::texts::Translator::without_locale(ctx.states())
);
#[cfg(all(
    feature = "i18n",
    any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    )
))]
translations!(
    crate::jobs::JobCtx,
    "in the default locale: a job has no user language.",
    |ctx| crate::texts::Translator::without_locale(ctx.states())
);
#[cfg(all(feature = "i18n", feature = "flows", not(target_arch = "wasm32")))]
translations!(
    crate::flow::Flow,
    "in the language of the user of the current interaction.",
    |ctx| crate::texts::Translator::new(&ctx.interaction().states, &ctx.interaction().payload)
);

/// The current time of `clock` as a [`Timestamp`]. A clock outside the
/// years 0000 to 9999, which no real clock is, reads as the Unix epoch.
pub(crate) fn timestamp_now(clock: &dyn rda_base::time::Clock) -> Timestamp {
    const EPOCH: Timestamp = match Timestamp::from_unix_millis(0) {
        Some(epoch) => epoch,
        None => panic!("the Unix epoch is a valid timestamp"),
    };
    Timestamp::from_wall(clock.wall()).unwrap_or(EPOCH)
}

/// `at` as a [`Timestamp`], for a time shown to the user. One outside the
/// years 0000 to 9999 becomes the nearest a timestamp has.
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
pub(crate) fn timestamp(at: rda_base::time::Wall) -> Timestamp {
    Timestamp::saturating_from_wall(at)
}

/// Adds the inherent `now` to a context type whose clock `$clock`
/// computes from `$ctx`.
macro_rules! now {
    ($type:ty, $path:literal, |$ctx:ident| $clock:expr) => {
        impl $type {
            /// The current time, from the client's clock: for an embed's
            /// timestamp, a `<t:..>` mention or a time to compare against.
            ///
            /// Unlike reading the system clock directly, it follows the
            /// clock the client was built with, so a test with a test
            /// clock sees the time it set.
            ///
            /// # Examples
            ///
            /// ```no_run
            /// use rda::prelude::*;
            ///
            #[doc = concat!("# fn run(ctx: ", $path, ") {")]
            /// let embed = Embed::new().title("Status").timestamp(ctx.now());
            /// # let _ = embed; }
            /// ```
            pub fn now(&self) -> Timestamp {
                let $ctx = self;
                timestamp_now(&**$clock)
            }
        }
    };
}

now!(Ctx, "rda::interaction::ctx::Ctx", |ctx| ctx.http().clock());
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
now!(crate::event::EventCtx, "rda::event::EventCtx", |ctx| ctx
    .http()
    .clock());
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
now!(crate::tasks::TaskCtx, "rda::tasks::TaskCtx", |ctx| ctx
    .clock());
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
now!(crate::jobs::JobCtx, "rda::jobs::JobCtx", |ctx| ctx
    .jobs()
    .store()
    .clock());

context!(Ctx);
context!(ComponentCtx);
context!(ModalCtx);
context!(AutocompleteCtx);
context!(ErrorCtx);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
context!(crate::event::EventCtx);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
context!(crate::tasks::TaskCtx, {
    fn now(&self) -> Timestamp {
        crate::tasks::TaskCtx::now(self)
    }

    fn bot_stops(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
        background::cancelled(&background::tracker_or_new(self.states()))
    }
});
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
context!(crate::jobs::JobCtx, {
    fn now(&self) -> Timestamp {
        crate::jobs::JobCtx::now(self)
    }

    fn bot_stops(&self) -> impl Future<Output = ()> + MaybeSend + 'static + use<> {
        background::cancelled(&background::tracker_or_new(self.states()))
    }
});
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
context!(crate::flow::Flow);

/// Implements [`InteractionContext`] (and with `modal`, [`CanOpenModal`])
/// for a type that is or derefs to a [`Ctx`].
macro_rules! interaction_context {
    ($type:ty $(, $modal:ident)?) => {
        impl InteractionContext for $type {
            fn user_id(&self) -> UserId {
                Ctx::user_id(self)
            }

            fn user(&self) -> &User {
                Ctx::user(self)
            }

            fn member(&self) -> Result<&Member> {
                Ctx::member(self)
            }

            fn guild_id(&self) -> Result<GuildId> {
                Ctx::guild_id(self)
            }

            fn channel_id(&self) -> ChannelId {
                Ctx::channel_id(self)
            }

            fn locale(&self) -> Option<&Locale> {
                Ctx::locale(self)
            }

            fn guild_locale(&self) -> Option<&Locale> {
                Ctx::guild_locale(self)
            }

            fn user_permissions(&self) -> Option<Permissions> {
                Ctx::user_permissions(self)
            }

            fn app_permissions(&self) -> Option<Permissions> {
                Ctx::app_permissions(self)
            }

            #[cfg(feature = "cache")]
            fn voice_channel(&self) -> impl Future<Output = Result<ChannelId>> + MaybeSend + '_ {
                Ctx::voice_channel(self)
            }

            fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
                Ctx::reply(self, reply)
            }

            fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
                Ctx::followup(self, reply)
            }

            fn defer(&self) -> impl Future<Output = Result> + MaybeSend + '_ {
                Ctx::defer(self)
            }
        }

        $(interaction_context!(@$modal $type);)?
    };
    (@modal $type:ty) => {
        impl CanOpenModal for $type {
            #[cfg(feature = "gateway")]
            fn modal<M: crate::interaction::modal::Modal>(
                &self,
            ) -> crate::interaction::modal::ModalRequest<'_, M> {
                Ctx::modal(self)
            }

            fn show_modal(
                &self,
                form: rda_http::builders::modal::Form,
            ) -> impl Future<Output = Result> + MaybeSend + '_ {
                Ctx::show_modal(self, form)
            }
        }
    };
}

interaction_context!(Ctx, modal);
interaction_context!(ComponentCtx, modal);
interaction_context!(ModalCtx);

#[cfg(test)]
mod tests {
    use super::*;

    fn is_context<C: Context>() {}

    /// Compiles only if the trait's task methods are usable generically.
    #[allow(dead_code)]
    fn spawns<C: Context>(ctx: &C) -> Result<()> {
        let stop = ctx.cancelled();
        let _handle = ctx.spawn(stop);
        Ok(())
    }
    fn opens_modals<C: CanOpenModal>() {}
    fn updates<C: CanUpdate>() {}

    #[test]
    fn every_context_is_one() {
        is_context::<Ctx>();
        is_context::<ComponentCtx>();
        is_context::<ModalCtx>();
        is_context::<AutocompleteCtx>();
        is_context::<ErrorCtx>();
        opens_modals::<Ctx>();
        opens_modals::<ComponentCtx>();
        updates::<ComponentCtx>();
        updates::<ModalCtx>();
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        {
            is_context::<crate::event::EventCtx>();
            is_context::<crate::tasks::TaskCtx>();
            is_context::<crate::jobs::JobCtx>();
        }
    }

    fn reaches_discord<C: crate::ext::AsHttp>() {}

    #[test]
    fn every_context_reaches_discord() {
        reaches_discord::<Ctx>();
        reaches_discord::<ComponentCtx>();
        reaches_discord::<ModalCtx>();
        reaches_discord::<AutocompleteCtx>();
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        {
            reaches_discord::<crate::event::EventCtx>();
            reaches_discord::<crate::tasks::TaskCtx>();
            reaches_discord::<crate::jobs::JobCtx>();
        }
    }
}
