//! Receiving interactions over HTTP: an *Interactions Endpoint URL* server
//! that runs the same commands, components and modals as a gateway
//! `Client`. It needs only the `http-mode` feature; the gateway feature
//! can be left out.
//!
//! When an Interactions Endpoint URL is set on the app's *General
//! Information* page in the Developer Portal, Discord sends every
//! interaction to that URL as a signed `POST` request **instead of** over
//! the gateway. [`HttpBot`] serves that URL.
//!
//! The example uses the built-in server, which exists on native targets.
//! On wasm32 (a serverless platform such as Cloudflare Workers) there is
//! no server and no tokio: the platform's request handler passes each
//! request to [`HttpBot::into_handler`], and time comes from the
//! JavaScript clock.
//!
//! ```no_run
//! use rda::http_mode::HttpBot;
//! use rda::prelude::*;
//! use rda::crypto::PublicKey;
//!
//! /// Answers with pong
//! #[command]
//! async fn ping(ctx: Ctx) -> Result {
//!     ctx.reply("pong").await?;
//!     Ok(())
//! }
//!
//! # async fn run() -> Result {
//! let key: PublicKey = std::env::var("DISCORD_PUBLIC_KEY")?.parse()?;
//! HttpBot::builder(key)
//!     .commands(ping)
//!     .path("/interactions")
//!     .build()?
//!     .serve(
//!         Token::from_env()?,
//!         ([0, 0, 0, 0], 8080),
//!         rda::shutdown_signal(),
//!     )
//!     .await
//! # }
//! ```
//!
//! [`rda::shutdown_signal`](crate::shutdown_signal) completes on Ctrl-C and
//! on `SIGTERM`, so the bot also stops cleanly in a container.
//!
//! # What happens to a request
//!
//! 1. Only `POST` to the configured path is served, with the limits of the
//!    built-in server: a 1 MiB body with a `Content-Length`, 5 seconds for
//!    the head and 10 for the body, a bounded number of connections.
//! 2. The Ed25519 signature over `X-Signature-Timestamp` and the raw body
//!    is checked with the app's public key, and the timestamp must be
//!    within 15 seconds of the local clock (see
//!    [`HttpBotBuilder::timestamp_window`]). Any failure is answered `401`
//!    without parsing the body: Discord checks this with deliberately
//!    invalid signatures.
//! 3. A body that is not JSON gets `400`. A `PING` (type 1, sent when the
//!    URL is saved in the Developer Portal) gets a `PONG`.
//! 4. An interaction ID seen before within twice the timestamp window (30
//!    seconds by default; a replay its signature would still pass) gets an
//!    empty `200` and runs nothing. This check lives in this process,
//!    and, with a [`ReplayStore`] set
//!    ([`HttpBotBuilder::replay_store`]), also in a store every replica
//!    shares.
//! 5. Everything else goes to the same [`Router`] and interaction worker a
//!    gateway client uses: middleware, checks, cooldowns, error handlers
//!    and the automatic defer all work unchanged.
//!
//! # The initial response is the HTTP response
//!
//! Over HTTP, the first answer to an interaction is the body of the HTTP
//! response to Discord's request, not a REST callback. The handler's first
//! [`reply`](crate::interaction::Responder::reply),
//! [`defer`](crate::interaction::Responder::defer),
//! [`update`](crate::interaction::Responder::update) or
//! [modal](crate::interaction::Responder::modal) becomes that body (with
//! files, a `multipart/form-data` body); every later answer goes over REST
//! with the interaction token through the bot's REST client, exactly as in
//! a gateway bot.
//!
//! A slow handler is deferred as usual: unless the command turned it off,
//! the automatic defer is sent 2.5 seconds after the request arrived, as
//! the HTTP body, and the handler carries on and answers with followups.
//! If nothing was sent after 2.8 seconds (the automatic defer is off), the
//! server defers itself in the way the interaction's kind calls for, so
//! Discord always gets an answer within its three seconds. An autocomplete
//! request cannot be deferred: without choices by then it gets an empty
//! list. A modal can only be the first answer, so it must be opened within
//! that time.
//!
//! Because the response is the HTTP body, Discord returns no message for
//! it: the handle the first `reply` returns knows neither the message nor
//! its ID yet. Call [`ReplyHandle::message`] to fetch it when you need it.
//!
//! [`ReplyHandle::message`]: crate::interaction::ReplyHandle::message
//!
//! That first answer completes once the response was delivered. The
//! built-in server ([`HttpBot::serve`]) delivers it when the response
//! bytes were written to the connection in full; if the write fails, the
//! answer fails with [`ResponseError::Expired`] and the interaction counts
//! as expired, so later answers do not go the followup way for a response
//! Discord never received. An [`InteractionHandler`] cannot see the writes
//! of the server in front of it (your own server, or a Cloudflare Worker):
//! there the answer completes when [`InteractionHandler::handle`] returns
//! the encoded response.
//!
//! [`ResponseError::Expired`]: crate::interaction::ResponseError::Expired
//!
//! # Run it behind a reverse proxy
//!
//! The built-in server is made to sit behind an HTTPS reverse proxy or load
//! balancer, not to face the internet on its own: Discord only calls
//! `https://` URLs, and the server speaks plain HTTP. It also serves at
//! most 256 connections at once and closes any further one at once. A
//! client that opens many connections and sends nothing holds those slots
//! for up to 5 seconds each, and by reopening them can hold them for as
//! long as it likes. Discord's own requests are then refused: interactions
//! fail for their users, and Discord stops sending webhook events to an
//! endpoint that fails to respond too often.
// discord: developers/events/webhook-events.mdx, "Responding to Events"
//! Configure the proxy to limit
//! connections and requests per client address, to time out slow clients,
//! and to keep a few connections to RDA open for reuse, and do not expose
//! RDA's port to anyone but the proxy.
//!
//! RDA closes a connection that answered a signed request after 130
//! seconds without another one. Set the proxy's idle timeout for these
//! connections lower (it is 60 to 120 seconds in common ones): a proxy that
//! reuses a connection at the moment RDA closes it loses the request, and
//! Discord does not send an interaction again. A connection without a
//! signed request closes after 5 seconds.
//!
//! For the health check of a load balancer or a container platform, set
//! `HttpBotBuilder::health_path`.
//!
//! # Dry runs
//!
//! With the environment variable `RDA_MODE` set to `dry-run`
//! (`rda dev --dry-run` sets it), [`HttpBot::serve`] builds its REST client
//! as a [dry run](rda_http::dry_run): requests that would change something
//! on Discord are logged and fail instead. The first answer to an
//! interaction is no REST request, so it still goes out. Without the
//! variable the bot is live.
//!
//! # Limits
//!
//! There is no gateway: no cache, no gateway events and no collectors.
//! Waiting for a click or a modal (`rda::interaction::collect`,
//! `Ctx::modal`) does not exist without the `gateway` feature and fails
//! under an [`HttpBot`] when both are enabled; use routed components and
//! modals instead.
//!
//! Commands are not synced at startup, because a server may start many
//! times a day. Run `rda commands sync` when you deploy: the command-line
//! tool runs the bot with `RDA_EXPORT_COMMANDS` set, and
//! [`HttpBot::serve`] then writes its commands to that file and returns. A
//! bot without a native binary, such as a Cloudflare Worker, gets one for
//! this with `export_commands`. Or register [`HttpBot::commands`] with
//! Discord yourself.

use std::collections::HashMap;
use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};
use rda_http::client::Http;
#[cfg(not(target_arch = "wasm32"))]
use rda_http::dry_run::DryRun;
use rda_model::command::CommandSpec;
use rda_model::id::InteractionId;
use rda_model::json::FromJson;
use rda_model::raw::RawValue;
#[cfg(not(target_arch = "wasm32"))]
use rda_model::secret::Token;
use rda_rt::crypto::{
    DEFAULT_TIMESTAMP_WINDOW, PublicKey, RequestVerifier, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
#[cfg(not(target_arch = "wasm32"))]
use rda_rt::tokio::TokioRuntime;

#[cfg(not(target_arch = "wasm32"))]
use crate::endpoint::Endpoint;
use crate::endpoint::{MAX_BODY, Refusals, Request, Response, SHUTDOWN_ALLOWANCE, path_problem};
#[cfg(not(target_arch = "wasm32"))]
use crate::error::{Error, Result};
use crate::interaction::router::{ErrorHandler, Router};
use crate::interaction::worker::{InteractionWorker, WorkerConfig};
use crate::interaction::{InitialResponse, InteractionCore, Responder};
#[cfg(not(target_arch = "wasm32"))]
use crate::server::Routes;
pub use crate::setup::{BuildError, IntoCommands, IntoComponents, IntoModals};

mod replay;
mod scheduled;
use crate::setup::{Prefix, check_commands, check_prefixes, check_view_prefixes};
use crate::sync::{Either, SystemClock, TaskTracker, first, oneshot};
use rda_model::interaction::InteractionType;
pub use replay::ReplayStore;
#[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
pub(crate) use replay::d1;
pub use scheduled::{CronTriggers, ScheduledCtx};

/// How long after a request arrived its HTTP response may wait for the
/// handler's first answer; after it, the server defers. A little less
/// than Discord's three seconds, which also cover the way back.
pub const RESPONSE_BUDGET: Duration = Duration::from_millis(2800);

// discord: developers/interactions/receiving-and-responding.mdx,
// "Responding to an Interaction": the initial response is due within 3 s.
/// How long after a request arrived the [`ReplayStore`] has to answer.
/// Past it, the request is handled after the local replay check only, as
/// when the store fails: a stalled store must not make every interaction
/// miss Discord's three seconds. It leaves most of [`RESPONSE_BUDGET`] to
/// the handler.
pub const REPLAY_STORE_TIMEOUT: Duration = Duration::from_millis(500);

/// The shortest time an interaction ID is remembered to refuse a replay
/// of its request: twice the default signature window.
const MIN_REPLAY_WINDOW: Duration = Duration::from_secs(30);

/// The widest timestamp window accepted: five minutes. A wider one would
/// keep captured requests valid for longer than any clock is off, and
/// make the in-memory replay record grow with it.
const MAX_TIMESTAMP_WINDOW: Duration = Duration::from_secs(300);

/// How long an interaction ID is remembered to refuse a replay of its
/// request when signatures are accepted within `window` of the local
/// clock: at least twice `window`, because a signed timestamp verifies for
/// `window` before and after it, so a captured request stays valid for
/// `2 * window` in all. Remembering it that long catches every replay the
/// verifier would let through.
fn replay_window(window: Duration) -> Duration {
    MIN_REPLAY_WINDOW.max(window.saturating_mul(2))
}

/// The default path interactions are served on.
pub const DEFAULT_PATH: &str = "/interactions";

/// Builds an [`HttpBot`]; start with [`HttpBot::builder`].
#[must_use]
pub struct HttpBotBuilder {
    key: PublicKey,
    clock: Arc<dyn Clock>,
    router: Router,
    path: String,
    window: Option<Duration>,
    components: Vec<Prefix>,
    modals: Vec<Prefix>,
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    plugins: Vec<crate::plugin::PluginRecord>,
    /// Who registered what, for the checks of `build`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    registered: crate::setup::Registered,
    /// What the plugins registered that never runs without a gateway.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    idle: Vec<&'static str>,
    #[cfg(feature = "i18n")]
    locales: Option<crate::i18n::Locales>,
    config: WorkerConfig,
    metrics_sink: Option<Arc<dyn rda_base::metrics::MetricsSink>>,
    /// The custom ID signing key read by `views_secret_from_env`, or why it
    /// could not be read.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    views_secret: Option<std::result::Result<rda_rt::crypto::SigningKey, String>>,
    /// Whether the owners need no `user_permissions`.
    owners_skip_permissions: bool,
    replay_store: Option<Arc<dyn ReplayStore>>,
    #[cfg(not(target_arch = "wasm32"))]
    health_path: Option<String>,
    #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
    webhook_events: Option<crate::webhook_events::WebhookEvents>,
}

impl fmt::Debug for HttpBotBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpBotBuilder")
            .field("path", &self.path)
            .field("router", &self.router)
            .finish_non_exhaustive()
    }
}

impl HttpBotBuilder {
    /// Registers commands: one `#[command]` / `#[group]` or a tuple of
    /// them, exactly as for [`ClientBuilder::commands`].
    ///
    /// The bot answers the uses of these commands and registers none at
    /// Discord: `rda commands sync` does that, for every server or, with
    /// `--guild`, for one.
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::commands`]: crate::client::ClientBuilder::commands"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::commands`]: crate#feature-flags"
    )]
    pub fn commands(mut self, commands: impl IntoCommands) -> Self {
        self.router = commands.register_into(self.router);
        self
    }

    /// Registers component handlers (`#[component]`), one or a tuple.
    pub fn components(mut self, components: impl IntoComponents) -> Self {
        for component in components.into_components() {
            self.components.push(Prefix {
                text: component.prefix(),
                owner: self.router.owner(),
            });
            self.router = self.router.register_component(component);
        }
        self
    }

    /// Registers modal handlers (`#[modal]`), one or a tuple.
    pub fn modals(mut self, modals: impl IntoModals) -> Self {
        for modal in modals.into_modals() {
            self.modals.push(Prefix {
                text: modal.prefix(),
                owner: self.router.owner(),
            });
            self.router = self.router.register_modal(modal);
        }
        self
    }

    /// Handles the commands that have no handler of their own; see
    /// [`Router::unknown_command`].
    pub fn unknown_command<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = crate::error::Result> + MaybeSend + 'static,
    {
        self.router = self.router.unknown_command(handler);
        self
    }

    /// Suggests values for the options of commands that have no handler of
    /// their own; see [`Router::unknown_autocomplete`].
    pub fn unknown_autocomplete<F, Fut>(mut self, completer: F) -> Self
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + MaybeSend
            + MaybeSync
            + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        self.router = self.router.unknown_autocomplete(completer);
        self
    }

    /// Adds a [`Plugin`](crate::plugin::Plugin), as
    /// [`ClientBuilder::plugin`](crate::client::ClientBuilder::plugin) does:
    /// its commands, components, modals, values, middleware and error
    /// handlers work here too, in its own scope, so one plugin serves both
    /// kinds of bot.
    ///
    /// Its event handlers, tasks, jobs and `on_stopped` handlers need a
    /// running client and never run here; [`build`](Self::build) logs a
    /// warning that names them. A plugin that needs a store finds one given
    /// with [`state`](Self::state).
    ///
    /// Needs the `gateway` feature, which plugins are part of.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::http_mode::HttpBot;
    /// use rda::plugin::Plugin;
    /// use rda::prelude::*;
    ///
    /// /// Answers with pong
    /// #[command]
    /// async fn ping(ctx: Ctx) -> Result {
    ///     ctx.reply("pong").await?;
    ///     Ok(())
    /// }
    ///
    /// struct Basics;
    ///
    /// impl Plugin for Basics {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.commands(ping);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// let bot = HttpBot::builder(key).plugin(Basics);
    /// # let _ = bot;
    /// # }
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn plugin(mut self, plugin: impl crate::plugin::Plugin) -> Self {
        let parts = crate::client::HttpParts {
            router: std::mem::replace(&mut self.router, Router::new(Arc::clone(&self.clock))),
            plugins: self.plugins,
            registered: self.registered,
            components: self.components,
            modals: self.modals,
            idle: self.idle,
        };
        let parts = crate::client::ClientBuilder::plugin_for_http(parts, &self.clock, plugin);
        self.router = parts.router;
        self.plugins = parts.plugins;
        self.registered = parts.registered;
        self.components = parts.components;
        self.modals = parts.modals;
        self.idle = parts.idle;
        self
    }

    /// Sets the owners of `owners_only` commands, who may use them, and
    /// whom `owners_exempt` cooldowns leave out.
    ///
    /// A gateway bot reads its owners from the application when it starts.
    /// An HTTP bot makes no request before the first interaction, so it has
    /// to be told: without this, `owners_only` commands refuse everyone,
    /// and [`build`](Self::build) logs a warning naming them.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::http_mode::HttpBot;
    /// use rda::prelude::*;
    ///
    /// /// Reloads the settings
    /// #[command(owners_only)]
    /// async fn reload(ctx: Ctx) -> Result {
    ///     ctx.reply("Reloaded.").await?;
    ///     Ok(())
    /// }
    ///
    /// # fn run(key: rda::crypto::PublicKey) -> Result<(), rda::client::BuildError> {
    /// const ME: UserId = UserId::new(80351110224678912).unwrap();
    /// let bot = HttpBot::builder(key).commands(reload).owners([ME]).build()?;
    /// # let _ = bot;
    /// # Ok(()) }
    /// ```
    pub fn owners(self, users: impl IntoIterator<Item = rda_model::id::UserId>) -> Self {
        self.state(crate::interaction::command::Owners::new(users))
    }

    /// Lets the [`owners`](Self::owners) use commands without the
    /// permissions these ask of their users (`user_permissions`). Off by
    /// default, and a no-op without a list of owners.
    ///
    /// Think twice before turning it on: such a command does what it does
    /// with the bot's permissions, so an owner can ban or purge through the
    /// bot in every server it is in. Each use that passes this way is logged
    /// at info level. What the bot itself needs, required SKUs, `check`
    /// functions and what Discord enforces before the bot hears of a use
    /// still count.
    pub fn owners_skip_permissions(mut self, skip: bool) -> Self {
        self.owners_skip_permissions = skip;
        self
    }

    /// Uses `locales` for translations (see [`i18n`](mod@crate::i18n)):
    /// [`build`](Self::build) fills in the names, descriptions and choice
    /// names of the [`commands`](HttpBot::commands), and handlers translate
    /// messages with [`Ctx::t`](crate::interaction::ctx::Ctx::t). Its texts
    /// win over those of plugins.
    #[cfg(feature = "i18n")]
    pub fn locales(mut self, locales: crate::i18n::Locales) -> Self {
        self.locales = Some(locales);
        self
    }

    /// Provides a shared value to every handler, for a `State<T>`
    /// parameter; see [`Router::state`].
    pub fn state<T: MaybeSend + MaybeSync + 'static>(mut self, value: T) -> Self {
        self.router = self.router.state(value);
        self
    }

    /// Gives the bot a durable [`Store`](crate::store::Store), for what
    /// keeps state in it (cooldowns with `shared`, and with the `gateway`
    /// feature also flows and the jobs that commands enqueue), and as a
    /// `State<Store>` parameter; like `ClientBuilder::store`.
    ///
    /// The check for requests sent twice has a store of its own, see
    /// [`replay_store`](Self::replay_store).
    ///
    /// ```
    /// use rda::http_mode::HttpBot;
    /// use rda::prelude::*;
    ///
    /// # fn setup(key: rda::crypto::PublicKey, store: Store) {
    /// let bot = HttpBot::builder(key).store(store);
    /// # }
    /// ```
    pub fn store(self, store: crate::store::Store) -> Self {
        self.state(store)
    }

    /// Signs the custom IDs of persistent Views and flows with `signer` and
    /// checks their clicks against it; like
    /// [`ClientBuilder::custom_id_signer`](crate::client::ClientBuilder::custom_id_signer).
    /// A bot with persistent Views or flows (from a [`plugin`](Self::plugin)
    /// or the [`router`](Self::router)) needs one, and every process that
    /// serves it needs the same key.
    ///
    /// Needs the `gateway` feature, which persistent Views and flows are
    /// part of.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn custom_id_signer(self, signer: rda_rt::crypto::CustomIdSigner) -> Self {
        self.state(signer)
    }

    /// Signs the custom IDs of persistent Views and flows with a key read
    /// from the environment variable `variable` or the file named by
    /// `{variable}_FILE`, the one-line form of
    /// [`custom_id_signer`](Self::custom_id_signer). The rules are those of
    /// [`ClientBuilder::views_secret_from_env`](crate::client::ClientBuilder::views_secret_from_env):
    /// at least 32 random bytes that stay the same, and a missing or bad
    /// secret makes [`build`](Self::build) fail.
    ///
    /// Needs the `gateway` feature, which persistent Views and flows are
    /// part of.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn views_secret_from_env(mut self, variable: &str) -> Self {
        let lookup = |name: &str| std::env::var(name).ok();
        self.views_secret = Some(crate::client::views_key_from(variable, lookup));
        self
    }

    /// Adds a middleware: code that runs around every command, component
    /// click, form or outgoing reply, depending on its point; like
    /// `ClientBuilder::middleware`. See the
    /// [`middleware`](crate::middleware) module. One for events never runs,
    /// as no events arrive over HTTP.
    pub fn middleware<I: crate::middleware::Invocation>(
        mut self,
        middleware: impl crate::middleware::Middleware<I>,
    ) -> Self {
        self.router = self.router.middleware(middleware);
        self
    }

    /// Gives the resolver chain an external store, such as the cache
    /// projection a gateway proxy writes to Redis; see
    /// [`Router::external_store`]. HTTP mode has no gateway cache, so
    /// `ctx.resolve()` asks this store first and then Discord; without a
    /// store it always asks Discord.
    #[cfg(feature = "cache")]
    pub fn external_store(mut self, store: impl rda_cache::ExternalStore) -> Self {
        self.router = self.router.external_store(store);
        self
    }

    /// Replaces the memo in which the resolver chain keeps guilds,
    /// channels and threads it fetched over REST; see
    /// [`Router::resolver_memo`]. HTTP mode receives no gateway events,
    /// so a remembered value is only forgotten when its time is up (10
    /// seconds by default).
    #[cfg(feature = "cache")]
    pub fn resolver_memo(mut self, memo: crate::resolve::RestMemo) -> Self {
        self.router = self.router.resolver_memo(memo);
        self
    }

    /// Sets the global error handler, replacing an earlier one; see
    /// [`Router::on_error`].
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.router = self.router.on_error(handler);
        self
    }

    /// Changes the router directly, for what the builder has no method
    /// for: scopes, plain route handlers.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::http_mode::HttpBot;
    /// use rda::interaction::IncomingInteraction;
    ///
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// let bot = HttpBot::builder(key).router(|router| {
    ///     router.command("hello", |interaction: IncomingInteraction| async move {
    ///         interaction.responder.reply("Hello!".into()).await?;
    ///         Ok(())
    ///     })
    /// });
    /// # }
    /// ```
    pub fn router(mut self, change: impl FnOnce(Router) -> Router) -> Self {
        let router = std::mem::replace(&mut self.router, Router::new(Arc::clone(&self.clock)));
        self.router = change(router);
        self
    }

    /// Sets the path interactions are served on: the path of the
    /// Interactions Endpoint URL. Default [`DEFAULT_PATH`]. Requests to
    /// other paths get `404`.
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    /// Sets how far the signed timestamp may be from the local clock, in
    /// either direction. Default 15 seconds.
    ///
    /// A wider window tolerates a badly synchronised clock but keeps a
    /// captured request valid for longer. Replays stay refused either way:
    /// the bot remembers every interaction ID for twice the window (at
    /// least 30 seconds), so the remembered IDs grow with the window. A
    /// window over five minutes is cut to five minutes.
    pub fn timestamp_window(mut self, window: Duration) -> Self {
        self.window = Some(window.min(MAX_TIMESTAMP_WINDOW));
        self
    }

    /// Also records every interaction ID in `store`, so a replayed request
    /// is refused by every replica of the bot (servers behind a load
    /// balancer, Cloudflare Worker isolates), not only by the process
    /// that received the original; see [`ReplayStore`].
    ///
    /// Without it, replays are refused per process (per request on
    /// Workers, where the bot is built for each one), and Discord's
    /// signature window alone limits a replay sent elsewhere.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::http_mode::HttpBot;
    ///
    /// # async fn setup(key: rda::crypto::PublicKey) -> Result<(), rda_store::StoreError> {
    /// # #[cfg(feature = "redis")] {
    /// let store = rda::store::Store::redis("redis://cache.internal").await?;
    /// let bot = HttpBot::builder(key).replay_store(store);
    /// # let _ = bot;
    /// # }
    /// # Ok(()) }
    /// ```
    pub fn replay_store(mut self, store: impl ReplayStore) -> Self {
        self.replay_store = Some(Arc::new(store));
        self
    }

    /// Whether interactions without an answer are deferred 2.5 seconds
    /// after they arrived. Default on; a command's own `defer` setting
    /// overrides it. With it off, the server still defers at
    /// [`RESPONSE_BUDGET`] so Discord gets an answer in time.
    pub fn auto_defer(mut self, on: bool) -> Self {
        self.config.auto_defer = on;
        self
    }

    /// How long a handler may run. Default 14 minutes, a little less than
    /// the interaction token's fifteen.
    pub fn handler_timeout(mut self, timeout: Duration) -> Self {
        self.config.timeout = timeout;
        self
    }

    /// The most handlers of commands, buttons, menus and forms that run at
    /// once: 128 by default
    /// ([`DEFAULT_MAX_CONCURRENT_INTERACTIONS`](crate::interaction::DEFAULT_MAX_CONCURRENT_INTERACTIONS)).
    /// More wait for a place, and the log warns when they wait longer than a
    /// second.
    pub fn max_concurrent_interactions(mut self, limit: std::num::NonZeroUsize) -> Self {
        self.config.max_concurrent = limit;
        self
    }

    /// Reports the bot's metrics (its handlers, interactions and REST calls)
    /// to `sink`. Unlike a gateway client, an HTTP bot has no `/metrics`
    /// page: give it a [`Registry`](rda_base::metrics::Registry) and serve
    /// what that renders, or an adapter to another metrics system.
    ///
    /// Without a sink, a bot that starts after `rda::telemetry::init_with`
    /// with OTLP export (feature `otel-033`) sends its metrics there. A REST
    /// client of your own that was built with a sink keeps that one, and
    /// everything is reported to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rda::http_mode::HttpBot;
    /// use rda::metrics::Registry;
    ///
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// let registry = Arc::new(Registry::new());
    /// let bot = HttpBot::builder(key).metrics_sink(Arc::clone(&registry));
    /// // Answer `GET /metrics` of a private port with this text:
    /// let text = registry.render();
    /// # let _ = (bot, text);
    /// # }
    /// ```
    pub fn metrics_sink(mut self, sink: impl rda_base::metrics::MetricsSink) -> Self {
        self.metrics_sink = Some(Arc::new(sink));
        self
    }

    /// Times requests, deadlines and the signature window by `clock`
    /// instead of the system clock; for tests.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.router = self.router.with_clock(Arc::clone(&clock));
        self.clock = clock;
        self
    }

    /// Answers `GET` (and `HEAD`) requests to `path`, such as `/healthz`,
    /// with `200`, for a load balancer or a container platform that asks
    /// whether the server is there. Default: none, and every `GET` is
    /// refused.
    ///
    /// The answer says that the server accepts requests, nothing about
    /// Discord. It is given without a signature, so let only the checker
    /// reach the path. It may be the same as the
    /// [interactions path](Self::path), whose requests are
    /// `POST`.
    ///
    /// Native targets only, and only for the built-in server
    /// ([`HttpBot::serve`]).
    ///
    /// # Examples
    ///
    /// ```
    /// # fn setup(key: rda::crypto::PublicKey) {
    /// use rda::http_mode::HttpBot;
    ///
    /// let bot = HttpBot::builder(key).health_path("/healthz").build();
    /// # let _ = bot;
    /// # }
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn health_path(mut self, path: impl Into<String>) -> Self {
        self.health_path = Some(path.into());
        self
    }

    /// Serves Discord's webhook events on the same port, at the path set
    /// with [`WebhookEvents::path`](crate::webhook_events::WebhookEvents::path).
    #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
    pub fn webhook_events(mut self, events: crate::webhook_events::WebhookEvents) -> Self {
        self.webhook_events = Some(events);
        self
    }

    /// Checks the setup and builds the bot.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] listing every problem: a command definition Discord
    /// would reject, two commands of the same kind with the same name, more
    /// commands than Discord allows, overlapping component or modal
    /// templates, a component or modal prefix starting with `v:` (kept for
    /// the in-memory [Views](crate::interaction::view)), a path (for
    /// interactions, webhook events or health checks) that does not start
    /// with `/`, webhook events on the interactions path, or persistent
    /// Views or flows without the signing key (and, for flows, the store)
    /// they need.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(unused_mut)
    )]
    pub fn build(mut self) -> std::result::Result<HttpBot, BuildError> {
        let mut problems = Vec::new();
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        {
            self.router.apply_extensions(&mut problems);
            problems.append(&mut self.registered.problems);
            self.registered.log_notes();
        }
        #[cfg(feature = "i18n")]
        {
            if let Some(locales) = self.locales.take() {
                self.router = self.router.state(locales);
            }
            let own = self.router.states().get::<crate::i18n::Locales>().ok();
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            let own = {
                // The bot's own texts win over those of its plugins.
                let mut sets = std::mem::take(&mut self.registered.locales);
                match own {
                    own if sets.is_empty() => own,
                    own => {
                        sets.splice(0..0, own.map(|own| own.0));
                        if let Some(locales) = crate::i18n::Locales::joined(sets) {
                            self.router = self.router.state(locales);
                        }
                        self.router.states().get::<crate::i18n::Locales>().ok()
                    }
                }
            };
            if let Some(locales) = own {
                self.router.map_specs(|spec| locales.localize(spec));
            }
        }
        check_commands(&self.router, &mut problems);
        check_prefixes("component", &self.components, &mut problems);
        check_prefixes("modal", &self.modals, &mut problems);
        check_view_prefixes(&self.router, &mut problems);
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        {
            let given = crate::plugin::Given {
                states: self.router.states(),
                #[cfg(feature = "cache")]
                cache: None,
            };
            crate::plugin::check(&self.plugins, &given, &mut problems);
            self.router = crate::plugin::provide_toggles(self.router);
            let secret = self.views_secret.take();
            match crate::client::views_signer(secret, &self.router, &self.clock) {
                Ok(None) => {}
                Ok(Some(signer)) => self.router = self.router.state(signer),
                Err(problem) => problems.push(problem),
            }
            crate::interaction::persistent::check(&self.router, &self.components, &mut problems);
            #[cfg(feature = "flows")]
            crate::flow::check(&self.router.states(), &self.components, &mut problems);
            if !self.idle.is_empty() {
                tracing::warn!(
                    "plugins of this bot have {}, which never run without a gateway",
                    self.idle.join(", ")
                );
            }
            let states = self.router.states();
            if let Ok(jobs) = states.get::<crate::jobs::Jobs>()
                && !jobs.is_bound()
            {
                match states.get::<crate::store::Store>() {
                    Ok(store) => {
                        let bound = crate::jobs::Jobs::clone(&jobs)
                            .bind(crate::store::Store::clone(&store));
                        self.router = self.router.state(bound);
                    }
                    Err(_) => tracing::warn!(
                        "plugins of this bot have jobs, but it has no store: jobs that its \
                         commands enqueue are lost; add the store of the process that runs the \
                         jobs with `state(store)`"
                    ),
                }
            }
        }
        problems.extend(path_problem("the interactions path", &self.path));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = &self.health_path {
            problems.extend(path_problem("the health path", path));
        }
        #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
        if let Some(events) = &self.webhook_events {
            problems.extend(events.path_problems());
        }
        #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
        if let Some(events) = &self.webhook_events
            && events.configured_path() == self.path
        {
            problems.push(format!(
                "webhook events and interactions are both served on `{}`; give the webhook \
                 events another path with `WebhookEvents::path`",
                self.path
            ));
        }
        if !problems.is_empty() {
            return Err(BuildError::new(problems));
        }
        for warning in self.router.missing_states() {
            tracing::warn!("{warning}");
        }
        if self.owners_skip_permissions
            && let Ok(owners) = self
                .router
                .states()
                .get::<crate::interaction::command::Owners>()
        {
            owners.set_skip_permissions(true);
        }
        if let Some(warning) = missing_owners(&self.router) {
            tracing::warn!("{warning}");
        }
        Ok(HttpBot {
            specs: self.router.specs().to_vec(),
            key: self.key,
            clock: self.clock,
            router: Arc::new(self.router),
            path: self.path,
            window: self.window,
            config: self.config,
            metrics_sink: self.metrics_sink,
            replay_store: self.replay_store,
            #[cfg(not(target_arch = "wasm32"))]
            health_path: self.health_path,
            #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
            webhook_events: self.webhook_events,
        })
    }
}

/// Says which commands nobody can use because the bot was not told who its
/// owners are.
fn missing_owners(router: &Router) -> Option<String> {
    let states = router.states();
    if states.get::<crate::interaction::command::Owners>().is_ok() {
        return None;
    }
    let refused: Vec<String> = crate::interaction::commands::commands_of(&states, None)
        .into_iter()
        .filter(|command| command.owners_only && !command.prefix_only)
        .map(|command| format!("`{}`", command.name))
        .collect();
    (!refused.is_empty()).then(|| {
        format!(
            "only the bot's owners may use {}, but the bot does not know them, so everyone is \
             refused; name them with `HttpBotBuilder::owners`",
            refused.join(", ")
        )
    })
}

/// Writes `commands` for the `rda` command-line tool, for a bot that is no
/// native program, such as a Cloudflare Worker.
///
/// `rda commands sync`, `diff` and `check` build and run the project's
/// binary to learn its commands. Call this in the `main` of a small one, with
/// the commands the bot registers (a bot with translations uses
/// `export_commands_with`). It writes them to the file named by the
/// environment variable `RDA_EXPORT_COMMANDS`, which the tool sets, or prints
/// them when that is not set. It needs neither the public key nor the token.
///
/// Native targets only.
///
/// # Errors
///
/// A [`BuildError`] for commands Discord would reject, and an internal
/// [`Error`] when the file cannot be written.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
/// use rda::http_mode::IntoCommands;
///
/// /// Checks that the bot is online
/// #[command]
/// async fn ping(ctx: Ctx) -> Result {
///     ctx.reply("Pong!").await?;
///     Ok(())
/// }
///
/// /// Used here and by the bot itself.
/// fn commands() -> impl IntoCommands {
///     ping
/// }
///
/// fn main() -> Result {
///     rda::http_mode::export_commands(commands())
/// }
/// ```
#[cfg(not(target_arch = "wasm32"))]
pub fn export_commands(commands: impl IntoCommands) -> Result {
    export(&commands.register_into(Router::new(Arc::new(SystemClock::new()))))
}

/// [`export_commands`] with the names, descriptions and choices that
/// `locales` has for the commands: for a bot with
/// [`HttpBotBuilder::locales`]. Without them, `rda commands sync` registers
/// the commands in their default language only, and takes away translations
/// registered before.
///
/// Native targets only.
///
/// # Errors
///
/// As for [`export_commands`].
///
/// # Examples
///
/// ```
/// use rda::http_mode::IntoCommands;
/// use rda::i18n::Locales;
/// use rda::prelude::*;
///
/// /// Checks that the bot is online
/// #[command]
/// async fn ping(ctx: Ctx) -> Result {
///     ctx.reply("Pong!").await?;
///     Ok(())
/// }
///
/// // Both are used here and by the bot itself.
/// fn commands() -> impl IntoCommands {
///     ping
/// }
///
/// fn locales() -> Result<Locales> {
///     Ok(Locales::new("en-US")?.add("de", "cmd-ping-description = Zeigt, ob der Bot da ist")?)
/// }
///
/// fn main() -> Result {
///     rda::http_mode::export_commands_with(commands(), &locales()?)
/// }
/// ```
#[cfg(all(feature = "i18n", not(target_arch = "wasm32")))]
pub fn export_commands_with(commands: impl IntoCommands, locales: &crate::i18n::Locales) -> Result {
    let mut router = commands.register_into(Router::new(Arc::new(SystemClock::new())));
    router.map_specs(|spec| locales.localize(spec));
    export(&router)
}

/// Checks the commands of `router` and writes them for the tool.
#[cfg(not(target_arch = "wasm32"))]
fn export(router: &Router) -> Result {
    let mut problems = Vec::new();
    check_commands(router, &mut problems);
    if !problems.is_empty() {
        return Err(BuildError::new(problems).into());
    }
    let manifest = || {
        crate::manifest::manifest(
            router.specs(),
            &std::collections::BTreeMap::new(),
            router.bot_permissions(),
        )
    };
    crate::manifest::export_if_requested(manifest).unwrap_or_else(|| {
        std::io::stdout()
            .write_all(manifest().as_bytes())
            .map_err(|error| Error::internal(format!("cannot print the commands: {error}")))
    })
}

/// A server for interactions received over HTTP. See the
/// [module docs](self).
pub struct HttpBot {
    key: PublicKey,
    clock: Arc<dyn Clock>,
    router: Arc<Router>,
    specs: Vec<CommandSpec>,
    path: String,
    window: Option<Duration>,
    config: WorkerConfig,
    metrics_sink: Option<Arc<dyn rda_base::metrics::MetricsSink>>,
    replay_store: Option<Arc<dyn ReplayStore>>,
    #[cfg(not(target_arch = "wasm32"))]
    health_path: Option<String>,
    #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
    webhook_events: Option<crate::webhook_events::WebhookEvents>,
}

impl fmt::Debug for HttpBot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpBot")
            .field("path", &self.path)
            .field("commands", &self.specs.len())
            .finish_non_exhaustive()
    }
}

impl HttpBot {
    /// A builder for a bot whose requests are signed with `key`, the app's
    /// public key from the Developer Portal's *General Information* page.
    pub fn builder(key: PublicKey) -> HttpBotBuilder {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        HttpBotBuilder {
            key,
            router: Router::new(Arc::clone(&clock)),
            clock,
            path: DEFAULT_PATH.to_owned(),
            window: None,
            components: Vec::new(),
            modals: Vec::new(),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            plugins: Vec::new(),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            registered: crate::setup::Registered::default(),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            idle: Vec::new(),
            #[cfg(feature = "i18n")]
            locales: None,
            config: WorkerConfig::default(),
            metrics_sink: None,
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            views_secret: None,
            owners_skip_permissions: false,
            replay_store: None,
            #[cfg(not(target_arch = "wasm32"))]
            health_path: None,
            #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
            webhook_events: None,
        }
    }

    /// The definitions of the registered commands, to register them with
    /// Discord (HTTP mode does not sync commands at startup).
    pub fn commands(&self) -> &[CommandSpec] {
        &self.specs
    }

    /// Reports what `http` and the handlers do to the bot's metrics sink.
    fn attach_metrics(&self, http: &Http) {
        let sink = self.metrics_sink.clone();
        if let Some(sink) = sink.or_else(crate::observe::telemetry_sink) {
            http.attach_metrics(sink);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn manifest(&self) -> String {
        crate::manifest::manifest(
            &self.specs,
            &std::collections::BTreeMap::new(),
            self.router.bot_permissions(),
        )
    }

    /// The clock the bot times requests by.
    #[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// Serves interactions on `address` until `shutdown` resolves. Every
    /// answer after the first one is sent with a REST client built for
    /// `token`, the app's bot token.
    ///
    /// With the environment variable `RDA_EXPORT_COMMANDS` set to a file, it
    /// writes the bot's commands there for `rda commands` and returns
    /// without listening. With `RDA_MODE` set to `dry-run` the REST client
    /// is a [dry run](self#dry-runs). Under `rda dev`, which sets
    /// `RDA_STOP_ON_STDIN_EOF`, it also stops when the tool restarts it.
    ///
    /// On shutdown the server stops accepting connections and closes the
    /// idle ones; requests already being received or answered still get
    /// their answer (for up to five seconds), and then the running
    /// handlers get up to ten seconds to finish.
    ///
    /// Native targets only; on wasm32 use
    /// [`into_handler`](Self::into_handler).
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when `address` cannot be bound, the REST
    /// client cannot be built, or `RDA_MODE` is neither `live` nor
    /// `dry-run`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn serve(
        self,
        token: Token,
        address: impl Into<SocketAddr>,
        shutdown: impl Future<Output = ()>,
    ) -> Result {
        if let Some(result) = crate::manifest::export_if_requested(|| self.manifest()) {
            return result;
        }
        let dry_run = crate::run_mode::dry_run_from_env().map_err(Error::internal)?;
        let address = address.into();
        let listener = std::net::TcpListener::bind(address).map_err(|error| {
            Error::internal(format!(
                "the interactions server could not listen on {address}: {error}; choose a \
                 free port or another address"
            ))
        })?;
        let runtime = TokioRuntime::new(TaskTracker::new());
        let mut http = Http::builder(token);
        if dry_run == Some(true) {
            http = http.dry_run(DryRun::new());
        }
        let (http, _limiter) = http
            .build(&runtime, Arc::clone(&self.clock))
            .map_err(|error| Error::from(error).context("building the HTTP client"))?;
        self.serve_listener(http, listener, shutdown).await
    }

    /// [`serve`](Self::serve) on a listener bound already (for example to
    /// port 0, to let the system choose one), with a REST client you
    /// built: for a REST proxy, a custom transport or other
    /// [`HttpBuilder`](rda_http::client::HttpBuilder) settings. `http`
    /// sends every answer after the first one; its rate limiter task keeps
    /// running on your runtime until every clone of it is dropped.
    ///
    /// Native targets only; on wasm32 use
    /// [`into_handler`](Self::into_handler).
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the listener cannot be used, or when
    /// `RDA_MODE` is set and disagrees with `http`: build the client with
    /// [`HttpBuilder::dry_run`](rda_http::client::HttpBuilder::dry_run)
    /// exactly when it is `dry-run`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn serve_listener(
        self,
        http: Http,
        listener: std::net::TcpListener,
        shutdown: impl Future<Output = ()>,
    ) -> Result {
        if let Some(result) = crate::manifest::export_if_requested(|| self.manifest()) {
            return result;
        }
        let dry_run = crate::run_mode::dry_run_from_env().map_err(Error::internal)?;
        if dry_run.is_some_and(|dry_run| dry_run != http.dry_run().is_some()) {
            return Err(Error::internal(
                "the bot's REST client and `RDA_MODE` disagree on the dry run: build the client \
                 with `HttpBuilder::dry_run` exactly when `RDA_MODE` is `dry-run`",
            ));
        }
        if http.dry_run().is_some() {
            tracing::warn!(
                "DRY RUN: REST calls that change anything on Discord are logged and not sent; \
                 the first answers to interactions are still sent"
            );
        }
        self.attach_metrics(&http);
        let tracker = TaskTracker::new();
        #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
        if let Some(events) = &self.webhook_events {
            events.provide_http(&http);
        }
        let endpoint = Arc::new(
            Interactions::new(
                self.key,
                self.window,
                http,
                self.router,
                Arc::clone(&self.clock),
                tracker.clone(),
                self.config,
            )
            .replay_store(self.replay_store),
        );
        #[cfg_attr(
            not(all(feature = "webhook-events", not(target_arch = "wasm32"))),
            allow(unused_mut)
        )]
        let mut routes = Routes {
            endpoints: vec![(self.path, endpoint)],
            health: self.health_path.into_iter().collect(),
        };
        #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
        if let Some(events) = self.webhook_events {
            events
                .clock(Arc::clone(&self.clock))
                .add_to(&mut routes, tracker.clone());
        }
        crate::server::serve_until(listener, routes, self.clock, tracker, shutdown)
            .await
            .map_err(|error| Error::internal(format!("serving interactions failed: {error}")))
    }
}

impl HttpBot {
    /// Turns the bot into an [`InteractionHandler`] that answers requests
    /// from an HTTP server of your choice instead of the built-in one: an
    /// existing web framework, a serverless platform's request handler or
    /// a test. `http` sends every answer after the first one, as with
    /// [`serve_listener`](Self::serve_listener).
    ///
    /// The handler runs the whole interaction pipeline: method and size
    /// checks, the signature and its time window, `PING`, refusing
    /// replays, routing, and the initial response in the HTTP body. The
    /// [path](HttpBotBuilder::path) is not checked; route only the
    /// interactions path to it. Webhook events set with
    /// [`HttpBotBuilder::webhook_events`] are served by
    /// [`serve`](Self::serve) only, not by the handler; in your own server,
    /// answer them with a handler of their own
    /// (`WebhookEvents::into_handler`).
    ///
    /// `RDA_MODE` is not applied: `http` is used as you built it. When the
    /// variable asks for a dry run and `http` is none, a warning is logged.
    ///
    /// Handlers keep running in the background after their first answer;
    /// call [`InteractionHandler::shutdown`] before the process exits to
    /// let them finish.
    ///
    #[cfg_attr(
        not(all(feature = "webhook-events", not(target_arch = "wasm32"))),
        doc = "[`HttpBotBuilder::webhook_events`]: crate#feature-flags"
    )]
    #[must_use]
    pub fn into_handler(self, http: Http) -> InteractionHandler {
        #[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
        if self.webhook_events.is_some() {
            tracing::warn!(
                "the interaction handler ignores the bot's webhook events; answer them with \
                 `WebhookEvents::into_handler`"
            );
        }
        if crate::run_mode::dry_run_from_env() == Ok(Some(true)) && http.dry_run().is_none() {
            tracing::warn!(
                "RDA_MODE is `dry-run`, but the bot's REST client is live; build it with \
                 `HttpBuilder::dry_run`"
            );
        }
        self.attach_metrics(&http);
        let tracker = TaskTracker::new();
        let endpoint = Interactions::new(
            self.key,
            self.window,
            http,
            self.router,
            Arc::clone(&self.clock),
            tracker.clone(),
            self.config,
        )
        .replay_store(self.replay_store);
        InteractionHandler {
            endpoint: Arc::new(endpoint),
            clock: self.clock,
            tracker,
        }
    }
}

/// One request to the interactions endpoint, as received by any HTTP
/// server; answered by [`InteractionHandler::handle`].
///
/// Give it the method, every header (or at least
/// [`SIGNATURE_HEADER`] and [`TIMESTAMP_HEADER`]) and the body exactly as
/// received: the signature covers the raw bytes, so a body parsed and
/// serialized again no longer verifies.
///
/// Its debug output has the names of the headers and the length of the body,
/// not their contents: the body has the interaction's token.
#[derive(Clone)]
pub struct InteractionRequest {
    method: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    received_at: Mono,
}

impl fmt::Debug for InteractionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers: Vec<_> = self.headers.iter().map(|(name, _)| name).collect();
        f.debug_struct("InteractionRequest")
            .field("method", &self.method)
            .field("headers", &headers)
            .field("body_bytes", &self.body.len())
            .field("received_at", &self.received_at)
            .finish()
    }
}

impl InteractionRequest {
    /// A request with `method` and `body`, received at `received_at` on
    /// the bot's clock (normally [`InteractionHandler::now`] as the
    /// request arrives; the response budget and the automatic defer count
    /// from it).
    pub fn new(method: impl Into<String>, body: impl Into<Vec<u8>>, received_at: Mono) -> Self {
        Self {
            method: method.into(),
            headers: Vec::new(),
            body: body.into(),
            received_at,
        }
    }

    /// Adds a header. Names are compared without regard to case; the first
    /// of several headers with the same name counts.
    #[must_use]
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
        self
    }
}

/// The answer to an [`InteractionRequest`]: write its status, content type
/// and body back to the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionResponse {
    status: u16,
    content_type: Option<&'static str>,
    body: Vec<u8>,
}

impl InteractionResponse {
    /// The HTTP status code: `200` for answers, `401` for a bad signature
    /// or timestamp, `400`, `405`, `413` or `503` for the other refusals.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The body's `Content-Type`, when there is a body:
    /// `application/json`, `multipart/form-data; boundary=..` for answers
    /// with files, or plain text for refusals.
    #[must_use]
    pub fn content_type(&self) -> Option<&'static str> {
        self.content_type
    }

    /// The body; empty for a replayed request.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body, taken out.
    #[must_use]
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    /// The response of the built-in endpoint, handed to a server that
    /// cannot report whether it wrote it: it counts as delivered now.
    fn from_server(mut response: Response) -> Self {
        response.delivered();
        Self {
            status: response.status_code(),
            content_type: response.content_type,
            body: response.body,
        }
    }
}

/// An [`HttpBot`] that answers requests handed to it by any HTTP server;
/// made by [`HttpBot::into_handler`].
///
/// It is cheap to clone: clones share the bot.
///
/// # Examples
///
/// ```no_run
/// use rda::http_mode::{InteractionHandler, InteractionRequest};
///
/// # async fn run(handler: InteractionHandler, body: Vec<u8>,
/// #              signature: String, timestamp: String) {
/// // In the HTTP server's request handler:
/// let request = InteractionRequest::new("POST", body, handler.now())
///     .header("X-Signature-Ed25519", signature)
///     .header("X-Signature-Timestamp", timestamp);
/// let response = handler.handle(request).await;
/// // ...write response.status(), response.content_type() and
/// // response.body() back to the client.
/// # let _ = response;
/// # }
/// ```
#[derive(Clone)]
pub struct InteractionHandler {
    endpoint: Arc<Interactions>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
}

impl fmt::Debug for InteractionHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractionHandler")
            .field("running", &self.tracker.len())
            .finish_non_exhaustive()
    }
}

impl InteractionHandler {
    /// Answers one request. The future resolves with the initial response
    /// at the latest [`RESPONSE_BUDGET`] after the request was received;
    /// a handler still running then continues in the background.
    ///
    /// The handler's first answer counts as delivered when this future
    /// resolves with it: whether your server then writes it is not known
    /// here. (The built-in server, [`HttpBot::serve`], waits until it has
    /// written the response.)
    pub fn handle(
        &self,
        request: InteractionRequest,
    ) -> impl Future<Output = InteractionResponse> + MaybeSend + 'static {
        self.answer(request, self.endpoint.worker.clone())
    }

    /// Answers one request like [`handle`](Self::handle), with its handler
    /// in `tracker`: a child of [`tracker`](Self::tracker) that can be
    /// stopped without stopping the other requests' handlers.
    #[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
    pub(crate) fn handle_in(
        &self,
        request: InteractionRequest,
        tracker: TaskTracker,
    ) -> impl Future<Output = InteractionResponse> + MaybeSend + 'static {
        self.answer(request, self.endpoint.worker.in_tracker(tracker))
    }

    fn answer(
        &self,
        request: InteractionRequest,
        worker: InteractionWorker,
    ) -> impl Future<Output = InteractionResponse> + MaybeSend + 'static {
        let response = if !request.method.eq_ignore_ascii_case("POST") {
            Err(Response::text("405 Method Not Allowed", "use POST"))
        } else if request.body.len() > MAX_BODY {
            Err(Response::text(
                "413 Content Too Large",
                "the body is too large",
            ))
        } else {
            let request = Request {
                headers: request.headers,
                body: request.body,
                received_at: request.received_at,
            };
            Ok(self.endpoint.receive(request, worker))
        };
        async move {
            let response = match response {
                Ok(pending) => pending.await,
                Err(refused) => refused,
            };
            InteractionResponse::from_server(response)
        }
    }

    /// The number of handlers still running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.tracker.len()
    }

    /// The current time on the bot's clock: the receive time to give an
    /// [`InteractionRequest`] that arrives now.
    #[must_use]
    pub fn now(&self) -> Mono {
        self.clock.mono()
    }

    /// The bot's clock.
    #[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// The tracker the handlers run in.
    #[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
    pub(crate) fn tracker(&self) -> &TaskTracker {
        &self.tracker
    }

    /// Waits up to ten seconds for the running handlers to finish, like the
    /// built-in server does when it shuts down; call it before the process
    /// exits. An interaction still waiting for a free handler slot is told
    /// that it failed. Requests handled afterwards are still
    /// verified, but their handlers do not run.
    pub async fn shutdown(&self) {
        if self
            .tracker
            .shutdown(&*self.clock, SHUTDOWN_ALLOWANCE)
            .await
            .is_err()
        {
            tracing::warn!(
                "interaction handlers were still running {:?} after the shutdown began",
                SHUTDOWN_ALLOWANCE
            );
        }
    }
}

/// The endpoint that receives interactions.
struct Interactions {
    verifier: RequestVerifier,
    refusals: Refusals,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
    /// Interaction IDs of the replay window.
    seen: Mutex<Seen>,
    /// How long IDs are remembered.
    replay_window: Duration,
    /// The store shared with the other replicas, if any.
    replay_store: Option<Arc<dyn ReplayStore>>,
}

/// The interaction IDs received within the replay window, with their
/// expiry.
struct Seen {
    window: Duration,
    expiry: HashMap<InteractionId, Mono>,
}

impl Seen {
    fn new(window: Duration) -> Self {
        Self {
            window,
            expiry: HashMap::new(),
        }
    }

    /// Whether `id` was not seen within the window before `now`; records
    /// it.
    fn first_time(&mut self, id: InteractionId, now: Mono) -> bool {
        // Pruned when the map has grown: cheap, and bounded by the
        // interactions of one window.
        if self.expiry.len() >= 1024 && self.expiry.len().is_power_of_two() {
            self.expiry.retain(|_, expiry| *expiry > now);
        }
        match self.expiry.get(&id) {
            Some(expiry) if *expiry > now => false,
            _ => {
                self.expiry.insert(id, now.saturating_add(self.window));
                true
            }
        }
    }
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Callback Type": PONG (1) and AUTOCOMPLETE_RESULT (8).
const PONG: &[u8] = br#"{"type":1}"#;
const NO_CHOICES: &[u8] = br#"{"type":8,"data":{"choices":[]}}"#;

impl Interactions {
    /// The endpoint for the bot's parts, with handlers in `tracker`.
    fn new(
        key: PublicKey,
        window: Option<Duration>,
        http: Http,
        router: Arc<Router>,
        clock: Arc<dyn Clock>,
        tracker: TaskTracker,
        config: WorkerConfig,
    ) -> Self {
        let window = window.unwrap_or(DEFAULT_TIMESTAMP_WINDOW);
        let verifier = RequestVerifier::new(key, Arc::clone(&clock)).timestamp_window(window);
        let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
        Self {
            verifier,
            refusals: Refusals::default(),
            worker,
            clock,
            seen: Mutex::new(Seen::new(replay_window(window))),
            replay_window: replay_window(window),
            replay_store: None,
        }
    }

    /// Also checks interaction IDs in `store`, when given.
    fn replay_store(mut self, store: Option<Arc<dyn ReplayStore>>) -> Self {
        self.replay_store = store;
        self
    }

    /// Whether `id` was not seen within the replay window; records it.
    fn first_time(&self, id: InteractionId, now: Mono) -> bool {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .first_time(id, now)
    }

    /// Answers `request`; an interaction's handler runs in `worker`.
    fn receive(&self, request: Request, worker: InteractionWorker) -> BoxFuture<'static, Response> {
        let ready =
            |response| -> BoxFuture<'static, Response> { Box::pin(std::future::ready(response)) };
        let signature = request.header(SIGNATURE_HEADER).unwrap_or_default();
        let timestamp = request.header(TIMESTAMP_HEADER).unwrap_or_default();
        if let Err(error) = self.verifier.verify(signature, timestamp, &request.body) {
            self.refusals
                .refused("interaction", &error, self.clock.mono());
            return ready(Response::text(
                "401 Unauthorized",
                "invalid request signature",
            ));
        }
        self.refusals.verified();
        let Ok(payload) = RawValue::from_json(&mut request.body.clone()) else {
            return ready(Response::text("400 Bad Request", "the body is not JSON"));
        };
        // discord: developers/interactions/overview.mdx, "Acknowledging
        // PING requests": type 1 is answered with a PONG of type 1.
        if payload.get("type").and_then(RawValue::as_i64) == Some(1) {
            return ready(Response::with_body(
                "200 OK",
                "application/json",
                PONG.to_vec(),
            ));
        }
        let core = InteractionCore::parse(&payload).map(|(core, _)| core);
        if let Some(core) = &core
            && !self.first_time(core.id, self.clock.mono())
        {
            tracing::debug!(
                interaction = core.id.get(),
                "ignored a replayed interaction"
            );
            return ready(Response::empty("200 OK"));
        }
        let autocomplete = core
            .as_ref()
            .is_some_and(|core| core.kind == InteractionType::ApplicationCommandAutocomplete);
        let clock = Arc::clone(&self.clock);
        let received_at = request.received_at;
        let (Some(store), Some(id)) = (&self.replay_store, core.map(|core| core.id)) else {
            return route(&worker, clock, payload, received_at, autocomplete);
        };
        let (store, window) = (Arc::clone(store), self.replay_window);
        Box::pin(async move {
            let deadline = received_at.saturating_add(REPLAY_STORE_TIMEOUT);
            let checked = first(store.first_time(id, window), clock.sleep_until(deadline)).await;
            let Either::Left(checked) = checked else {
                tracing::warn!(
                    interaction = id.get(),
                    "the replay store did not answer within {REPLAY_STORE_TIMEOUT:?}; handling \
                     the interaction after the local check only"
                );
                return route(&worker, clock, payload, received_at, autocomplete).await;
            };
            match checked {
                Ok(true) => {}
                Ok(false) => {
                    tracing::debug!(
                        interaction = id.get(),
                        "ignored an interaction another replica received"
                    );
                    return Response::empty("200 OK");
                }
                Err(error) => tracing::warn!(
                    %error,
                    "the replay store failed; handling the interaction after the local check only"
                ),
            }
            route(&worker, clock, payload, received_at, autocomplete).await
        })
    }
}

/// Hands an interaction that passed every check to the worker; the
/// response is its first answer, or a defer.
fn route(
    worker: &InteractionWorker,
    clock: Arc<dyn Clock>,
    payload: RawValue,
    received_at: Mono,
    autocomplete: bool,
) -> BoxFuture<'static, Response> {
    let Some((responder, receiver)) = worker.accept_http(payload, received_at) else {
        return Box::pin(std::future::ready(Response::text(
            "400 Bad Request",
            "not an interaction RDA handles",
        )));
    };
    let deadline = received_at.saturating_add(RESPONSE_BUDGET);
    Box::pin(initial_response(
        responder,
        receiver,
        clock,
        deadline,
        autocomplete,
    ))
}

/// Waits for the handler's first answer until `deadline`, then defers;
/// the HTTP response carrying whichever came first.
async fn initial_response(
    responder: Responder,
    mut receiver: oneshot::Receiver<InitialResponse>,
    clock: Arc<dyn Clock>,
    deadline: Mono,
    autocomplete: bool,
) -> Response {
    let initial = match first(&mut receiver, clock.sleep_until(deadline)).await {
        Either::Left(initial) => initial.ok(),
        Either::Right(()) => {
            // Defers through the responder, so its state knows. The defer
            // and an answer being sent right now take turns on the
            // responder's lock, and whichever goes first comes through the
            // channel and then waits for its acknowledgement below: the
            // channel must be watched while the defer runs.
            let ephemeral = responder.is_ephemeral_by_default();
            match first(&mut receiver, responder.auto_defer(ephemeral)).await {
                Either::Left(initial) => initial.ok(),
                // Nothing was deferred (an autocomplete request, or the
                // interaction expired).
                Either::Right(_) => receiver.try_recv().ok(),
            }
        }
    };
    let Some(InitialResponse { body, files, ack }) = initial else {
        if autocomplete {
            return Response::with_body("200 OK", "application/json", NO_CHOICES.to_vec());
        }
        return Response::text("503 Service Unavailable", "no answer");
    };
    match body.to_body(&files) {
        // The responder may go on once the answer was delivered: written
        // to the connection by the built-in server, or handed to the
        // server in front of an `InteractionHandler`. A response that is
        // never delivered drops `ack`, and the responder takes the
        // interaction as expired instead of answered.
        Some(body) => Response::with_body("200 OK", body.content_type, body.bytes.to_vec())
            .on_written(move || {
                let _ = ack.send(());
            }),
        // `ack` is dropped: the answer never reaches Discord.
        None => Response::text("500 Internal Server Error", "the answer cannot be encoded"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Endpoint for Interactions {
    fn handle(&self, request: Request) -> BoxFuture<'static, Response> {
        self.receive(request, self.worker.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_replay_window_covers_the_whole_signature_window() {
        assert_eq!(replay_window(DEFAULT_TIMESTAMP_WINDOW), MIN_REPLAY_WINDOW);
        assert_eq!(
            replay_window(Duration::from_secs(1)),
            MIN_REPLAY_WINDOW,
            "never shorter than the default"
        );
        assert_eq!(
            replay_window(Duration::from_secs(120)),
            Duration::from_secs(240)
        );
        assert_eq!(replay_window(Duration::MAX), Duration::MAX);
    }

    #[test]
    fn owner_commands_without_owners_are_named() {
        use crate::interaction::builder::{CommandBuilder, GroupBuilder};
        use crate::interaction::ctx::Ctx;

        let command = |name: &str| CommandBuilder::slash(name, "Does something");
        let builder = || {
            let key: PublicKey = "0".repeat(64).parse().unwrap();
            HttpBot::builder(key).commands((
                command("ping").handler(|_: Ctx| async { Ok(()) }),
                command("reload")
                    .owners_only()
                    .handler(|_: Ctx| async { Ok(()) }),
                GroupBuilder::new("admin", "Administration")
                    .subcommand(
                        command("stop")
                            .owners_only()
                            .handler(|_: Ctx| async { Ok(()) }),
                    )
                    .build(),
            ))
        };
        let warning = missing_owners(&builder().router).unwrap();
        assert!(warning.contains("`admin stop`, `reload`,"), "{warning}");
        let told = builder().owners([rda_model::id::UserId::new(9).unwrap()]);
        assert_eq!(missing_owners(&told.router), None);
    }

    #[test]
    fn the_debug_output_of_a_request_has_no_contents() {
        let request = InteractionRequest::new("POST", "abc", Mono::from_nanos(0))
            .header(SIGNATURE_HEADER, "header-value");
        let shown = format!("{request:?}");
        assert!(shown.contains("body_bytes: 3"), "{shown}");
        assert!(
            shown.contains(&SIGNATURE_HEADER.to_ascii_lowercase()),
            "{shown}"
        );
        assert!(!shown.contains("header-value"), "{shown}");
        assert!(!shown.contains("97, 98, 99"), "{shown}");
    }

    #[test]
    fn a_replay_within_a_wide_signature_window_is_refused() {
        // A 2-minute signature window: a request captured at its start
        // still verifies 4 minutes later.
        let mut seen = Seen::new(replay_window(Duration::from_secs(120)));
        let id = InteractionId::new(7).unwrap();
        let start = Mono::from_nanos(1);
        assert!(seen.first_time(id, start));
        for later in [31, 120, 239] {
            assert!(
                !seen.first_time(id, start.saturating_add(Duration::from_secs(later))),
                "replayed after {later} s"
            );
        }
        assert!(seen.first_time(id, start.saturating_add(Duration::from_secs(240))));
    }
}
