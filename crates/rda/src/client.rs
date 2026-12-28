//! The bot client: one builder for commands, components, modals and shared
//! state, checked as a whole before the bot connects.
//!
//! ```
//! use rda::client::Client;
//! use rda::interaction::ctx::Ctx;
//! use rda_model::secret::Token;
//!
//! /// Checks that the bot is alive
//! #[rda::command]
//! async fn ping(ctx: Ctx) -> rda::Result {
//!     ctx.reply("Pong!").await?;
//!     Ok(())
//! }
//!
//! let client = Client::builder(Token::new("token").unwrap())
//!     .commands((ping,))
//!     .build()
//!     .expect("a valid setup");
//! assert_eq!(client.commands().len(), 1);
//! ```

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

mod coordinate;
mod fatal_tool;
mod gateway_rest;
mod guild_requests;
mod guild_sync;
pub(crate) mod intent_sources;
mod job_workers;
mod jobs_tool;
mod leader;
#[cfg(any(target_os = "linux", test))]
mod memory;
mod metrics;
mod presence;
#[cfg(feature = "cache")]
mod refresh;
mod reshard;
mod reshard_tool;
mod start_up;
mod tooling;
#[cfg(rda_worker)]
mod worker;

/// How many events of one shard may wait to be parsed. Bursts arrive
/// faster than one task parses them; the byte budget bounds their memory.
const EVENT_SLOTS: usize = 1024;

pub use self::guild_requests::GatewayRequestError;
pub use self::leader::CommandSyncPolicy;
pub use self::metrics::METRICS_COLLECT_INTERVAL;

use crate::capabilities::Capabilities;
use crate::interaction::mention::CommandIds;

use rda_base::metrics::MetricsSink as _;
use rda_base::time::Clock;
use rda_gateway::dispatch::{Envelope, Lifecycle, Payload};
use rda_gateway::persist::fatal;
use rda_gateway::pipeline::parse_pool::ParsePool;
use rda_gateway::pipeline::process::Stages;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::interaction;
use rda_gateway::shard::task::ShardExit;
use rda_http::client::Http;
use rda_http::commands::CommandSync;
use rda_http::dry_run::DryRun;
use rda_http::proxy::RestProxy;
use rda_http::transport::NetworkProxy;
use rda_model::command::{CommandKind, CommandSpec};
use rda_model::gateway::Intents;
use rda_model::id::{ApplicationId, GuildId, UserId};
use rda_model::secret::Token;
use rda_rt::tokio::{Cancellation, RealClock, TaskTracker, TokioRuntime};
use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};

use crate::event::{ClientSignal, Dispatcher, Event, EventFn, Handlers};
pub use crate::executor::{DEFAULT_HANDLER_TIMEOUT, DEFAULT_MAX_CONCURRENT_HANDLERS};
use crate::executor::{Executor, ExecutorConfig};
use crate::health::{Health, HealthMonitor};
use crate::skew::ClockSkewTracker;
use tokio::sync::mpsc;

use crate::error::{Error, Result};
use crate::interaction::worker::{InteractionWorker, WorkerConfig};

use crate::interaction::component::Component;
use crate::interaction::router::{ErrorHandler, Router};

pub use rda_gateway::shard::command::{BotActivity, BotPresence};
pub use rda_gateway::shard::control::Reconnect;
pub use rda_gateway::shard::outbound::GatewayCommandError;

pub use crate::setup::{BuildError, IntoCommands, IntoComponents, IntoModals};
use crate::setup::{
    Prefix, Registered, What, check_commands, check_guild_commands, check_prefixes,
    check_view_prefixes,
};

/// Builds a [`Client`]; start with [`Client::builder`].
#[must_use]
pub struct ClientBuilder {
    token: Token,
    clock: Arc<dyn Clock>,
    /// The default clock, whose jump detector the client starts; `None`
    /// after [`clock`](Self::clock) replaced it.
    real_clock: Option<RealClock>,
    router: Router,
    intents: Intents,
    /// Intents added by `listen` and by plugins, kept apart so
    /// `intents(..)` does not drop them.
    listened: Intents,
    /// Intents that are not asked for, whoever needs them.
    left_out: Intents,
    /// Who asked for the intents in `listened`.
    listened_by: intent_sources::IntentSources,
    /// The added plugins, for the checks of `build`.
    pub(crate) plugins: Vec<crate::plugin::PluginRecord>,
    dev_guild: Option<GuildId>,
    allow_mass_delete: bool,
    clear_commands_if_none: bool,
    /// Which process syncs the commands.
    command_sync: CommandSyncPolicy,
    /// What a dev guild sync does with the global commands.
    dev_mode: DevMode,
    strict_accessibility: bool,
    components: Vec<Prefix>,
    modals: Vec<Prefix>,
    /// Who registered what, for the checks of `build`.
    pub(crate) registered: Registered,
    pub(crate) events: Handlers,
    event_handler_timeout: Duration,
    max_concurrent_handlers: NonZeroUsize,
    max_concurrent_interactions: NonZeroUsize,
    /// The methods that replaced a handler set before, for the warnings of
    /// `build`.
    replaced: Vec<&'static str>,
    /// What runs when the last handler has ended.
    on_stopped: Vec<StoppedHandler>,
    include_own_messages: bool,
    health_address: Option<SocketAddr>,
    /// Whether `/metrics` is served on a non-loopback health server.
    metrics_public: bool,
    /// Where the metrics registry forwards its values, if anywhere.
    metrics_sink: Option<Arc<dyn rda_base::metrics::MetricsSink>>,
    /// The owners for `owners_only` commands.
    owners: crate::interaction::command::Owners,
    /// What the cache keeps; `None` turns it off.
    #[cfg(feature = "cache")]
    cache: Option<rda_cache::CachePolicy>,
    /// Whether mutating helpers check permissions against the cache first.
    #[cfg(feature = "cache")]
    preflight: bool,
    /// Whether suspect guilds are fetched again over REST.
    #[cfg(feature = "cache")]
    cache_refresh: bool,
    /// Translations for the commands and for `Ctx::t`.
    #[cfg(feature = "i18n")]
    locales: Option<crate::i18n::Locales>,
    /// The presence every shard identifies with.
    presence: Option<BotPresence>,
    /// Whether guilds with missing members are requested automatically.
    chunk_guilds: bool,
    /// How long shutdown waits for running handlers, when it was set.
    shutdown_grace: Option<std::time::Duration>,
    /// How messages invoke prefix commands.
    prefix: Option<crate::interaction::prefix::PrefixConfig>,
    /// The process configuration, re-read on reload.
    config: Option<crate::config::Config>,
    /// Whether and how sessions are saved for the next process.
    #[cfg(feature = "persist")]
    persistence: Option<crate::persist::Persistence>,
    /// The voice backend the bot's voice events go to.
    voice: Option<Arc<dyn crate::voice::VoiceConnector>>,
    /// The shards this process runs, set in code (wins over `config`).
    shards: Option<crate::config::ShardRange>,
    /// The shard number of large bot sharding the total must be a
    /// multiple of.
    shard_multiple: Option<u32>,
    /// Whether close code 4011 starts a new generation of shards.
    auto_reshard: bool,
    /// Whether a mass identify may use the session start reserve.
    allow_mass_identify: bool,
    /// The session start reserve, when set instead of the default.
    session_start_reserve: Option<u32>,
    /// How long a start repeats requests Discord does not answer.
    start_retry_limit: Duration,
    /// Makes the identify queue, set in code (wins over the store's).
    identify_queue: Option<Arc<dyn IdentifyQueue>>,
    /// Where a worker takes its events from, instead of shards.
    source: Option<SourceFactory>,
    /// The interaction claims of a worker on the Redis broker.
    #[cfg(feature = "redis-broker")]
    claim_link: Option<crate::broker::ClaimLink>,
    /// Records the gateway dispatches and REST exchanges.
    #[cfg(feature = "record")]
    recorder: Option<crate::record::Recorder>,
    /// Refuses changing REST calls, when asked for in code.
    dry_run: Option<DryRun>,
    /// The REST proxy the client's own REST client sends through.
    rest_proxy: Option<RestProxy>,
    /// The machine's way to the internet, when set in code.
    network_proxy: Option<NetworkProxy>,
    /// The custom ID signing key read by `views_secret_from_env`, or why
    /// it could not be read; made into a signer with the final clock.
    #[cfg(any(feature = "gateway", feature = "flows"))]
    views_secret: Option<std::result::Result<rda_rt::crypto::SigningKey, String>>,
}

type StoppedHandler =
    Arc<dyn Fn(Stopped) -> rda_base::rt::BoxFuture<'static, Result> + Send + Sync>;

/// What a handler of [`ClientBuilder::on_stopped`] gets: the bot's shared
/// values, without a way to Discord.
#[derive(Clone)]
pub struct Stopped {
    states: crate::interaction::ctx::States,
}

impl fmt::Debug for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stopped").finish_non_exhaustive()
    }
}

impl Stopped {
    /// A value given with [`ClientBuilder::state`].
    ///
    /// # Errors
    ///
    /// An internal [`Error`] naming `T` when the client has no value of
    /// that type.
    pub fn state<T: Send + Sync + 'static>(&self) -> Result<crate::interaction::ctx::State<T>> {
        self.states.get::<T>()
    }
}

/// Makes the event source of a worker's run.
#[cfg(rda_worker)]
type SourceFactory = worker::SourceFactory;
/// Without the feature there is no source.
#[cfg(not(rda_worker))]
type SourceFactory = std::convert::Infallible;

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("router", &self.router)
            .field("intents", &self.intents)
            .field("dev_guild", &self.dev_guild)
            .field("shards", &self.shards)
            .finish_non_exhaustive()
    }
}

impl ClientBuilder {
    /// Registers `commands`: one `#[command]`/`#[group]` or a tuple of
    /// them. Their definitions are synced to Discord when the bot starts
    /// (see [`Client::run`]). A client without commands leaves the
    /// registered ones alone unless
    /// [`clear_commands_if_none`](Self::clear_commands_if_none) is set.
    pub fn commands(mut self, commands: impl IntoCommands) -> Self {
        self.add_commands(commands);
        self
    }

    /// Registers `commands` that belong to the servers `guilds` alone, such as
    /// staff commands for the bot's support server: nobody else sees them. In
    /// every other way they work like those of [`commands`](Self::commands).
    /// Call it again for other servers.
    ///
    /// At start-up the bot syncs them to each of the servers. Once that is
    /// done, a server has exactly these commands of its own: ones that were
    /// taken out of the code go, and so do ones made at run time. Only a bot
    /// with an [`unknown_command`](Self::unknown_command) handler, which has
    /// such commands, leaves the others alone and never removes any. As with
    /// the global commands, removing many at once needs
    /// [`allow_command_mass_delete_if`](Self::allow_command_mass_delete_if). A server the sync fails
    /// for, for example because it removed the bot, is logged as a warning,
    /// and the bot starts all the same.
    ///
    /// A server that is no longer in `guilds` keeps its commands; remove them
    /// with [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    /// In a debug build with a [`dev_guild`](Self::dev_guild), the commands
    /// go to the dev guild with all others, and nothing changes in the
    /// servers they belong to. With no server in `guilds` they exist nowhere
    /// else.
    ///
    /// The names must differ from those of the bot's other commands. In other
    /// servers the commands do not run as prefix commands either, and the
    /// built-in help does not list them. The command manifest and
    /// [`Client::commands`] have only the global ones.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// Tells every server about an update
    /// #[command(owners_only)]
    /// async fn broadcast(ctx: Ctx, text: String) -> Result {
    ///     // ...
    ///     ctx.reply(format!("Sent: {text}")).await?;
    ///     Ok(())
    /// }
    ///
    /// const SUPPORT: GuildId = GuildId::new(197038439483310086).unwrap();
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .guild_commands([SUPPORT], broadcast)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn guild_commands(
        mut self,
        guilds: impl IntoIterator<Item = GuildId>,
        commands: impl IntoCommands,
    ) -> Self {
        self.add_guild_commands(guilds, commands);
        self
    }

    /// Handles the commands that have no handler of their own, for commands
    /// that are made while the bot runs: a server's own commands, kept in a
    /// database and created with
    /// [`Http::guild_commands`](rda_http::client::Http::guild_commands).
    ///
    /// The handler gets the name with
    /// [`Ctx::command_name`](crate::interaction::ctx::Ctx::command_name) and the
    /// options with [`Ctx::option`](crate::interaction::ctx::Ctx::option). The
    /// bot's middleware and error handlers apply. A second call replaces the
    /// first. Without it such a command is answered with "This is not
    /// available anymore.".
    ///
    /// A client with a [`dev_guild`](Self::dev_guild) registers exactly its
    /// own commands there at every start, so commands made at run time vanish
    /// from that server.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// A server's own commands: the name leads to a text.
    /// async fn custom(ctx: Ctx) -> Result {
    ///     let name = ctx.command_name().unwrap_or_default();
    ///     // ...read the server's text for `name` from the database...
    ///     let who: Option<String> = ctx.option("who")?;
    ///     ctx.reply(format!("{name} for {}", who.as_deref().unwrap_or("everyone")))
    ///         .await?;
    ///     Ok(())
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .unknown_command(custom)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn unknown_command<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.set_unknown_command(handler);
        self
    }

    /// Adds `commands` as subcommands to the slash command group `group`,
    /// also to one that a plugin registers; see
    /// [`App::extend_group`](crate::plugin::App::extend_group).
    pub fn extend_group(mut self, group: &str, commands: impl IntoCommands) -> Self {
        self.add_to_group(group, commands);
        self
    }

    /// Declares the per-guild settings type `T`
    /// ([`GuildConfig<T>`](crate::config::GuildConfig)) of the bot's own
    /// code, so that [`build`](Self::build) reports a plugin that declared
    /// another type with the same name
    /// ([`App::guild_config`](crate::plugin::App::guild_config)). Settings
    /// work without it.
    ///
    /// The declared types are also what
    /// [`State<GuildConfigs>`](crate::config::GuildConfigs) has, which
    /// deletes, exports and imports all settings of a guild at once.
    pub fn guild_config<T: crate::config::ConfigSection>(mut self) -> Self {
        self.declare_guild_config::<T>();
        self
    }

    /// Suggests values while a user types an option of a command that has no
    /// handler of its own: for the commands
    /// [`unknown_command`](Self::unknown_command) gets, whose options may have
    /// [`autocomplete`](rda_model::command::CommandOption::autocomplete) set.
    ///
    /// The completer gets the text typed so far; the command's name is
    /// [`command_name`](crate::interaction::autocomplete::AutocompleteCtx::command_name),
    /// the option's is in
    /// [`focused`](crate::interaction::autocomplete::AutocompleteCtx::focused).
    /// A second call replaces the first. Without it nothing is suggested.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// async fn custom(ctx: Ctx) -> Result {
    ///     let topic: String = ctx.option("topic")?;
    ///     ctx.reply(topic).await?;
    ///     Ok(())
    /// }
    ///
    /// async fn topics(_ctx: AutocompleteCtx, typed: String) -> Vec<String> {
    ///     // ...read the server's topics from the database...
    ///     let topics = ["Rules".to_owned(), "Roles".to_owned()];
    ///     topics.into_iter().filter(|topic| topic.starts_with(&typed)).collect()
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .unknown_command(custom)
    ///     .unknown_autocomplete(topics)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn unknown_autocomplete<F, Fut>(mut self, completer: F) -> Self
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        self.set_unknown_autocomplete(completer);
        self
    }

    /// Registers `#[component]` handlers: one or a tuple of them.
    pub fn components(mut self, components: impl IntoComponents) -> Self {
        self.add_components(components);
        self
    }

    /// Registers `#[modal]` submission handlers: one or a tuple of them.
    pub fn modals(mut self, modals: impl IntoModals) -> Self {
        self.add_modals(modals);
        self
    }

    /// Registers the persistent View type `T`, so clicks on its components
    /// reach it, also after a restart; see [`Router::view`] and
    /// [`persistent`](crate::interaction::persistent). Needs a
    /// [`custom_id_signer`](Self::custom_id_signer).
    #[cfg(feature = "gateway")]
    pub fn view<T: crate::interaction::persistent::PersistentView>(mut self) -> Self {
        self.add_view::<T>();
        self
    }

    /// Signs the custom IDs of persistent Views and flows with `signer`
    /// and checks their clicks against it. Keep its key the same across
    /// restarts (rotate with [`CustomIdSigner::with_previous`]), or open
    /// Views and flows stop working. Handlers can also take it as
    /// `State<CustomIdSigner>`.
    ///
    /// [`CustomIdSigner::with_previous`]: rda_rt::crypto::CustomIdSigner::with_previous
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub fn custom_id_signer(self, signer: rda_rt::crypto::CustomIdSigner) -> Self {
        self.state(signer)
    }

    /// Signs the custom IDs of persistent Views and flows with a key read
    /// from the environment variable `variable`, the one-line form of
    /// [`custom_id_signer`](Self::custom_id_signer).
    ///
    /// The secret comes from `variable` itself or, following the `*_FILE`
    /// rule for secrets, from the file named by `{variable}_FILE` (for
    /// Docker and Kubernetes secrets); surrounding whitespace is removed
    /// either way. It must have at least
    /// [`MIN_SECRET_LEN`](rda_rt::crypto::MIN_SECRET_LEN) (32) bytes from
    /// a secure random source, such as the output of
    /// `openssl rand -base64 48`, and stay the same across restarts and
    /// for every process of the bot, or open Views and flows stop working.
    ///
    /// The variable is read now, the signer is made by
    /// [`build`](Self::build) with the client's clock. A missing, empty,
    /// unreadable or too short secret, or both variables set, makes
    /// `build` fail with a message naming the variable (never the secret),
    /// so the bot does not start with Views it cannot sign.
    ///
    /// Changing the secret makes every open View and flow invalid. To rotate
    /// it, build a [`CustomIdSigner`](rda_rt::crypto::CustomIdSigner) with the
    /// new secret under another key ID and the old one, which has the ID
    /// `'A'` here, as
    /// [`with_previous`](rda_rt::crypto::CustomIdSigner::with_previous),
    /// and pass it to `custom_id_signer` instead; giving both is an error.
    ///
    /// Lower-level equivalent: `custom_id_signer(CustomIdSigner::new(
    /// SigningKey::new('A', secret)?, clock))`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn run() -> rda::Result {
    /// // VIEW_SECRET (or VIEW_SECRET_FILE) holds at least 32 random bytes.
    /// let client = Client::from_env()?.views_secret_from_env("VIEW_SECRET").build()?;
    /// # let _ = client;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub fn views_secret_from_env(mut self, variable: &str) -> Self {
        self.views_secret = Some(views_key_from(variable, |name| std::env::var(name).ok()));
        self
    }

    /// Registers flows: one or a tuple of them, such as `#[flow]` functions.
    /// Handlers can then start them and the answers to their prompts reach
    /// them, also after a restart; see [`Router::flows`] and
    /// [`flow`](mod@crate::flow). Needs a [`store`](Self::store) and a
    /// [`custom_id_signer`](Self::custom_id_signer).
    #[cfg(feature = "flows")]
    pub fn flows(mut self, flows: impl crate::flow::IntoFlows) -> Self {
        for flow in flows.into_flows() {
            self.add_flow(flow);
        }
        self
    }

    /// Adds `plugin`: runs its [`build`](crate::plugin::Plugin::build) at
    /// once, which registers the plugin's commands, handlers, middleware,
    /// state and intents on this builder. Plugins set up in the order they
    /// are added. See the [`plugin`](crate::plugin) module.
    ///
    /// A plugin's problems surface from [`build`](Self::build) together
    /// with all others: a failed plugin `build`, a plugin added twice (two
    /// plugins with the same [name](crate::plugin::Plugin::name)) and a
    /// missing [dependency](crate::plugin::App::depends_on).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct Greeter;
    ///
    /// impl Plugin for Greeter {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.intents(Intents::GUILD_MEMBERS);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .plugin(Greeter)
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MEMBERS));
    /// ```
    pub fn plugin(mut self, plugin: impl crate::plugin::Plugin) -> Self {
        crate::plugin::add(&mut self, plugin);
        self
    }

    /// Adds a closure as a plugin: a setup that needs no type of its own.
    /// It runs at once, like a [`plugin`](Self::plugin)'s
    /// [`build`](crate::plugin::Plugin::build), and everything it registers
    /// belongs to its own plugin scope (its middleware and error handlers
    /// apply to its own commands).
    ///
    /// The closure is named after its type, which is the path of the
    /// function it is written in, in [`BuildError`] messages. Several
    /// closures may share that name, so closures are not checked for being
    /// added twice, and no plugin can
    /// [depend on](crate::plugin::App::depends_on) one.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .plugin_fn(|app: &mut App| {
    ///         app.intents(Intents::GUILD_MESSAGES);
    ///         Ok(())
    ///     })
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MESSAGES));
    /// ```
    pub fn plugin_fn(
        mut self,
        build: impl FnOnce(&mut crate::plugin::App<'_>) -> Result + 'static,
    ) -> Self {
        crate::plugin::add_fn(&mut self, build);
        self
    }

    /// Sets what the in-memory cache keeps. The cache is on by default
    /// with [`CachePolicy::default`](rda_cache::CachePolicy::default); it
    /// is filled from gateway events, so the client adds the intents the
    /// policy's [`required_intents`](rda_cache::CachePolicy::required_intents)
    /// names. Privileged ones (`GUILD_MEMBERS` for members besides the bot
    /// and other users in thread member lists, `GUILD_PRESENCES` for
    /// presences) are not added: ask for them with
    /// [`intents`](Self::intents); `build` logs a warning for each one the
    /// policy needs that is missing, saying which data stays incomplete.
    ///
    /// A second call replaces the first policy as a whole; it does not add
    /// to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::cache::{CachePolicy, CacheResource};
    /// use rda::prelude::*;
    ///
    /// let policy = CachePolicy::default()
    ///     .resource(CacheResource::Bans, true)
    ///     .resource(CacheResource::Presences, true);
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .cache(policy)
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MODERATION));
    /// // Privileged: only a warning until it is asked for.
    /// assert!(!client.intents().contains(Intents::GUILD_PRESENCES));
    /// ```
    #[cfg(feature = "cache")]
    pub fn cache(mut self, policy: rda_cache::CachePolicy) -> Self {
        self.cache = Some(policy);
        self
    }

    /// Turns the cache off, for bots that never read it. Handlers that take
    /// the cache then fail with an internal error.
    #[cfg(feature = "cache")]
    pub fn without_cache(mut self) -> Self {
        self.cache = None;
        self
    }

    /// Turns the permission preflight on or off (it is on by default when
    /// the client has a cache).
    ///
    /// With it on, the mutating helpers of [`ext`](crate::ext) called
    /// through a handler context (`channel.send(&ctx, ..)`,
    /// `message.pin(&ctx)`, ...) first check against the cache whether
    /// Discord would refuse the request for lack of permissions. When the
    /// bot is known to lack a permission, nothing is sent and the helper
    /// fails with a [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// user error that says what is missing. When the cache cannot tell
    /// (data missing, channel obfuscated), the request is sent. See
    /// [`helpers::preflight`](crate::helpers::preflight).
    ///
    /// The preflight never grants permission; it only saves requests that
    /// are certain to fail. It needs the cache: with
    /// [`without_cache`](Self::without_cache) it does nothing. Helpers
    /// called with the bare [`Http`] client never
    /// check.
    ///
    /// Turn it off with `.preflight(false)` to send every request and let
    /// Discord decide, for example when a test checks how a handler copes
    /// with Discord's own 403 answers.
    #[cfg(feature = "cache")]
    pub fn preflight(mut self, enabled: bool) -> Self {
        self.preflight = enabled;
        self
    }

    /// Whether the client repairs suspect cached guilds over REST (on by
    /// default).
    ///
    /// A guild becomes [`Suspect`](rda_cache::GuildCacheState::Suspect)
    /// when applying an event to it failed, so its cached data may be torn
    /// and permission checks against it answer `Unknown`. With this on, the
    /// client fetches such a guild again with
    /// [`helpers::refresh_guild`](crate::helpers::refresh_guild) (the
    /// guild, its channels, its active threads and the bot's member) until
    /// it is [`Partial`](rda_cache::GuildCacheState::Partial) (its
    /// structure restored), it leaves the cache, or a new session's
    /// `GUILD_CREATE` replaces it. A `Partial` guild is not fetched again;
    /// its next `GUILD_CREATE` makes it `Ready`:
    ///
    /// - A guild is fetched at most once a second, counted from the end of
    ///   its previous refresh; at most two guilds are fetched at a time.
    /// - When gateway events changed the guild while it was fetched, the
    ///   refresh only fills gaps and the guild is fetched again.
    /// - A failed refresh is retried after 2, 4, 8, ... seconds, at most a
    ///   minute apart.
    /// - A guild the bot is no longer in (Discord answers `Unknown Guild`)
    ///   is removed from the cache and not fetched again; see
    ///   [`RefreshError::Gone`](crate::helpers::RefreshError::Gone).
    /// - Guilds that are loading or stale after a `READY` are not fetched:
    ///   their `GUILD_CREATE` replaces them.
    /// - A refresh restores the guild's structure and the bot's own member
    ///   only. Other members, voice states and presences stay as they were
    ///   until the guild's next `GUILD_CREATE` (see
    ///   [`helpers::refresh_guild`](crate::helpers::refresh_guild) for
    ///   why); load members with
    ///   [`Client::request_members`](crate::client::Client::request_members)
    ///   if the bot needs them sooner.
    ///
    /// Each refresh counts in the `cache_refresh_total{outcome}` metric
    /// (`fetched`, `failed` or `gone`). Turn this off to repair guilds
    /// yourself, or to send no REST requests the bot did not ask for.
    /// Without the cache it does nothing.
    #[cfg(feature = "cache")]
    pub fn cache_refresh(mut self, enabled: bool) -> Self {
        self.cache_refresh = enabled;
        self
    }

    /// Uses `locales` for translations (see [`i18n`](mod@crate::i18n)):
    /// [`build`](Self::build) fills in every command's names, descriptions
    /// and choice names from the `cmd-...` keys (`user-cmd-...`,
    /// `msg-cmd-...` and `entry-cmd-...` for menus and entry points), and
    /// handlers translate
    /// messages with [`Ctx::t`](crate::interaction::ctx::Ctx::t).
    /// Translations set in code win. Translated names are checked like the
    /// default ones, so a bad one makes `build()` fail with the command
    /// named.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn run(token: rda::model::secret::Token) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda::i18n::Locales;
    ///
    /// let client = rda::client::Client::builder(token)
    ///     .locales(Locales::from_dir("locales", "en-US")?)
    ///     .build()?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "i18n")]
    pub fn locales(mut self, locales: crate::i18n::Locales) -> Self {
        self.locales = Some(locales);
        self
    }

    /// Provides a shared value to every handler (a `State<T>` parameter);
    /// see [`Router::state`].
    ///
    /// [`build`](Self::build) logs a warning for each command, component,
    /// modal and event handler with a `State<T>` parameter that neither the
    /// bot nor a plugin provides, since every use of it would fail. An
    /// `Option<State<T>>` is `None` then and gives no warning.
    pub fn state<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.set_state(value);
        self
    }

    /// Gives the resolver chain an external store to ask between the
    /// in-memory cache and a REST request, such as the cache projection a
    /// gateway proxy writes to Redis; see [`Router::external_store`].
    /// Without one, `ctx.resolve()` asks the cache, then Discord.
    ///
    /// # Examples
    ///
    /// A worker that reads the guilds its partitions do not hold from the
    /// gateway proxy's projection passes
    /// `rda::redis::RedisCacheProjection::new(redis_store)` (feature
    /// `redis`) here; any [`ExternalStore`](rda_cache::ExternalStore)
    /// works:
    ///
    /// ```no_run
    /// use rda::cache::ExternalStore;
    /// use rda::client::Client;
    /// use rda::model::secret::Token;
    ///
    /// fn client(token: Token, store: impl ExternalStore) -> Result<Client, rda::client::BuildError> {
    ///     Client::builder(token).external_store(store).build()
    /// }
    /// ```
    #[cfg(feature = "cache")]
    pub fn external_store(mut self, store: impl rda_cache::ExternalStore) -> Self {
        self.change_router(|router| router.external_store(store));
        self
    }

    /// Replaces the memo in which the resolver chain keeps guilds,
    /// channels and threads it fetched over REST (10 seconds and 1000 of
    /// each kind by default); see [`Router::resolver_memo`] and
    /// [`RestMemo`](crate::resolve::RestMemo). Gateway events that change
    /// a remembered value make the client forget it.
    #[cfg(feature = "cache")]
    pub fn resolver_memo(mut self, memo: crate::resolve::RestMemo) -> Self {
        self.change_router(|router| router.resolver_memo(memo));
        self
    }

    /// Gives the bot a durable [`Store`](crate::store::Store), which
    /// features that keep state use, such as
    /// [`GuildConfig`](crate::config::GuildConfig) and plugin toggles.
    /// Handlers can also take it as `State<Store>`.
    ///
    /// The client also keeps its crash-loop protection there: when a run
    /// stops with an error its owner must fix (a rejected token, intents
    /// Discord does not allow, a wrong shard setting), the next start with
    /// the same token and the same intents and shards waits before it
    /// contacts Discord: 1 minute, doubling with each such error in a row,
    /// up to 30 minutes, counted from the failure in the store's time. In
    /// the meantime [`health`](Client::health) shows
    /// [`Fatal`](crate::health::HealthState::Fatal) with the last reason
    /// while liveness still passes. A start with other intents or shards,
    /// or another token, does not wait; the record is deleted once a run
    /// was fully ready, and expires after a day; `rda fatal clear` deletes
    /// it by hand once the cause is fixed. Without a store the protection
    /// lasts for the process only: the exit code and readiness tell the
    /// orchestrator.
    pub fn store(self, store: crate::store::Store) -> Self {
        self.state(store)
    }

    /// Runs `jobs` while the client runs: a [`Worker`](crate::jobs::Worker)
    /// with the default settings starts with the shards, its jobs reach
    /// the client's REST client and shared state through their
    /// [`JobCtx`](crate::jobs::JobCtx), and on shutdown it lets running
    /// jobs finish for up to 5 seconds and puts the rest back. Handlers
    /// enqueue with a `State<Jobs>` parameter. See [`jobs`](crate::jobs).
    ///
    /// `jobs` is one [`job`](crate::job) function, a tuple of them
    /// (`.jobs((remind, cleanup))`) or a [`Jobs`](crate::jobs::Jobs)
    /// registry. Later calls, and plugins, add to the jobs given before;
    /// the bot has one `Jobs`. Its store is the one of the first `Jobs`
    /// registry given, or else the bot's [`store`](Self::store), which may
    /// be given before or after this call.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::jobs::{Job, JobCtx};
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// /// Sends a reminder.
    /// #[rda::job]
    /// async fn remind(ctx: JobCtx, Job(text): Job<String>) -> Result {
    ///     let _ = (ctx, text);
    ///     Ok(())
    /// }
    ///
    /// # #[cfg(feature = "redis")]
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// let store = Store::redis("redis://127.0.0.1/").await?;
    /// Client::builder(token).store(store).jobs(remind).run().await
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// When two jobs of this call have the same name, a name is invalid or
    /// a payload version is 0 (see
    /// [`Jobs::register`](crate::jobs::Jobs::register)). A job with the
    /// name of one given before, and a job function given without any
    /// store, are reported by [`build`](Self::build).
    pub fn jobs(mut self, jobs: impl crate::jobs::IntoJobs) -> Self {
        self.add_jobs(jobs);
        self
    }

    /// Runs `tasks` while the client runs: a
    /// [`Runner`](crate::tasks::Runner) starts with the shards, its tasks
    /// reach the client's REST client and shared state through their
    /// [`TaskCtx`](crate::tasks::TaskCtx), and on shutdown running tasks
    /// are told to stop and get 5 seconds to finish. See
    /// [`tasks`](crate::tasks).
    ///
    /// `tasks` is one [`task`](crate::task) function, a tuple of them
    /// (`.tasks((cleanup, report))`) or a [`Tasks`](crate::tasks::Tasks)
    /// registry. Later calls, and plugins, add to the tasks given before.
    ///
    /// # Panics
    ///
    /// When two tasks have the same name, a name is invalid or a task's
    /// options cannot work (see
    /// [`Tasks::register`](crate::tasks::Tasks::register)).
    pub fn tasks(mut self, tasks: impl crate::tasks::IntoTasks) -> Self {
        self.add_tasks(tasks, None);
        self
    }

    /// Registers an event handler: an async function or closure taking an
    /// event type such as [`MessageCreate`](crate::event::MessageCreate),
    /// then up to six values such as [`EventCtx`](crate::event::EventCtx)
    /// or `State<T>` ([`FromEventCtx`](crate::event::FromEventCtx)). The intents
    /// the event needs are added to the client's. See the
    /// [`event`](crate::event) module.
    pub fn on<E: Event, M>(mut self, handler: impl EventFn<E, M>) -> Self {
        self.add_handler(handler);
        self
    }

    /// Calls `handler` with each error of an event handler, to post it in a
    /// channel for example: what [`on_error`](Self::on_error) is for commands.
    /// [`EventErrorCtx`](crate::event::EventErrorCtx) has the error, the event,
    /// the plugin and the function, the shared values and the REST client. A
    /// handler that panics or runs longer than
    /// [`event_handler_timeout`](Self::event_handler_timeout) comes as an
    /// error too (the latter as
    /// [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout)).
    ///
    /// Without it these errors are logged, like those of commands: errors made
    /// for a user at INFO, all others at WARN, or on standard error when no
    /// `tracing` subscriber is installed. With it, an error is dealt with when
    /// `handler` returns `Ok`; one that it returns, such as with
    /// [`propagate`](crate::event::EventErrorCtx::propagate), is logged. So is
    /// a panic of `handler`, with the text of the error it was given.
    ///
    /// A plugin's own [`App::on_event_error`](crate::plugin::App::on_event_error)
    /// comes first. The next event of the same channel, server or member waits
    /// for `handler`, which has the time limit of an event handler. A client
    /// has one such handler: a second call replaces the first, and
    /// [`build`](Self::build) logs a warning.
    ///
    /// ```
    /// use rda::event::EventErrorCtx;
    /// use rda::prelude::*;
    ///
    /// # let builder = Client::builder(Token::new("token").unwrap());
    /// let log = ChannelId::new(20).unwrap();
    /// let builder = builder.on_event_error(move |failed: EventErrorCtx| async move {
    ///     let module = failed.plugin().unwrap_or("the bot");
    ///     let text = format!("{} failed in {module}: {}", failed.event(), failed.error());
    ///     log.send(failed.ctx(), text).await?;
    ///     // Logged as well.
    ///     failed.propagate()
    /// });
    /// # let _ = builder;
    /// ```
    pub fn on_event_error<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::event::EventErrorCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        let handler = crate::event::owned::on_failure(handler);
        if self.events.set_on_failure(None, handler) {
            self.replaced.push("on_event_error");
        }
        self
    }

    /// How long an event handler may work before it is dropped and
    /// reported to [`on_event_error`](Self::on_event_error): one minute by
    /// default ([`DEFAULT_HANDLER_TIMEOUT`]). It holds for each handler of
    /// an event, and for prefix commands.
    ///
    /// The time a handler waits in [`wait_for`], [`collect`] or a prompt
    /// does not count, and after a wait the limit starts again. Handlers of
    /// commands, buttons and forms have a limit of their own, 14 minutes.
    ///
    /// Raise it only when a handler really needs longer: the next events of
    /// the same channel, server or member wait for it. Long work is better
    /// off in a [job](crate::jobs) or a task of its own.
    ///
    /// [`DEFAULT_HANDLER_TIMEOUT`]: self::DEFAULT_HANDLER_TIMEOUT
    /// [`wait_for`]: crate::event::EventCtx::wait_for
    /// [`collect`]: crate::event::EventCtx::collect
    pub fn event_handler_timeout(mut self, limit: Duration) -> Self {
        self.event_handler_timeout = limit;
        self
    }

    /// The most event handlers that run at once: 256 by default
    /// ([`DEFAULT_MAX_CONCURRENT_HANDLERS`]). More events wait for their
    /// turn. Handlers that wait for a user or an event do not count.
    ///
    /// When more than half of the places are taken, one server gets at most
    /// a quarter of them on top of what it has, so a raid in one server
    /// does not hold up the others.
    ///
    /// [`DEFAULT_MAX_CONCURRENT_HANDLERS`]: self::DEFAULT_MAX_CONCURRENT_HANDLERS
    pub fn max_concurrent_handlers(mut self, limit: NonZeroUsize) -> Self {
        self.max_concurrent_handlers = limit;
        self
    }

    /// The most handlers of commands, buttons, menus and forms that run at
    /// once: 128 by default ([`DEFAULT_MAX_CONCURRENT_INTERACTIONS`]). They
    /// have places of their own, so events never hold them up. Handlers
    /// that wait for a user (a prompt, a form, a click) do not count.
    ///
    /// The log warns when interactions wait longer than a second because
    /// every place is taken.
    ///
    /// [`DEFAULT_MAX_CONCURRENT_INTERACTIONS`]: crate::interaction::DEFAULT_MAX_CONCURRENT_INTERACTIONS
    pub fn max_concurrent_interactions(mut self, limit: NonZeroUsize) -> Self {
        self.max_concurrent_interactions = limit;
        self
    }

    /// Sets who the bot's messages may ping when a message chose nothing
    /// itself, replacing the default of nobody. A message that sets
    /// [`Reply::mentions`](rda_http::builders::Reply::mentions) or pings
    /// someone with [`Reply::ping`](rda_http::builders::Reply::ping) keeps
    /// its own choice.
    ///
    /// It applies to the messages the outgoing middleware see (see
    /// [`point::Outgoing`](crate::middleware::point::Outgoing)); calls on
    /// the [`Http`] client directly keep the per-message default.
    ///
    /// ```
    /// use rda::builders::AllowedMentions;
    /// use rda::prelude::*;
    ///
    /// // Lets messages ping users written in their text, never roles or
    /// // @everyone.
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .allowed_mentions(AllowedMentions::none().all_users())
    ///     .build()
    ///     .unwrap();
    /// # let _ = client;
    /// ```
    pub fn allowed_mentions(self, mentions: rda_http::builders::AllowedMentions) -> Self {
        self.middleware(crate::middleware::outgoing(
            move |reply: rda_http::builders::Reply, next| {
                next.run(reply.default_mentions(mentions.clone()))
            },
        ))
    }

    /// Adds a middleware: code that runs around every event, command,
    /// component click or outgoing reply, depending on its point. Make one
    /// with [`middleware::event`](crate::middleware::event),
    /// [`command`](crate::middleware::command),
    /// [`component`](crate::middleware::component) or
    /// [`outgoing`](crate::middleware::outgoing), or implement
    /// [`Middleware`](crate::middleware::Middleware) for your own type.
    ///
    /// Middleware of one point run in the order they are added, the first
    /// one outermost. A middleware that does not call `next.run(..)`
    /// stops the call; see the [`middleware`](crate::middleware) module.
    pub fn middleware<I: crate::middleware::Invocation>(
        mut self,
        middleware: impl crate::middleware::Middleware<I>,
    ) -> Self {
        self.add_middleware(middleware);
        self
    }

    /// Sets how messages invoke prefix commands (`#[command(prefix)]`):
    /// the prefixes, the bot mention and what ephemeral answers do; see
    /// [`prefix`](crate::interaction::prefix). Without it, prefix commands
    /// use [`PrefixConfig::new`](crate::interaction::prefix::PrefixConfig::new):
    /// only the bot mention invokes them.
    ///
    /// Prefixes need the privileged
    /// [`Intents::MESSAGE_CONTENT`] intent, added with
    /// [`intents`](Self::intents); without it Discord hides the text of
    /// most messages, and [`build`](Self::build) logs a warning. The
    /// message intents themselves are added by the client.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prefix::PrefixConfig;
    /// use rda::prelude::*;
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .prefix(PrefixConfig::new().prefix("!"))
    ///     .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
    ///     .build()
    ///     .unwrap();
    /// # let _ = client;
    /// ```
    pub fn prefix(mut self, config: crate::interaction::prefix::PrefixConfig) -> Self {
        self.prefix = Some(config);
        self
    }

    /// Lets the bot's own messages reach
    /// [`MessageCreate`](crate::event::MessageCreate) handlers, event
    /// streams and waits. Off by default, so a bot that answers messages
    /// cannot answer itself, and a wait for the next message of a channel
    /// does not end with the bot's own question.
    ///
    /// This is about messages the bot's user wrote. Messages of webhooks
    /// always reach the handlers, also of webhooks the bot made; tell them by
    /// their `webhook_id`.
    pub fn include_own_messages(self) -> Self {
        self.include_own_messages_if(true)
    }

    /// Lets the bot's own messages reach `MessageCreate` handlers like
    /// [`include_own_messages`](Self::include_own_messages) if `condition`
    /// is true and filters them out (the default) if it is false.
    pub fn include_own_messages_if(mut self, condition: bool) -> Self {
        self.include_own_messages = condition;
        self
    }

    /// Runs `handler` when the bot has stopped: after the last handler,
    /// task and job has ended, or the ten seconds that
    /// [`run`](Client::run) gives them are over.
    ///
    /// The [`Shutdown`](crate::event::Shutdown) event comes when the
    /// shutdown begins, beside handlers that still run. This is the place
    /// to save what those handlers collected in memory. Nothing can be sent
    /// to Discord any more. Handlers run one after the other in the order
    /// they were added, and all together have five seconds; an error is
    /// logged.
    ///
    /// ```no_run
    /// use std::sync::atomic::{AtomicU64, Ordering};
    ///
    /// use rda::client::Stopped;
    /// use rda::prelude::*;
    ///
    /// #[derive(Default)]
    /// struct Messages {
    ///     seen: AtomicU64,
    /// }
    ///
    /// # fn build() -> Result {
    /// let client = Client::from_env()?
    ///     .state(Messages::default())
    ///     .on(async |_: MessageCreate, State(messages): State<Messages>| {
    ///         messages.seen.fetch_add(1, Ordering::Relaxed);
    ///         Ok(())
    ///     })
    ///     .on_stopped(async |stopped: Stopped| {
    ///         let messages = stopped.state::<Messages>()?;
    ///         std::fs::write("messages.txt", messages.seen.load(Ordering::Relaxed).to_string())?;
    ///         Ok(())
    ///     });
    /// # Ok(()) }
    /// ```
    pub fn on_stopped<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.add_on_stopped(handler);
        self
    }

    /// Handles errors that handlers return, instead of the default answer;
    /// see [`Router::on_error`].
    ///
    /// A client has one such handler, unlike the handlers of
    /// [`on`](Self::on), which add up: a second call replaces the first, and
    /// [`build`](Self::build) logs a warning. To handle the errors of some
    /// commands differently, give a command, group or plugin an error
    /// handler of its own (see [`scope`](crate::interaction::scope)).
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        if self.router.has_error_handler() {
            self.replaced.push("on_error");
        }
        self.router = self.router.on_error(handler);
        self
    }

    /// Adds the intents needed to receive `E` without a handler, for an
    /// [`events`](Client::events) stream or waits on `E`. A handler
    /// registered with [`on`](Self::on) adds its intents by itself; a
    /// stream opened on the built client cannot, because the intents are
    /// fixed when the client connects.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = Client::builder(Token::from_env()?)
    ///     .listen::<GuildMemberAdd>()
    ///     .build()?;
    /// let mut joins = client.events::<GuildMemberAdd>();
    /// # let _ = joins;
    /// # Ok(()) }
    /// ```
    pub fn listen<E: Event>(mut self) -> Self {
        self.add_intents(
            crate::event::intents_of::<E>(),
            format!("`listen::<{}>()`", crate::event::event_name::<E>()),
        );
        self
    }

    /// Sets the gateway intents: which events Discord sends. Interactions
    /// need none; the default is [`Intents::GUILDS`]. The intents of the
    /// [event handlers](Self::on) are added to these. Privileged intents
    /// must also be enabled in the developer portal.
    ///
    /// This replaces only the intents set here before: the intents added
    /// by [`listen`](Self::listen) and by [plugins](Self::plugin) stay.
    pub fn intents(mut self, intents: Intents) -> Self {
        self.intents = intents;
        self
    }

    /// Leaves out `intents`, whoever asked for them.
    ///
    /// Some events come from servers and from direct messages, and a
    /// handler for them asks for both. A bot that only works in servers
    /// can leave the direct messages out, so Discord never sends them:
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn build() -> Result {
    /// let client = Client::from_env()?
    ///     .on(async |message: MessageDelete| {
    ///         println!("deleted: {}", message.id);
    ///         Ok(())
    ///     })
    ///     .without_intents(Intents::DIRECT_MESSAGES);
    /// # Ok(()) }
    /// ```
    ///
    /// Handlers that need an intent that is left out get no events for it,
    /// without a warning. Calling it again leaves out more.
    pub fn without_intents(mut self, intents: Intents) -> Self {
        self.left_out |= intents;
        self
    }

    /// Sets the owners of `owners_only` commands to `users`.
    ///
    /// Without it, the client reads the owners from the application when
    /// it starts: for an application that belongs to a team, the team's
    /// owner and its accepted members with the admin or developer role
    /// (who can reset the bot's token anyway); read-only members and
    /// members who have not accepted the invitation are not owners. An
    /// application without a team has its owner. Use this to choose other
    /// people, such as only some of the team's members, or in tests.
    pub fn owners(mut self, users: impl IntoIterator<Item = UserId>) -> Self {
        self.owners = crate::interaction::command::Owners::new(users);
        self
    }

    /// Syncs the commands to this guild instead of globally in debug
    /// builds, where changes show at once. Release builds sync globally.
    ///
    /// This is one of three ways to set the dev guild, and the one that
    /// wins: [`Client::from_env`] sets it from the `RDA_DEV_GUILD`
    /// environment variable (and refuses a value that is not a guild ID),
    /// and a [configuration](Self::config) supplies its `dev_guild`
    /// setting when none is set in code. The builder itself never reads
    /// the environment: a client started with [`Client::builder`] and no
    /// configuration syncs globally unless this method is called, whatever
    /// `RDA_DEV_GUILD` holds.
    ///
    /// Commands synced to the dev guild stay there after the bot moves to
    /// global commands, so the guild shows them twice; remove them once
    /// with [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    ///
    /// An entry point command is not synced to the dev guild: Discord
    /// accepts it only as a global command.
    pub fn dev_guild(mut self, guild: GuildId) -> Self {
        self.dev_guild = Some(guild);
        self
    }

    /// Chooses what a debug build that syncs to the
    /// [dev guild](Self::dev_guild) does with the global commands; see
    /// [`DevMode`]. The default is [`DevMode::GuildOnly`]. Release builds
    /// sync globally and ignore it.
    pub fn dev_mode(mut self, mode: DevMode) -> Self {
        self.dev_mode = mode;
        self
    }

    /// Lets the startup command sync remove more than 20% (and more than
    /// three) of the registered commands. Without it, such a sync is
    /// refused: the client logs an error, leaves the registered commands as
    /// they are and starts, which protects against a deployment that lost
    /// most of its commands by mistake, and lets an older version start
    /// again after a rollback. Commands it does not know answer that they
    /// are not available. Turn this on for the deployment that removes
    /// commands on purpose.
    pub fn allow_command_mass_delete(self) -> Self {
        self.allow_command_mass_delete_if(true)
    }

    /// Allows a mass delete like
    /// [`allow_command_mass_delete`](Self::allow_command_mass_delete) if
    /// `condition` is true and keeps the guard if it is false. Use it when
    /// the deployment decides, for example through an environment
    /// variable set for the one release that removes commands.
    pub fn allow_command_mass_delete_if(mut self, condition: bool) -> Self {
        self.allow_mass_delete = condition;
        self
    }

    /// Refuses replies with accessibility problems instead of warning
    /// about them: images without alt text and button or option labels
    /// made only of emoji. Without it these are logged as warnings in
    /// debug builds and not checked in release builds. Turn it on in tests
    /// or CI so they fail; a refused reply is a validation error and
    /// nothing is sent.
    ///
    /// It applies to the REST client [`run`](Client::run) builds; with
    /// [`run_with_http`](Client::run_with_http), set
    /// [`HttpBuilder::strict_accessibility`](rda_http::client::HttpBuilder::strict_accessibility)
    /// on your client instead.
    pub fn strict_accessibility(self) -> Self {
        self.strict_accessibility_if(true)
    }

    /// Turns the [strict accessibility check](Self::strict_accessibility)
    /// on if `condition` is true and leaves it off (warnings only) if it is
    /// false. Use it to make CI strict while production only warns, for
    /// example from an environment variable.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// let in_ci = std::env::var_os("CI").is_some();
    /// let builder = Client::builder(Token::new("token").unwrap()).strict_accessibility_if(in_ci);
    /// # let _ = builder;
    /// ```
    pub fn strict_accessibility_if(mut self, condition: bool) -> Self {
        self.strict_accessibility = condition;
        self
    }

    /// Lets a client with no commands remove the registered ones when it
    /// starts.
    ///
    /// By default, a client without commands does not sync at all: the
    /// commands registered with Discord (globally, or in the
    /// [dev guild](Self::dev_guild)) stay as they are. That keeps a bot
    /// that only handles events, or a second process of a bot whose
    /// commands another process registers, from failing to start or
    /// wiping them. With this set, such a client makes the registered
    /// commands match its empty list instead, removing every one of them
    /// except an Activity's entry point command (Discord refuses an
    /// overwrite without it). A client that has commands is not affected.
    ///
    /// To remove commands once without a client, use
    /// [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    pub fn clear_commands_if_none(mut self) -> Self {
        self.clear_commands_if_none = true;
        self
    }

    /// Sets which process syncs the commands at start-up:
    /// [every one](CommandSyncPolicy::every_start) (the default), or only
    /// the [leader](CommandSyncPolicy::leader) among the processes that
    /// share a store, which the others follow without syncing.
    pub fn command_sync(mut self, policy: CommandSyncPolicy) -> Self {
        self.command_sync = policy;
        self
    }

    /// Serves the client's [health](crate::health) over HTTP on `address`,
    /// for probes of an orchestrator such as Kubernetes. Off by default.
    ///
    /// The server starts with [`Client::run`] and stops when the client
    /// stops. It answers `GET` and `HEAD` requests:
    ///
    /// - `/healthz`: liveness. `200` while the client runs, `503` once it
    ///   stopped or hit a fatal error.
    /// - `/readyz`: readiness. `200` while every shard is ready (or was
    ///   ready less than [`READINESS_GRACE`](crate::health::READINESS_GRACE)
    ///   ago), `503` otherwise.
    ///
    /// The body is the status word: `ok`, `degraded` (the check passes but
    /// the client is not fully ready) or `unhealthy` (the check fails). On a
    /// loopback address (`127.0.0.1`, `::1`) the body also lists the
    /// [state](crate::health::HealthState) and every shard's readiness;
    /// on other addresses it is the word alone, so the server reveals
    /// nothing else. Other paths get `404`, other methods `405`.
    ///
    /// - `/metrics`: the client's [metrics](Client::metrics_text) in the
    ///   Prometheus text format, for a Prometheus server to scrape. Served
    ///   on a loopback address only, unless
    ///   [`metrics_public`](Self::metrics_public) allows it on others; a
    ///   server on another address answers `404` and logs a warning at
    ///   start-up.
    ///
    /// Do not expose this port to the internet: bind it to loopback, or to
    /// a private interface only the orchestrator can reach (in a container,
    /// `0.0.0.0` with the port left unpublished). Port `0` picks a free
    /// port; [`Client::health_address`] tells which.
    ///
    /// ```
    /// # use rda::client::Client;
    /// # use rda_model::secret::Token;
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .health_server(([127, 0, 0, 1], 8080))
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn health_server(mut self, address: impl Into<SocketAddr>) -> Self {
        self.health_address = Some(address.into());
        self
    }

    /// Serves `/metrics` on a [health server](Self::health_server) bound
    /// to a non-loopback address too. Off by default.
    ///
    /// The metrics hold no secrets or user data (labels are route
    /// templates, event and command names, never IDs), but they describe
    /// the bot's traffic in detail, so they are not served beyond the
    /// machine unless asked for. Turn this on when Prometheus scrapes the
    /// bot over a private network, such as a pod IP in Kubernetes or a
    /// container network, and keep the port unreachable from the internet.
    pub fn metrics_public(self) -> Self {
        self.metrics_public_if(true)
    }

    /// Serves `/metrics` beyond the machine like
    /// [`metrics_public`](Self::metrics_public) if `condition` is true and
    /// only on loopback (the default) if it is false. Use it when the
    /// deployment decides, such as in a container but not on a developer
    /// machine.
    pub fn metrics_public_if(mut self, condition: bool) -> Self {
        self.metrics_public = condition;
        self
    }

    /// Sends the client's metrics to `sink` as well, such as another
    /// metrics system's adapter: `rda::metrics::MetricsFacade` (feature
    /// `metrics-025`) for the `metrics` 0.25 facade.
    ///
    /// The client's own [registry](Client::metrics) stays in place and
    /// keeps serving `/metrics`; it passes every value it records on to
    /// `sink` (see [`Registry::with_forward`]). The gauges that describe
    /// the client's state (shard states, degraded modes, cache sizes, job
    /// queues, ...) are otherwise read only when `/metrics` is rendered,
    /// so with a sink the client also reads them every
    /// [`METRICS_COLLECT_INTERVAL`] while it runs, for push-based systems
    /// that never scrape.
    ///
    /// A later call replaces the sink. Without one, a client built after
    /// `rda::telemetry::init_with` with OTLP export (feature `otel-033`)
    /// sends its metrics there.
    ///
    /// [`Registry::with_forward`]: rda_base::metrics::Registry::with_forward
    ///
    /// ```
    /// # use rda::client::Client;
    /// # use rda_model::secret::Token;
    /// use rda::metrics::Registry;
    ///
    /// // Any `MetricsSink` works; here a second in-memory registry.
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .metrics_sink(Registry::new())
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn metrics_sink(mut self, sink: impl rda_base::metrics::MetricsSink) -> Self {
        self.metrics_sink = Some(Arc::new(sink));
        self
    }

    /// The presence (status and activities) the bot shows from the moment
    /// each shard connects; it goes out with IDENTIFY, so there is no
    /// moment without it. Without one, Discord shows the bot online with no
    /// activity. Change it later with [`Client::set_presence`]. A shard that
    /// resumes the session of an earlier run (`persist_sessions`) sends it
    /// right after the resume.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::client::{BotActivity, BotPresence, Client};
    /// use rda_model::secret::Token;
    ///
    /// let builder = Client::builder(Token::new("token").unwrap())
    ///     .presence(BotPresence::online().activity(BotActivity::listening("/help")));
    /// ```
    pub fn presence(mut self, presence: BotPresence) -> Self {
        self.presence = Some(presence);
        self
    }

    /// Requests the full member list of every guild that arrives without
    /// all of its members (off by default).
    ///
    /// Discord sends only some members in a guild's `GUILD_CREATE`: for a
    /// large guild only those online, with a role, a nickname or in voice;
    /// without the `GUILD_PRESENCES` intent only those in voice and the
    /// bot. With this on, the client sends a request for all members
    /// ([`MemberRequest::all`](crate::members::MemberRequest::all), with
    /// presences when the client has `GUILD_PRESENCES`) for each guild whose
    /// `GUILD_CREATE` holds fewer members than its member count, and for
    /// each guild restored over REST after its `GUILD_CREATE` was lost. The
    /// answers arrive as [`GuildMembersChunk`](crate::event::GuildMembersChunk)
    /// events and fill the cache, as far as its
    /// [member policy](rda_cache::CachePolicy::members) keeps members.
    ///
    /// The requests are paced so they never crowd out other gateway
    /// commands:
    ///
    /// - Each shard sends one request at a time, waits for its whole
    ///   answer (or its 10 second idle timeout), and starts the next one at
    ///   least a second later: at most half of the connection's outgoing
    ///   limit of 120 commands a minute, leaving the rest to presence,
    ///   voice and the bot's own member requests.
    /// - The full member list of a guild may be requested once every 30
    ///   seconds. A guild that is rate limited (by the client's own
    ///   limiter, or by a `RATE_LIMITED` event from Discord) waits and is
    ///   asked again when the wait is over; a guild whose full list the bot
    ///   requested itself is skipped.
    /// - A guild is asked for once per session. A request that fails or
    ///   times out is tried once more, then left until the next session.
    /// - While a shard is disconnected nothing is sent; a resumed session
    ///   goes on where it stopped (Discord replays the chunks that were
    ///   missed). A session resumed after a restart (`persist_sessions`)
    ///   goes on with the guilds whose restored members are fewer than the
    ///   guild has. A new session (`READY`) cancels the shard's requests and
    ///   empties its queue, because each guild's `GUILD_CREATE` arrives
    ///   again. A guild the bot leaves is dropped from the queue.
    ///
    /// Loading every member costs memory and startup time: a bot in many
    /// large guilds needs one answer per guild, each up to 1,000 members a
    /// chunk. Turn it on only when the bot needs every member cached (a
    /// member list, a search by name); for single members,
    /// [`Client::request_members`] or REST is cheaper. A worker that takes
    /// its events from an external source (`ClientBuilder::source`, with
    /// a broker feature) runs no shards and sends
    /// nothing.
    ///
    /// [`build`](Self::build) fails when this is on but the client lacks
    /// the privileged `GUILD_MEMBERS` intent, which every full member list
    /// request needs.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::client::Client;
    /// use rda_model::gateway::Intents;
    /// use rda_model::secret::Token;
    ///
    /// let builder = Client::builder(Token::new("token").unwrap())
    ///     .intents(Intents::GUILDS | Intents::GUILD_MEMBERS)
    ///     .chunk_guilds();
    /// ```
    pub fn chunk_guilds(self) -> Self {
        self.chunk_guilds_if(true)
    }

    /// [`chunk_guilds`](Self::chunk_guilds) if `condition` is true, such as a
    /// setting of the bot; off if it is false.
    pub fn chunk_guilds_if(mut self, condition: bool) -> Self {
        self.chunk_guilds = condition;
        self
    }

    /// How long the client waits at shutdown for what still runs: event and
    /// command handlers, jobs and task runs. What is not done then ends with
    /// the process, and [`Client::run`] returns an error.
    ///
    /// Without this setting it is 10 seconds, or longer when the
    /// [tasks](crate::tasks::Tasks::shutdown_grace) or a
    /// [job worker](crate::jobs::Worker::shutdown_grace) have a longer grace
    /// period: as long as they need. Set it to fix the time yourself, also to
    /// a shorter one, which then cuts them off.
    ///
    /// A process manager must wait longer than this before it kills the bot:
    /// after the handlers, the sessions are saved and the
    /// [`on_stopped`](Self::on_stopped) handlers run.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda_model::secret::Token;
    ///
    /// // `docker stop -t 45` and a command that may run for half a minute.
    /// let builder = Client::builder(Token::new("token").unwrap()).shutdown_grace(secs(30));
    /// ```
    pub fn shutdown_grace(mut self, grace: std::time::Duration) -> Self {
        self.shutdown_grace = Some(grace);
        self
    }

    /// Saves the gateway sessions on shutdown and resumes them at the next
    /// start, for deploys without lost events (feature `persist`). Needs a
    /// durable [`store`](Self::store); for one machine, a `LocalStore`
    /// file. See [`persist`](crate::persist) for how it works and
    /// [`Persistence`](crate::persist::Persistence) for the settings.
    ///
    /// [`build`](Self::build) fails if no store was given.
    #[cfg(feature = "persist")]
    pub fn persist_sessions(mut self, persistence: crate::persist::Persistence) -> Self {
        self.persistence = Some(persistence);
        self
    }

    /// Runs the client as a dry run: it connects to the gateway and runs
    /// its handlers on real events, its REST client sends every read, but
    /// every request that would change something on Discord is logged and
    /// fails with [`HttpError::DryRun`](rda_http::error::HttpError::DryRun)
    /// instead of being sent; see [`rda_http::dry_run`]. Interaction
    /// responses are sent unless `dry_run` blocks them too.
    ///
    /// The same mode can be chosen without code: `mode = "dry-run"` in
    /// `rda.toml`, `RDA_MODE=dry-run` or `--mode dry-run` (see
    /// [`Config::mode`](crate::config::Config::mode)); without a
    /// [configuration](Self::config), `RDA_MODE` is read directly. A dry
    /// run is hard to miss: the client logs a warning when it starts,
    /// health reports [`READ_ONLY`](crate::health::DegradedReasons::READ_ONLY)
    /// and `rda_dry_run` is `1`.
    ///
    /// [`build`](Self::build) fails when the configuration explicitly says
    /// `live`: two places disagreeing on whether the bot changes anything
    /// is refused rather than guessed. The command sync of a dry run only
    /// compares (it would be refused anyway).
    pub fn dry_run(mut self, dry_run: DryRun) -> Self {
        self.dry_run = Some(dry_run);
        self
    }

    /// Sends the client's REST requests through a REST proxy
    /// (`rda-proxy rest`), which owns the rate limits of every process
    /// that uses the bot token: the usual setup when several processes run
    /// one bot.
    ///
    /// The REST client [`run`](Client::run) builds then sends every request
    /// made with the bot token to the proxy, and does not rate limit them
    /// itself. Interaction callbacks and follow-ups still go straight to
    /// Discord, so replies keep working while the proxy is down. See
    /// [`HttpBuilder::rest_proxy`](rda_http::client::HttpBuilder::rest_proxy)
    /// for the details, and [`RestProxy`] for the proxy's secret and TLS.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda_http::proxy::{ProxySecret, RestProxy};
    ///
    /// # async fn run() -> rda::Result {
    /// let secret = std::fs::read_to_string("/run/secrets/rda-proxy").expect("the proxy secret");
    /// let secret = ProxySecret::new(secret).expect("a long enough secret");
    /// Client::from_env()?
    ///     .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10").secret(secret))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    /// With [`Client::run_with_http`] you build the REST client yourself;
    /// set the proxy on that [`HttpBuilder`](rda_http::client::HttpBuilder)
    /// instead (`run_with_http` refuses a client that has this setting, so
    /// the proxy is never silently skipped).
    pub fn rest_proxy(mut self, proxy: RestProxy) -> Self {
        self.rest_proxy = Some(proxy);
        self
    }

    /// Reaches Discord through the HTTP proxy of the machine's network,
    /// for a network that allows no direct connections to the internet.
    ///
    /// Usually there is nothing to call: without this setting the client
    /// uses the proxy of the environment, `HTTPS_PROXY` (or `ALL_PROXY`)
    /// with the exceptions of `NO_PROXY`, like `curl` does. Use it when the
    /// address comes from somewhere else, or with [`NetworkProxy::none`] to
    /// connect directly whatever the environment says.
    ///
    /// It is for the shards and for the REST client [`run`](Client::run)
    /// builds; with [`Client::run_with_http`] set it on that client's
    /// [`HttpBuilder`](rda_http::client::HttpBuilder::network_proxy) too.
    /// The proxy only sees which hosts the bot connects to, since TLS runs
    /// through it. A [REST proxy](Self::rest_proxy), Lavalink and other
    /// services with `http://` addresses are reached directly. Voice audio
    /// is UDP and cannot go through an HTTP proxy.
    ///
    /// ```no_run
    /// use rda::http::transport::NetworkProxy;
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> rda::Result {
    /// let proxy = NetworkProxy::new("http://proxy.example:3128").expect("a valid address");
    /// Client::from_env()?.network_proxy(proxy).run().await
    /// # }
    /// ```
    pub fn network_proxy(mut self, proxy: NetworkProxy) -> Self {
        self.network_proxy = Some(proxy);
        self
    }

    /// Records the client's traffic with `recorder` (feature `record`):
    /// every gateway dispatch the shards receive and, when the client
    /// builds its own REST client ([`Client::run`] and
    /// [`run_until`](Client::run_until)), every REST exchange, redacted,
    /// to the recorder's file. With
    /// [`run_with_http`](Client::run_with_http), wrap the transport of
    /// your REST client with
    /// [`Recorder::transport`](crate::record::Recorder::transport) to
    /// record its exchanges too. See [`record`](crate::record).
    ///
    /// The `rda_recording_active` gauge is `1` while it records.
    #[cfg(feature = "record")]
    pub fn record(mut self, recorder: crate::record::Recorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Connects a voice backend: while the client runs, it can send the
    /// bot's voice state on the right shard, and receives the bot's voice
    /// events before any handler queue; see [`voice`](crate::voice). Adds
    /// the `GUILD_VOICE_STATES` intent, which delivers the bot's voice
    /// states. A later call replaces the backend.
    pub fn voice_connector(mut self, connector: Arc<dyn crate::voice::VoiceConnector>) -> Self {
        self.voice = Some(connector);
        self.add_intents(Intents::GUILD_VOICE_STATES, "voice");
        self
    }

    /// Plays music through Lavalink (feature `lavalink`): connects
    /// `lavalink` as the [voice backend](Self::voice_connector) and
    /// provides it to handlers as `State<Lavalink>`. Its nodes connect
    /// once the first shard is ready. It reports its
    /// [metrics](crate::lavalink::Lavalink::attach_metrics) to the bot's
    /// registry unless it has a sink of its own. See the
    /// [`lavalink`](crate::lavalink) crate for joining channels and
    /// playing tracks.
    #[cfg(feature = "lavalink")]
    pub fn lavalink(self, lavalink: crate::lavalink::Lavalink) -> Self {
        let connector = Arc::new(lavalink.clone());
        self.state(lavalink).voice_connector(connector)
    }

    /// Joins voice channels and plays audio itself, without Lavalink
    /// (feature `voice`): connects `voice` as the
    /// [voice backend](Self::voice_connector) and provides it to handlers
    /// as `State<Voice>`. See [`Voice`](crate::voice::Voice) for joining a
    /// channel and playing tracks. When the client runs, the manager's
    /// metrics (`rda_voice_*`) go to the client's registry and its
    /// `/metrics` endpoint, unless the manager was built with a sink of its
    /// own.
    ///
    /// Lower-level equivalent:
    /// `.voice_connector(Arc::new(voice.clone())).state(voice)`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::voice::Voice;
    ///
    /// # fn main() -> Result {
    /// let client = Client::from_env()?.voice(Voice::new()).build()?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "voice")]
    pub fn voice(self, voice: crate::voice::Voice) -> Self {
        let connector = Arc::new(voice.clone());
        self.state(voice).voice_connector(connector)
    }

    /// Uses `config` (usually from [`Config::load`]) for the client's
    /// settings, and keeps it live: on every
    /// [`Reload`](crate::event::Reload) the client reads it again before
    /// the `Reload` handlers run, and hands it to
    /// [`ConfigWatch`](crate::config::ConfigWatch)es
    /// ([`Client::config_watch`], or `State<ConfigWatch>` in handlers).
    ///
    /// From the configuration the client takes:
    ///
    /// - the [dev guild](Self::dev_guild), unless one is set in code (the
    ///   code wins); the configuration's own sources (`rda.toml`,
    ///   `RDA_DEV_GUILD`, `--dev-guild`) decide its value,
    /// - the [`ShardRange`](crate::config::ShardRange) to run, unless one is
    ///   set in code with [`shards`](Self::shards): a full range such as
    ///   `0..4/4` fixes the shard count instead of the count Discord
    ///   recommends, a partial one such as `0..2/4` runs part of the
    ///   shards (see [`shards`](Self::shards)),
    /// - the [`Mode`](crate::config::Mode), when it sets one: `dry-run`
    ///   makes the client a [dry run](Self::dry_run), and `live` together
    ///   with a dry run asked for in code is an error of
    ///   [`build`](Self::build).
    ///
    /// The token is given to [`Client::builder`] (`config.token()?`).
    /// The token, the shards and RDA's other settings do not change while
    /// the client runs; a reload that changes them logs a warning and they
    /// apply at the next start.
    ///
    /// [`Config::load`]: crate::config::Config::load
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::Config;
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> rda::Result {
    /// let config = Config::load()?;
    /// Client::builder(config.token()?)
    ///     .config(config)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn config(mut self, config: crate::config::Config) -> Self {
        self.config = Some(config);
        self
    }

    /// Runs only the shards in `range` (of `range.total()` shards), so that
    /// several processes together run all of the bot's shards; a full
    /// range runs every shard with a fixed shard count. Overrides the
    /// shards of a [configuration](Self::config).
    ///
    /// The processes must pace IDENTIFY together: give them a
    /// [store](Self::store) on Redis (`Store::redis`, feature `redis`),
    /// which brings a shared identify queue, or a shared
    /// [`identify_queue`](Self::identify_queue). Without either, each
    /// process paces only its own shards and may exceed Discord's identify
    /// limit when they start at the same time. With
    /// [`persist_sessions`] on a shared store,
    /// each shard's session lease also keeps two processes from running
    /// the same shard: the second waits until the first releases it.
    ///
    /// When the client starts it checks the range against the bot's
    /// `max_concurrency` and fails if it does not own whole identify
    /// buckets ([`ShardRange::is_aligned`](crate::config::ShardRange::is_aligned)).
    ///
    /// Events without a guild (direct messages, entitlements) arrive on
    /// shard 0 only, so only the process running shard 0 receives them.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::ShardRange;
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token, ordinal: u32) -> rda::Result {
    /// // 64 shards, 16 per process: process 2 runs shards 32..48.
    /// Client::builder(token)
    ///     .shards(ShardRange::from_ordinal(ordinal, 16, 64)?)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    #[cfg_attr(
        feature = "persist",
        doc = "[`persist_sessions`]: Self::persist_sessions"
    )]
    #[cfg_attr(
        not(feature = "persist"),
        doc = "[`persist_sessions`]: crate#feature-flags"
    )]
    pub fn shards(mut self, range: crate::config::ShardRange) -> Self {
        self.shards = Some(range);
        self
    }

    /// Declares the shard number Discord assigned the bot when it moved it
    /// to large bot sharding (it is in the system DM and email about the
    /// move): the total shard count must be a multiple of it, or Discord
    /// closes every connection with close code 4010 (invalid shard).
    ///
    /// [`build`](Self::build) refuses a [shard range](Self::shards) (set
    /// here or in the configuration) whose total is not a multiple, and
    /// [`Client::run`] refuses to start when the shard count Discord
    /// recommends is not one either, which means the declared number is
    /// wrong. A bot without large bot sharding does not need this.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::ShardRange;
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// // Assigned 16: 128 shards are fine, 120 would be refused.
    /// Client::builder(token)
    ///     .shard_multiple(16)
    ///     .shards(ShardRange::new(0, 32, 128)?)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn shard_multiple(mut self, multiple: u32) -> Self {
        self.shard_multiple = Some(multiple);
        self
    }

    /// Whether the client reshards on its own when Discord requires more
    /// shards (default on).
    ///
    /// Discord closes a shard with close code 4011 (sharding required)
    /// when the bot has grown into more guilds than its shard count
    /// allows. With automatic sharding (no [shard range](Self::shards)),
    /// the client then starts a new generation of shards with the count
    /// Discord now recommends next to the running ones, and cuts over once
    /// every new shard is connected:
    ///
    /// - No event is lost: the old shards keep delivering until the cut-over,
    ///   and the processing of what they received finishes after it.
    /// - No event is handled twice: while both generations run, a dispatch
    ///   is handled once, from whichever generation delivered it first (by
    ///   its event name and payload, for 30 seconds after the cut-over).
    /// - Events of one guild may arrive from both generations around the
    ///   cut-over, so one can overtake an earlier one by the lag between the
    ///   two connections.
    /// - Commands (presence, member requests, voice) go to the new shards
    ///   after the cut-over; health reports and shard-affine jobs follow the
    ///   new shard count.
    ///
    /// The guilds of the shard that was closed receive no events until the
    /// new generation is connected. The new shards identify at the pace of
    /// the identify queue, so the cut-over of a large bot takes a while.
    ///
    /// With a shard range (shards split across processes) and a
    /// [store](Self::store) the processes share (Redis, PostgreSQL), the
    /// processes reshard together instead: the one whose shard got 4011
    /// asks for a new shard generation in the store, every process starts
    /// its range scaled to the new count with the new shards' events
    /// withheld from handlers, and all of them cut over once every new
    /// shard of every process is connected. Each keeps its old shards for
    /// five seconds after it saw the cut-over, so an event of that moment
    /// may reach the handlers of two processes. A process started later
    /// scales its configured range to the current generation by itself.
    /// Persisted sessions (`persist`) are kept per shard generation there:
    /// a restart resumes the sessions of the generation the bot runs.
    ///
    /// Persisted sessions work with automatic sharding too: after the
    /// cut-over the sessions of the new shards are the ones saved at
    /// shutdown (see the `persist` module).
    ///
    /// With a shard range and no shared store, 4011 stays fatal:
    /// [`Client::run`] returns an error, and the processes must be
    /// restarted with the new shard count. Turn this off to get that
    /// behaviour always; a client without a shard range then only needs a
    /// restart, which reads the count again, so `#[rda::main]` exits with
    /// code 75 (try again) instead of 78.
    pub fn auto_reshard(mut self, enabled: bool) -> Self {
        self.auto_reshard = enabled;
        self
    }

    /// Lets the shards identify all at once even when that uses the
    /// reserve of the daily session start limit.
    ///
    /// Every IDENTIFY uses one of the bot's daily session starts
    /// (`session_start_limit` of `GET /gateway/bot`); running out makes
    /// Discord end every session and reset the bot token. The client counts
    /// the starts and keeps a reserve of `max(5, 2% of the shard count)`
    /// for single shards that have to identify again. Without this option,
    /// a startup, a new generation of shards or a recovery after an outage
    /// that would dig into the reserve stops the client with an error
    /// saying when the limit resets. Turn it on only when you know the
    /// limit will last, for example for one deployment right after it
    /// reset.
    pub fn allow_mass_identify(self) -> Self {
        self.allow_mass_identify_if(true)
    }

    /// Lets the shards use the reserve like
    /// [`allow_mass_identify`](Self::allow_mass_identify) if `condition` is
    /// true and keeps the reserve (the default) if it is false. Use it
    /// when an operator decides for one deployment, for example through
    /// an environment variable.
    pub fn allow_mass_identify_if(mut self, condition: bool) -> Self {
        self.allow_mass_identify = condition;
        self
    }

    /// Keeps `reserve` daily session starts for single shards instead of
    /// the default `max(5, 2% of the shard count)`.
    ///
    /// The reserve is what a startup, a new generation of shards or a
    /// recovery after an outage may not use (see
    /// [`allow_mass_identify`](Self::allow_mass_identify)); a single shard
    /// that has to identify again may. Raise it when several processes
    /// run shard ranges of one bot and may start at the same moment: each
    /// counts only its own starts until it reads the limit again. Lower it
    /// only for a small bot that restarts all its shards many times a day.
    /// A reserve of 0 lets every start be used, like
    /// [`allow_mass_identify`](Self::allow_mass_identify). The value stays
    /// when the client reshards.
    pub fn session_start_reserve(mut self, reserve: u32) -> Self {
        self.session_start_reserve = Some(reserve);
        self
    }

    /// How long the client keeps trying to start while Discord cannot be
    /// reached or answers with server errors. The default is 10 minutes.
    ///
    /// Before the first shard connects, the client reads the application,
    /// syncs the commands and reads the gateway URL. When one of these
    /// requests fails for a reason that may pass (no connection, a timeout,
    /// a `5xx` status, a rate limit), it is repeated after a wait that grows
    /// from about a second to a minute, with a warning each time. The
    /// [health](crate::health) state stays `Starting` meanwhile, and a stop
    /// signal ends the wait. After `limit`, counted from the start of the
    /// run, [`Client::run`] returns the last error, so the program exits
    /// and whatever watches it takes notice.
    ///
    /// Errors that a repeat does not change (a rejected token, a missing
    /// intent, a refused command list) are returned at once. Pass
    /// [`Duration::ZERO`] to return every error at once, for example in a
    /// deployment check. Raise it where nothing restarts the bot.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// Client::builder(token)
    ///     .start_retry_limit(Duration::from_secs(3600))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn start_retry_limit(mut self, limit: Duration) -> Self {
        self.start_retry_limit = limit;
        self
    }

    /// Paces IDENTIFY with `queue` instead of the [store](Self::store)'s
    /// shared queue or the in-memory one. Use it to share one queue between
    /// processes through a backend of your own, or to give a
    /// [`RedisIdentifyQueue`] settings the store does not use.
    ///
    /// The queue grants one identify per bucket
    /// ([`IdentifyRequest::bucket`](rda_store::identify::IdentifyRequest::bucket))
    /// every five seconds; resumes skip it.
    ///
    /// [`RedisIdentifyQueue`]: https://docs.rs/rda-redis/latest/rda_redis/struct.RedisIdentifyQueue.html
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::prelude::*;
    /// use rda::time::RealClock;
    /// use rda_store::identify::MemoryIdentifyQueue;
    ///
    /// # fn build(token: rda::model::secret::Token) {
    /// // Two clients of one bot in this process take turns.
    /// let queue = Arc::new(MemoryIdentifyQueue::new(Arc::new(RealClock::new())));
    /// let client = Client::builder(token).identify_queue(queue).build();
    /// # }
    /// ```
    pub fn identify_queue(mut self, queue: Arc<dyn IdentifyQueue>) -> Self {
        self.identify_queue = Some(queue);
        self
    }

    /// The time now, by the client's clock.
    pub(crate) fn now(&self) -> rda_model::timestamp::Timestamp {
        rda_model::timestamp::Timestamp::from_wall(self.clock.wall())
            .expect("the clock is within the years 0000 to 9999")
    }

    /// Uses `clock` for all timing (tests pass a test clock).
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.router = self.router.with_clock(Arc::clone(&clock));
        self.clock = clock;
        self.real_clock = None;
        self
    }

    /// Builds the client and runs it until Ctrl-C; see [`Client::run`].
    ///
    /// # Errors
    ///
    /// The [`BuildError`] (as an internal error) or any error of
    /// [`Client::run`].
    pub async fn run(self) -> Result {
        self.build()?.run().await
    }

    /// Checks the whole setup and builds the client.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] listing every problem found:
    ///
    /// - Commands: a definition Discord would reject, two of the same kind
    ///   with the same name, or more than Discord allows. For the prefix
    ///   form also a name or alias used twice, or one with a space in it.
    ///   A missing Message Content intent is only a warning in the log,
    ///   because direct messages and mentions work without it.
    /// - Components and modals: two templates where one prefix starts the
    ///   other, so one would take the other's clicks, or a prefix starting
    ///   with `v:`, which the in-memory [Views](crate::interaction::view)
    ///   keep for themselves. Persistent Views and flows need what their
    ///   docs name, such as a store and a signing secret.
    /// - [Plugins](Self::plugin): one whose setup failed, one added twice,
    ///   or a missing dependency.
    /// - [Job functions](Self::jobs) or saved sessions without a store.
    /// - Sharding: a [`shard_multiple`](Self::shard_multiple) of 0 or one
    ///   that does not divide the shard count, or a shard range together
    ///   with an event source.
    /// - Mode: a `RDA_MODE` that is no mode, or `live` together with
    ///   [`dry_run`](Self::dry_run).
    /// - [`chunk_guilds`](Self::chunk_guilds) without the `GUILD_MEMBERS`
    ///   intent.
    #[cfg_attr(not(feature = "i18n"), allow(unused_mut))]
    pub fn build(mut self) -> Result<Client, BuildError> {
        let mut problems = Vec::new();
        // Without a declared type a handler gets an empty one, not an error.
        if !self
            .router
            .states()
            .contains(std::any::TypeId::of::<crate::config::GuildConfigs>())
        {
            self.add_state(crate::config::GuildConfigs::new());
        }
        self.router.apply_extensions(&mut problems);
        #[cfg(feature = "i18n")]
        {
            // The bot's own texts win over those of its plugins.
            let mut sets = std::mem::take(&mut self.registered.locales);
            if let Some(own) = self.locales.take() {
                sets.insert(0, Arc::new(own));
            }
            if let Some(locales) = crate::i18n::Locales::joined(sets) {
                self.router.map_specs(|spec| locales.localize(spec));
                self.router = self.router.state(locales);
            }
        }
        problems.append(&mut self.registered.problems);
        self.bind_jobs(&mut problems);
        check_commands(&self.router, &mut problems);
        check_guild_commands(&self.router, &mut problems);
        self.bind_tasks();
        self.bind_expiry();
        check_prefixes("component", &self.components, &mut problems);
        check_prefixes("modal", &self.modals, &mut problems);
        check_view_prefixes(&self.router, &mut problems);
        #[cfg(any(feature = "gateway", feature = "flows"))]
        self.add_views_signer(&mut problems);
        #[cfg(feature = "gateway")]
        crate::interaction::persistent::check(&self.router, &self.components, &mut problems);
        #[cfg(feature = "flows")]
        crate::flow::check(&self.router.states(), &self.components, &mut problems);
        crate::plugin::check(
            &self.plugins,
            &crate::plugin::Given {
                states: self.router.states(),
                #[cfg(feature = "cache")]
                cache: self.cache.clone(),
            },
            &mut problems,
        );
        self.registered.log_notes();
        let shards = self
            .shards
            .or_else(|| self.config.as_ref().and_then(crate::config::Config::shards));
        match (self.shard_multiple, shards) {
            (Some(0), _) => problems.push(
                "`shard_multiple` is 0; set the shard number Discord assigned the bot for large \
                 bot sharding, or leave it out"
                    .to_owned(),
            ),
            (Some(multiple), Some(range)) if range.total() % multiple != 0 => {
                problems.push(shard_multiple_problem(range.total(), multiple));
            }
            _ => {}
        }
        if self.source.is_some() && shards.is_some() {
            problems.push(
                "a client with an event `source` runs no shards; remove the shard range (from \
                 `shards(..)` or the configuration)"
                    .to_owned(),
            );
        }
        let configured_mode = match &self.config {
            Some(config) => Ok(config.mode()),
            None => mode_from_env(),
        };
        let dry_run = match (self.dry_run, configured_mode) {
            (_, Err(problem)) => {
                problems.push(problem);
                None
            }
            (Some(_), Ok(Some(crate::config::Mode::Live))) => {
                problems.push(
                    "the code asks for a dry run (`dry_run(..)`) but the configuration sets \
                     `mode` (or `RDA_MODE`) to `live`; remove one of them so the mode is \
                     unambiguous"
                        .to_owned(),
                );
                None
            }
            (Some(dry_run), _) => Some(dry_run),
            (None, Ok(Some(crate::config::Mode::DryRun))) => Some(DryRun::new()),
            (None, Ok(_)) => None,
        };
        #[cfg(feature = "persist")]
        if self.persistence.is_some() && self.router.states().get::<crate::store::Store>().is_err()
        {
            problems.push(
                "`persist_sessions` needs a store to save the sessions in; add one with \
                 `store(..)`, for example on a `LocalStore` file"
                    .to_owned(),
            );
        }
        #[cfg(feature = "gateway")]
        if let Ok(store) = self.router.states().get::<crate::store::Store>() {
            store.note_toggleable(self.router.toggleable_plugins());
        }
        self.router = crate::plugin::provide_toggles(self.router);
        self.events.settle(&self.router);
        let command_ids = CommandIds::default();
        let shard_handles = Arc::new(std::sync::Mutex::new(Vec::new()));
        let presences = presence::Presences::new(Arc::clone(&shard_handles));
        let router = self
            .router
            .state(crate::event::EventWaiters::new(Arc::clone(&self.clock)))
            .state(command_ids.clone())
            .state(crate::shards::Shards::new(Arc::clone(&shard_handles)))
            .state(presences.clone())
            .state(self.owners.clone());
        let clock = router.clock();
        let router = match router.states().get::<crate::event::EventWaiters>() {
            Ok(waiters) => router.state(crate::members::MemberSource {
                requests: crate::members::MemberRequests::default(),
                waiters: waiters.0,
                shards: Arc::clone(&shard_handles),
                intents: std::sync::OnceLock::new(),
                clock,
            }),
            Err(_) => router,
        };
        // Task and job contexts get only the shared values; this lets
        // them run the outgoing middleware like the handler contexts.
        let outgoing = router.middleware_chain::<crate::middleware::point::Outgoing>();
        let router = router.state(crate::middleware::OutgoingMiddleware(outgoing));
        let config = self.config.take().map(crate::config::LiveConfig::new);
        let router = match &config {
            Some(config) => router.state(config.watch()),
            None => router,
        };
        // The builder never reads the environment for the dev guild:
        // `Client::from_env` and the configuration have already done so.
        let dev_guild = self.dev_guild.or_else(|| {
            config
                .as_ref()
                .and_then(|config| config.current().dev_guild())
        });
        for method in &self.replaced {
            tracing::warn!(
                "`{method}` was set more than once; the client has one such handler, and only the \
                 last one runs"
            );
        }
        if let Some(guild) = dev_guild.filter(|_| cfg!(debug_assertions)) {
            router.add_dev_guild(guild);
        }
        let wants_messages = self
            .events
            .handles(rda_model::gateway::EventKind::MessageCreate);
        #[cfg(feature = "cache")]
        let cache_intents = cache_intents(
            self.cache.as_ref(),
            self.intents | self.listened | self.events.intents(),
        );
        #[cfg(not(feature = "cache"))]
        let cache_intents = Intents::empty();
        #[cfg(feature = "cache")]
        for note in old_value_notes(&self.events, self.cache.as_ref()) {
            tracing::info!("{note}");
        }
        #[cfg(feature = "cache")]
        if let Some(warning) = own_member_warning(self.cache.as_ref()) {
            tracing::warn!("{warning}");
        }
        #[cfg(feature = "cache")]
        let cache = self
            .cache
            .map(|policy| Arc::new(rda_cache::Cache::with_policy(policy)));
        #[cfg(feature = "cache")]
        let router = match &cache {
            Some(cache) => router.state(Arc::clone(cache)),
            None => router,
        };
        #[cfg(feature = "cache")]
        let router = match &cache {
            Some(cache) if self.preflight => {
                router.state(crate::helpers::preflight::Preflighter::new(
                    Arc::clone(cache),
                    Arc::clone(&self.clock),
                ))
            }
            _ => router,
        };
        add_prefix_dispatch(
            &mut self.events,
            self.prefix.take(),
            self.intents | self.listened,
            &router,
            &mut problems,
        );
        // Every plugin has added its values by now, and the client its own.
        for warning in router
            .missing_states()
            .into_iter()
            .chain(self.events.missing_states(&router.states()))
        {
            tracing::warn!("{warning}");
        }
        let wanted = self.intents | self.listened | self.events.intents() | cache_intents;
        let intents = wanted - self.left_out;
        if let Some(warning) = hidden_text_warning(wants_messages, intents) {
            tracing::warn!("{warning}");
        }
        let mut intent_sources = intent_sources::IntentSources::default();
        intent_sources.add(self.intents, "`intents(..)`");
        intent_sources.extend(&self.listened_by);
        intent_sources.extend(self.events.intent_sources());
        if self.chunk_guilds && !intents.contains(Intents::GUILD_MEMBERS) {
            problems.push(
                "`chunk_guilds` requests every guild's full member list, which needs the \
                 privileged GUILD_MEMBERS intent; add it with `intents(..)` (and enable it in \
                 the Developer Portal) or turn `chunk_guilds` off"
                    .to_owned(),
            );
        }
        if !problems.is_empty() {
            return Err(BuildError::new(problems));
        }
        if let Ok(waiters) = router.states().get::<crate::event::EventWaiters>() {
            waiters.set_intents(intents);
        }
        #[cfg(feature = "cache")]
        if let Ok(preflighter) = router
            .states()
            .get::<crate::helpers::preflight::Preflighter>()
        {
            preflighter.set_member_updates(intents.contains(Intents::GUILD_MEMBERS));
        }
        if let Ok(members) = router.states().get::<crate::members::MemberSource>() {
            let _ = members.intents.set(intents);
        }
        let health = Arc::new(HealthMonitor::new(Arc::clone(&self.clock)));
        if let Ok(shards) = router.states().get::<crate::shards::Shards>() {
            shards.watch(&health);
        }
        let clock_skew = ClockSkewTracker::new(Arc::clone(&self.clock));
        Ok(Client {
            inner: Arc::new(Inner {
                token: self.token,
                clock: self.clock,
                real_clock: self.real_clock,
                watching: std::sync::atomic::AtomicBool::new(false),
                commands: router.specs().to_vec(),
                events: Arc::new(Dispatcher::new(
                    self.events.clone(),
                    router.states(),
                    self.include_own_messages,
                    router.middleware_chain(),
                    router.middleware_chain(),
                )),
                router: Arc::new(router),
                event_handler_timeout: self.event_handler_timeout,
                max_concurrent_handlers: self.max_concurrent_handlers,
                max_concurrent_interactions: self.max_concurrent_interactions,
                on_stopped: self.on_stopped,
                intents,
                intent_sources,
                dev_guild,
                shard_range: shards,
                shard_multiple: self.shard_multiple,
                auto_reshard: self.auto_reshard,
                allow_mass_identify: self.allow_mass_identify,
                session_start_reserve: self.session_start_reserve,
                start_retry_limit: self.start_retry_limit,
                identify_queue: self.identify_queue,
                source: self.source,
                #[cfg(feature = "redis-broker")]
                claim_link: self.claim_link,
                #[cfg(feature = "record")]
                recorder: self.recorder,
                dry_run,
                rest_proxy: self.rest_proxy,
                network_proxy: self.network_proxy,
                config,
                allow_mass_delete: self.allow_mass_delete,
                clear_commands_if_none: self.clear_commands_if_none,
                command_sync: self.command_sync,
                dev_mode: self.dev_mode,
                strict_accessibility: self.strict_accessibility,
                health,
                health_address: self.health_address,
                metrics: metrics::ClientMetrics::new(
                    self.metrics_public,
                    self.metrics_sink.or_else(metrics::telemetry_sink),
                ),
                owners: self.owners,
                capabilities: std::sync::Mutex::new(None),
                clock_skew,
                parse_pool: std::sync::Mutex::new(None),
                lost_guild_creates: Arc::default(),
                command_ids,
                shards: shard_handles,
                watch: std::sync::OnceLock::new(),
                presence: self.presence,
                presences,
                chunk_guilds: self.chunk_guilds,
                shutdown_grace: self.shutdown_grace,
                shutdown: Cancellation::new(),
                reloads: tokio::sync::watch::Sender::new(0),
                #[cfg(feature = "persist")]
                persistence: self.persistence,
                voice: self.voice,
                #[cfg(feature = "cache")]
                cache,
                #[cfg(feature = "cache")]
                cache_refresh: self.cache_refresh,
            }),
        })
    }
}

/// Starts the automatic member requests of
/// [`ClientBuilder::chunk_guilds`]: returns `inner_dispatch` behind the
/// observer that feeds them, and the sender for what the observer does not
/// see.
fn start_chunking(
    inner: &Arc<Inner>,
    inner_dispatch: Arc<dyn rda_gateway::dispatch::Dispatch>,
    tracker: &TaskTracker,
    cancel: &Cancellation,
) -> (
    Arc<dyn rda_gateway::dispatch::Dispatch>,
    mpsc::UnboundedSender<(u32, crate::members::auto::Notice)>,
) {
    use crate::members::auto;

    let (notices, received) = mpsc::unbounded_channel();
    let client = Arc::downgrade(inner);
    let fetch: auto::Fetch = Arc::new(move |guild| {
        let client = client.clone();
        Box::pin(async move {
            let Some(inner) = client.upgrade() else {
                return auto::Attempt::Skip;
            };
            let presences = inner.intents.contains(Intents::GUILD_PRESENCES);
            let request = crate::members::MemberRequest::all(guild).presences_if(presences);
            auto::Attempt::of(Client { inner }.request_members(request).await)
        })
    });
    let client = Arc::downgrade(inner);
    let restored: auto::Restored = Arc::new(move |shard| {
        client
            .upgrade()
            .map(|inner| lacking_members(&inner, shard))
            .unwrap_or_default()
    });
    let spawner = tracker.clone();
    let stop = cancel.clone();
    let clock = Arc::clone(&inner.clock);
    let _ = tracker.spawn(async move {
        let workers = spawner.clone();
        let spawn = move |worker: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>| {
            let _ = workers.spawn(worker);
        };
        auto::coordinate(received, fetch, restored, clock, spawn, stop.cancelled()).await;
    });
    let observed = Arc::new(auto::Observed {
        notices: notices.clone(),
        inner: inner_dispatch,
    });
    (observed, notices)
}

/// Whether the cache holds fewer members of `guild` than the guild has;
/// `None` when it cannot tell, because there is no cache or its policy
/// leaves members out.
#[cfg(not(feature = "cache"))]
fn lacks_members(_: &Inner, _: GuildId) -> Option<bool> {
    None
}

/// Whether the cache holds fewer members of `guild` than the guild has;
/// `None` when it cannot tell, because there is no cache or its policy
/// leaves members out.
#[cfg(feature = "cache")]
fn lacks_members(inner: &Inner, guild: GuildId) -> Option<bool> {
    let cache = inner
        .cache
        .as_ref()
        .filter(|cache| cache.policy().members.keeps_everyone())?;
    let guild = cache.guild(guild)?;
    let cached = u64::try_from(guild.members().len()).unwrap_or(u64::MAX);
    guild.member_count().map(|count| cached < count)
}

/// The guilds of `shard` whose cached members are fewer than the guild has.
/// Without a cache nothing is known to be missing.
#[cfg(not(feature = "cache"))]
fn lacking_members(_: &Inner, _: u32) -> Vec<GuildId> {
    Vec::new()
}

/// The guilds of `shard` whose cached members are fewer than the guild has,
/// if the cache keeps every member.
#[cfg(feature = "cache")]
fn lacking_members(inner: &Inner, shard: u32) -> Vec<GuildId> {
    use rda_cache::GuildCacheState;

    // Fewer members say nothing when the policy leaves some out.
    let Some(cache) = inner
        .cache
        .as_ref()
        .filter(|cache| cache.policy().members.keeps_everyone())
    else {
        return Vec::new();
    };
    let shards = inner.shards.lock().map_or_else(
        |poisoned| poisoned.into_inner().len(),
        |shards| shards.len(),
    );
    let Some(total) = u32::try_from(shards)
        .ok()
        .and_then(std::num::NonZeroU32::new)
    else {
        return Vec::new();
    };
    let mut guilds = cache.guilds_in_state(GuildCacheState::Ready);
    guilds.extend(cache.guilds_in_state(GuildCacheState::Partial));
    guilds.retain(|id| id.shard_id(total) == shard && lacks_members(inner, *id) == Some(true));
    guilds
}

/// The intents the cache `policy` needs that the client adds: all but the
/// privileged ones, which must be asked for explicitly. Warns about each
/// privileged one the policy needs that `requested` lacks.
#[cfg(feature = "cache")]
fn cache_intents(policy: Option<&rda_cache::CachePolicy>, requested: Intents) -> Intents {
    let Some(policy) = policy else {
        return Intents::empty();
    };
    let required = policy.required_intents();
    let missing = required & Intents::PRIVILEGED & !requested;
    for (name, intent) in missing.iter_names() {
        if let Some(gap) = privileged_cache_gap(intent) {
            tracing::warn!(
                intent = name,
                "the cache policy keeps data that needs the privileged intent {name}, which \
                 the client does not ask for, so that data is incomplete: {gap}; add it with \
                 `intents(..)` (and enable it in the Developer Portal) or turn the resources off \
                 in the cache policy"
            );
        }
    }
    required - Intents::PRIVILEGED
}

/// A note for each kind of event that has a handler but whose `old` value
/// the cache `policy` never keeps, so it is always `None`: a handler that
/// compares old and new would silently see no change. Logged at INFO, since
/// most such handlers never read `old`. With the cache turned off there is
/// no note: that choice was explicit.
#[cfg(feature = "cache")]
fn old_value_notes(events: &Handlers, policy: Option<&rda_cache::CachePolicy>) -> Vec<String> {
    use rda_model::gateway::EventKind;

    let Some(policy) = policy else {
        return Vec::new();
    };
    // Per cache resource: the events whose old value it holds, whether
    // the policy leaves it out, and how to turn it on.
    type Gap<'a> = (&'a [(&'a str, EventKind)], bool, &'a str);
    let gaps: [Gap<'_>; 3] = [
        (
            &[
                ("MessageUpdate", EventKind::MessageUpdate),
                ("MessageDelete", EventKind::MessageDelete),
                ("MessageDeleteBulk", EventKind::MessageDeleteBulk),
                ("ReactionRemove", EventKind::MessageReactionRemove),
                ("ReactionRemoveAll", EventKind::MessageReactionRemoveAll),
                ("ReactionRemoveEmoji", EventKind::MessageReactionRemoveEmoji),
            ],
            policy.messages.is_none(),
            "the message cache is off; turn it on with `CachePolicy::messages(..)`, for example \
             `CachePolicy::default().messages(Lru(1000))`",
        ),
        (
            &[
                ("GuildMemberUpdate", EventKind::GuildMemberUpdate),
                ("GuildMemberRemove", EventKind::GuildMemberRemove),
                ("GuildBanAdd", EventKind::GuildBanAdd),
            ],
            !policy.members.keeps_other_members(),
            "the member policy keeps only the bot's own membership; keep more members with \
             `CachePolicy::members(..)`, for example `MemberPolicy::all()`",
        ),
        (
            &[("VoiceStateUpdate", EventKind::VoiceStateUpdate)],
            !policy.voice_states,
            "voice states are not cached (only the bot's own); turn them on with \
             `CachePolicy::voice_states(true)`",
        ),
    ];
    let mut notes = Vec::new();
    for (kinds, missing, fix) in gaps {
        let handled = kinds.iter().filter(|(_, kind)| events.handles(*kind));
        let handled: Vec<_> = handled.map(|(name, _)| format!("`{name}`")).collect();
        if missing && !handled.is_empty() {
            notes.push(format!(
                "`old` is always None in the handlers of {}: {fix}",
                handled.join(", ")
            ));
        }
    }
    notes
}

/// A warning for a cache `policy` that keeps some members but not the
/// bot's own, on which every permission check of the cache rests: an easy
/// mistake, as `CachePolicy::members` replaces the default policy. A policy
/// that keeps no members at all was chosen on purpose.
#[cfg(feature = "cache")]
fn own_member_warning(policy: Option<&rda_cache::CachePolicy>) -> Option<&'static str> {
    let members = &policy?.members;
    (members.keeps_other_members() && !members.keeps_own_member()).then_some(
        "the member policy of the cache does not keep the bot's own membership, so permission \
         checks (`bannable`, preflight checks, `current_permissions_in`) cannot answer; add it \
         with `MemberPolicy::own().or(..)`",
    )
}

/// What the cache misses without the privileged `intent`: which of its
/// data still arrives and which does not.
// discord: developers/events/gateway.mdx ("List of Intents", "Caveats") and
// developers/events/gateway-events.mdx (Guild Create, Thread Members Update):
// without GUILD_MEMBERS only the bot's own thread membership changes are
// sent; without GUILD_PRESENCES, GUILD_CREATE carries only the bot and
// members in voice channels.
#[cfg(feature = "cache")]
fn privileged_cache_gap(intent: Intents) -> Option<&'static str> {
    if intent == Intents::GUILD_MEMBERS {
        Some(
            "no member add, update or remove events arrive, so the cached members are only the \
             bot and those other events carry (such as members in voice channels), and thread \
             member lists only track the bot's own membership",
        )
    } else if intent == Intents::GUILD_PRESENCES {
        Some(
            "no presence updates arrive, and a guild becoming available carries the presences \
             of the bot and of members in voice channels only, so the cached presences cover \
             those few and go stale",
        )
    } else {
        None
    }
}

/// A warning for a bot with a `MessageCreate` handler that gets the
/// messages of servers without their text: a common reason why "nothing
/// happens". A bot that reads only direct messages, for which Discord always
/// sends the text, gets none.
// discord: developers/events/gateway.mdx, "Message Content Intent".
fn hidden_text_warning(wants_messages: bool, intents: Intents) -> Option<&'static str> {
    (wants_messages
        && intents.contains(Intents::GUILD_MESSAGES)
        && !intents.contains(Intents::MESSAGE_CONTENT))
    .then_some(
        "a `MessageCreate` handler is registered, but the MESSAGE_CONTENT intent is off: \
         `content`, embeds, attachments and components are empty for messages in servers that \
         do not mention the bot; if you read them, add \
         `.intents(Intents::MESSAGE_CONTENT)` and turn the intent on in the Developer Portal",
    )
}

/// Routes messages to the prefix commands of `router`, if it has any: a
/// `MESSAGE_CREATE` handler, a `READY` handler for the bot's and the
/// application's IDs (for mentions, to skip its own messages and to read
/// command permission overwrites), and an
/// `APPLICATION_COMMAND_PERMISSIONS_UPDATE` handler that drops stale
/// overwrites. What is wrong with the setup is added to `problems`.
fn add_prefix_dispatch(
    events: &mut Handlers,
    config: Option<crate::interaction::prefix::PrefixConfig>,
    intents: Intents,
    router: &Router,
    problems: &mut Vec<String>,
) {
    if router.prefix_routes().is_empty() {
        return;
    }
    let config = config.unwrap_or_default();
    let known = problems.len();
    let dispatch = crate::interaction::prefix::PrefixDispatch::new(config, router, problems);
    if problems.len() > known {
        return;
    }
    if dispatch.uses_prefixes() && !intents.contains(Intents::MESSAGE_CONTENT) {
        // discord: developers/events/gateway.mdx, "Message Content
        // Intent": without it, message text is empty except in DMs,
        // in messages that mention the app and in its own messages.
        tracing::warn!(
            "prefix commands have prefixes, but the MESSAGE_CONTENT intent is off: Discord \
                 hides the text of most messages, so only DMs and mentions of the bot will \
                 invoke them; add `Intents::MESSAGE_CONTENT` (privileged) or use slash commands"
        );
    }
    let dispatch = Arc::new(dispatch);
    let on_ready = Arc::clone(&dispatch);
    events.add(move |ready: crate::event::Ready| {
        on_ready.ready(&ready);
        async { Ok(()) }
    });
    let on_change = Arc::clone(&dispatch);
    events.add(
        move |change: crate::event::ApplicationCommandPermissionsUpdate| {
            on_change.overwrites_changed(change.guild_id);
            async { Ok(()) }
        },
    );
    if dispatch.tracks_edits() {
        let on_edit = Arc::clone(&dispatch);
        events.add(
            move |update: crate::event::MessageUpdate, ctx: crate::event::EventCtx| {
                on_edit.edited(update, &ctx)
            },
        );
        let on_delete = Arc::clone(&dispatch);
        events.add(
            move |delete: crate::event::MessageDelete, ctx: crate::event::EventCtx| {
                on_delete.deleted(&delete, &ctx)
            },
        );
    }
    events.add(
        move |message: crate::event::MessageCreate, ctx: crate::event::EventCtx| {
            dispatch.handle(message, &ctx)
        },
    );
}

/// The warning about tasks that need a store in a bot without one: they
/// would never run.
fn task_store_warning(tasks: &crate::tasks::Tasks, has_store: bool) -> Option<String> {
    let names = tasks.needing_a_store();
    if has_store || names.is_empty() {
        return None;
    }
    Some(format!(
        "the tasks `{}` run once for all processes of the bot, which needs a store to agree on; \
         the bot has none, so they never run. Add one with `store(..)`, for example \
         `Store::redis(..)`",
        names.join("`, `")
    ))
}

/// The registration steps the builder's methods and a plugin's
/// [`App`](crate::plugin::App) share, so both register the same way.
impl ClientBuilder {
    /// Replaces the router with `change(router)`.
    fn change_router(&mut self, change: impl FnOnce(Router) -> Router) {
        let empty = Router::new(Arc::clone(&self.clock));
        let router = std::mem::replace(&mut self.router, empty);
        self.router = change(router);
    }

    /// Adds `plugin` to the parts of a bot without a gateway, by way of a
    /// client builder that is never built.
    #[cfg(feature = "http-mode")]
    pub(crate) fn plugin_for_http(
        parts: HttpParts,
        clock: &Arc<dyn Clock>,
        plugin: impl crate::plugin::Plugin,
    ) -> HttpParts {
        // Never sent: no client is built from it.
        let Ok(token) = Token::new("http-mode") else {
            return parts;
        };
        let mut builder = Client::builder(token);
        builder.clock = Arc::clone(clock);
        builder.router = parts.router;
        builder.plugins = parts.plugins;
        builder.registered = parts.registered;
        crate::plugin::add(&mut builder, plugin);
        let mut idle = parts.idle;
        for (found, what) in [
            (!builder.events.is_empty(), "event handlers"),
            (!builder.on_stopped.is_empty(), "`on_stopped` handlers"),
            (builder.has_state::<crate::tasks::Tasks>(), "tasks"),
            (builder.has_state::<crate::jobs::Jobs>(), "jobs"),
        ] {
            if found && !idle.contains(&what) {
                idle.push(what);
            }
        }
        HttpParts {
            router: builder.router,
            plugins: builder.plugins,
            registered: builder.registered,
            components: [parts.components, builder.components].concat(),
            modals: [parts.modals, builder.modals].concat(),
            idle,
        }
    }

    #[cfg(feature = "http-mode")]
    fn has_state<T: Send + Sync + 'static>(&self) -> bool {
        self.router.states().get::<T>().is_ok()
    }

    pub(crate) fn router_mut(&mut self) -> &mut Router {
        &mut self.router
    }

    pub(crate) fn add_commands(&mut self, commands: impl IntoCommands) {
        self.change_router(|router| commands.register_into(router));
    }

    pub(crate) fn add_components(&mut self, components: impl IntoComponents) {
        for component in components.into_components() {
            self.components.push(Prefix {
                text: component.prefix(),
                owner: self.router.owner(),
            });
            self.change_router(|router| router.register_component(component));
        }
    }

    pub(crate) fn add_modals(&mut self, modals: impl IntoModals) {
        for modal in modals.into_modals() {
            self.modals.push(Prefix {
                text: modal.prefix(),
                owner: self.router.owner(),
            });
            self.change_router(|router| router.register_modal(modal));
        }
    }

    /// Adds the persistent View type `T`, unless another type has its name.
    #[cfg(feature = "gateway")]
    pub(crate) fn add_view<T: crate::interaction::persistent::PersistentView>(&mut self) {
        use crate::interaction::persistent::{ViewTags, type_tag};
        let known = self.router.states().get::<ViewTags>().ok();
        let known = known.and_then(|tags| tags.type_name(&type_tag::<T>()));
        if known == Some(std::any::type_name::<T>()) {
            // Registering a type twice changes nothing.
            return;
        }
        let name = format!("{} (version {})", T::NAME, T::VERSION);
        let owner = self.router.owner();
        if self.registered.claim(What::View, &name, owner) {
            self.change_router(Router::view::<T>);
        }
    }

    /// Adds `flow`, unless another one has its name.
    #[cfg(feature = "flows")]
    pub(crate) fn add_flow(&mut self, flow: crate::flow::FlowDef) {
        let owner = self.router.owner();
        if self.registered.claim(What::Flow, flow.name(), owner) {
            self.change_router(|router| router.flows(flow));
        }
    }

    /// Adds subcommands to the group `group` of the bot.
    pub(crate) fn add_to_group(&mut self, group: &str, commands: impl IntoCommands) {
        // An empty router collects them, whatever `commands` is.
        let collected = commands.register_into(Router::new(Arc::clone(&self.clock)));
        for command in collected.registered_commands() {
            self.router.extend_group(group, command);
        }
    }

    pub(crate) fn set_unknown_command<F, Fut>(&mut self, handler: F)
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        /// Stands for the handler among the values there is one of.
        struct UnknownCommands;
        self.note_value::<UnknownCommands>("the handler of unknown commands");
        self.change_router(|router| router.unknown_command(handler));
    }

    pub(crate) fn set_unknown_autocomplete<F, Fut>(&mut self, completer: F)
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        /// Stands for the completer among the values there is one of.
        struct UnknownAutocomplete;
        self.note_value::<UnknownAutocomplete>("the autocomplete of unknown commands");
        self.change_router(|router| router.unknown_autocomplete(completer));
    }

    pub(crate) fn add_guild_commands(
        &mut self,
        guilds: impl IntoIterator<Item = GuildId>,
        commands: impl IntoCommands,
    ) {
        let guilds = guilds.into_iter().collect();
        self.change_router(|router| {
            router.in_guilds(guilds, |router| commands.register_into(router))
        });
    }

    /// Notes that the current plugin, or the bot, sets the one value of type
    /// `T`, called `what`.
    fn note_value<T: 'static>(&mut self, what: &str) {
        let router = &self.router;
        self.registered
            .set_value::<T>(what, router.owner(), |outer, inner| {
                router.encloses(outer, inner)
            });
    }

    /// Provides a shared value the bot's author or a plugin gave.
    pub(crate) fn set_state<T: Send + Sync + 'static>(&mut self, value: T) {
        self.note_value::<T>(&format!(
            "the state of type `{}`",
            std::any::type_name::<T>()
        ));
        self.add_state(value);
    }

    /// Changes the shared value of type `T`, made with `T::default()` when
    /// there is none yet.
    pub(crate) fn update_state<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) {
        let owner = self.router.owner();
        self.registered.add_to_value::<T>(owner);
        if !self.router.update_state(change) {
            self.registered.problems.push(format!(
                "{owner} cannot change the state of type `{}` with `update_state`: it is shared \
                 already",
                std::any::type_name::<T>()
            ));
        }
    }

    pub(crate) fn declare_guild_config<T: crate::config::ConfigSection>(&mut self) {
        let owner = self.router.owner();
        self.registered.claim_settings::<T>(T::NAME, owner);
        let known = self.router.states().get::<crate::config::GuildConfigs>();
        let known = known.map(|known| (*known).clone()).unwrap_or_default();
        self.add_state(known.with::<T>());
    }

    pub(crate) fn add_jobs(&mut self, jobs: impl crate::jobs::IntoJobs) {
        use crate::setup::Owner;
        let owner = self.router.owner();
        let jobs = jobs.add_to(crate::jobs::Jobs::unbound(Arc::clone(&self.clock)));
        self.registered.job_settings(owner, jobs.shared_settings());
        if let Ok(known) = self.router.states().get::<crate::jobs::Jobs>() {
            // Those given with `state(..)` were not claimed.
            for name in known.names() {
                self.registered.assume(What::Job, name, Owner::default());
            }
        }
        let taken: Vec<&'static str> = jobs
            .names()
            .into_iter()
            // The bot and every plugin may have cluster tasks: `merge` joins
            // the jobs that run them.
            .filter(|name| *name != <crate::tasks::TaskOccurrences as crate::jobs::JobHandler>::NAME)
            .filter(|name| !self.registered.claim(What::Job, name, owner))
            .collect();
        let jobs = jobs.without(&taken);
        let known = self
            .router
            .states()
            .get::<crate::jobs::Jobs>()
            .map(|known| (*known).clone())
            .unwrap_or_else(|_| crate::jobs::Jobs::unbound(Arc::clone(&self.clock)));
        self.add_state(known.merge(jobs));
    }

    /// Gives job functions registered without a `Jobs` registry the bot's
    /// store, or reports that there is none.
    fn bind_jobs(&mut self, problems: &mut Vec<String>) {
        let Ok(jobs) = self.router.states().get::<crate::jobs::Jobs>() else {
            return;
        };
        if jobs.is_bound() {
            return;
        }
        match self.router.states().get::<crate::store::Store>() {
            Ok(store) => {
                let jobs = (*jobs).clone().bind((*store).clone());
                self.add_state(jobs);
            }
            Err(_) => problems.push(
                "jobs were registered with `jobs(..)` but the bot has no store to save them in; \
                 add one with `store(..)` (for example `Store::redis(..)`), or give a `Jobs` \
                 made from a store"
                    .to_owned(),
            ),
        }
    }

    /// Lets the bot's jobs run its cluster tasks, once every plugin has
    /// added its own, and warns about tasks that cannot run.
    fn bind_tasks(&mut self) {
        let Ok(tasks) = self.router.states().get::<crate::tasks::Tasks>() else {
            return;
        };
        let jobs = self.jobs_or_store();
        if let Some(warning) = task_store_warning(&tasks, jobs.is_some()) {
            tracing::warn!("{warning}");
        }
        if let Some(jobs) = jobs
            && tasks.has_cluster_tasks()
        {
            self.add_state(jobs.run_tasks(&tasks));
        }
    }

    /// The bot's jobs, or ones made from its store when it registered none.
    fn jobs_or_store(&self) -> Option<crate::jobs::Jobs> {
        let states = self.router.states();
        if let Ok(jobs) = states.get::<crate::jobs::Jobs>()
            && jobs.is_bound()
        {
            return Some(crate::jobs::Jobs::clone(&jobs));
        }
        let store = states.get::<crate::store::Store>().ok()?;
        Some(crate::jobs::Jobs::new(crate::store::Store::clone(&store)))
    }

    /// Lets the bot's jobs remove the components of Views and flows that
    /// expire, for those that ask for it, and warns when no store can.
    fn bind_expiry(&mut self) {
        use crate::jobs::JobHandler;

        #[cfg(feature = "gateway")]
        {
            use crate::interaction::persistent::{PersistentViewExpiry, ViewTags};

            let tags = self.router.states().get::<ViewTags>().ok();
            let views = tags
                .as_ref()
                .map_or(&[][..], |tags| tags.removed_on_expiry());
            if !views.is_empty() {
                match self.jobs_or_store() {
                    Some(jobs) if jobs.is_registered(PersistentViewExpiry::NAME) => {}
                    Some(jobs) => self.add_state(jobs.register(PersistentViewExpiry)),
                    None => tracing::warn!(
                        "the Views `{}` remove their components when they expire \
                         (`remove_on_expiry`), which needs a store; the bot has none, so the \
                         components stay. Add one with `store(..)`, for example \
                         `Store::redis(..)`",
                        views.join("`, `")
                    ),
                }
            }
        }
        #[cfg(feature = "flows")]
        if self
            .router
            .states()
            .get::<crate::flow::FlowRegistry>()
            .is_ok()
            && let Some(jobs) = self.jobs_or_store()
            && !jobs.is_registered(crate::flow::FlowTimeouts::NAME)
        {
            self.add_state(jobs.register(crate::flow::FlowTimeouts));
        }
    }

    /// Adds tasks, those of the plugin `plugin` or of the bot itself.
    pub(crate) fn add_tasks(
        &mut self,
        tasks: impl crate::tasks::IntoTasks,
        plugin: Option<&'static str>,
    ) {
        let known = self
            .router
            .states()
            .get::<crate::tasks::Tasks>()
            .map(|known| (*known).clone())
            .unwrap_or_default();
        let tasks = match plugin {
            Some(plugin) => {
                let tasks = tasks.add_to(crate::tasks::Tasks::default());
                if let Some(grace) = tasks.grace() {
                    self.registered.note(format!(
                        "the plugin `{plugin}` gave a `Tasks` registry with a `shutdown_grace` of \
                         {grace:?}: the bot has one grace for all tasks, {:?}; set it on the \
                         bot's own `Tasks`, before the plugins are added",
                        known.grace().unwrap_or(grace)
                    ));
                }
                known.merge_plugin(tasks, plugin)
            }
            None => tasks.add_to(known),
        };
        self.add_state(tasks);
    }

    /// Makes the signer of [`views_secret_from_env`](Self::views_secret_from_env)
    /// with the final clock, or records why it cannot.
    #[cfg(any(feature = "gateway", feature = "flows"))]
    fn add_views_signer(&mut self, problems: &mut Vec<String>) {
        use rda_rt::crypto::CustomIdSigner;
        match self.views_secret.take() {
            None => {}
            Some(Err(problem)) => problems.push(problem),
            Some(Ok(_)) if self.router.states().get::<CustomIdSigner>().is_ok() => {
                problems.push(
                    "both `custom_id_signer` and `views_secret_from_env` set the custom ID \
                     signer; keep one"
                        .to_owned(),
                );
            }
            Some(Ok(key)) => {
                let signer = CustomIdSigner::new(key, Arc::clone(&self.clock));
                self.add_state(signer);
            }
        }
    }

    pub(crate) fn add_state<T: Send + Sync + 'static>(&mut self, value: T) {
        self.change_router(|router| router.state(value));
    }

    pub(crate) fn add_handler<E: Event, M>(&mut self, handler: impl EventFn<E, M>) {
        self.events.add_from(handler, self.router.owner());
    }

    pub(crate) fn add_on_stopped<F, Fut>(&mut self, handler: F)
    where
        F: Fn(Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.on_stopped
            .push(Arc::new(move |stopped| Box::pin(handler(stopped))));
    }

    pub(crate) fn add_middleware<I: crate::middleware::Invocation>(
        &mut self,
        middleware: impl crate::middleware::Middleware<I>,
    ) {
        self.change_router(|router| router.middleware(middleware));
    }

    /// Adds `intents` that `source` (a phrase for messages) needs.
    pub(crate) fn add_intents(&mut self, intents: Intents, source: impl Into<String>) {
        self.listened |= intents;
        self.listened_by.add(intents, source);
    }
}

struct Inner {
    token: Token,
    clock: Arc<dyn Clock>,
    /// The default clock, when the builder kept it (see `serve`).
    real_clock: Option<RealClock>,
    /// Whether a run has started the jump detector and the cache sweepers:
    /// a second one at the same time must not start them twice.
    watching: std::sync::atomic::AtomicBool,
    commands: Vec<CommandSpec>,
    router: Arc<Router>,
    /// What runs when the last handler has ended.
    on_stopped: Vec<StoppedHandler>,
    /// The event handlers, without the REST client yet.
    events: Arc<Dispatcher>,
    event_handler_timeout: Duration,
    max_concurrent_handlers: NonZeroUsize,
    max_concurrent_interactions: NonZeroUsize,
    intents: Intents,
    /// Who asked for the privileged ones of `intents`.
    intent_sources: intent_sources::IntentSources,
    dev_guild: Option<GuildId>,
    allow_mass_delete: bool,
    clear_commands_if_none: bool,
    /// Which process syncs the commands.
    command_sync: CommandSyncPolicy,
    /// What a dev guild sync does with the global commands.
    dev_mode: DevMode,
    strict_accessibility: bool,
    shutdown: Cancellation,
    /// Wakes the running client to send [`Reload`](crate::event::Reload).
    /// Counts reload requests; each running client watches it.
    reloads: tokio::sync::watch::Sender<u64>,
    /// The configuration from `ClientBuilder::config`, re-read on reload.
    config: Option<crate::config::LiveConfig>,
    /// The shards to run, when set (else all of Discord's recommended
    /// count).
    shard_range: Option<crate::config::ShardRange>,
    /// The large bot sharding multiple the total must be a multiple of.
    shard_multiple: Option<u32>,
    /// Whether close code 4011 starts a new generation of shards.
    auto_reshard: bool,
    /// Whether a mass identify may use the session start reserve.
    allow_mass_identify: bool,
    /// The session start reserve, when set instead of the default.
    session_start_reserve: Option<u32>,
    /// How long a start repeats requests Discord does not answer.
    start_retry_limit: Duration,
    /// Makes the identify queue, when set in the builder.
    identify_queue: Option<Arc<dyn IdentifyQueue>>,
    /// Where a worker takes its events from, instead of shards.
    source: Option<SourceFactory>,
    /// The interaction claims of a worker on the Redis broker.
    #[cfg(feature = "redis-broker")]
    claim_link: Option<crate::broker::ClaimLink>,
    /// Records the gateway dispatches and REST exchanges.
    #[cfg(feature = "record")]
    recorder: Option<crate::record::Recorder>,
    /// Refuses changing REST calls, in a dry run.
    dry_run: Option<DryRun>,
    /// The REST proxy of the REST client `run` builds.
    rest_proxy: Option<RestProxy>,
    /// The network's HTTP proxy, when set in code.
    network_proxy: Option<NetworkProxy>,
    health: Arc<HealthMonitor>,
    health_address: Option<SocketAddr>,
    /// The registry the subsystems report to, and the `/metrics` settings.
    metrics: metrics::ClientMetrics,
    /// The owners for `owners_only` commands, filled at start-up.
    owners: crate::interaction::command::Owners,
    /// What the application is set up for, read when the client starts.
    capabilities: std::sync::Mutex<Option<Capabilities>>,
    /// Fed by live events, read by the interaction worker.
    clock_skew: ClockSkewTracker,
    /// The IDs of the synced commands, for mentions.
    command_ids: CommandIds,
    /// Parses large gateway payloads off the processing tasks while
    /// [`Client::run`] runs; `None` otherwise, so frames are parsed inline.
    parse_pool: std::sync::Mutex<Option<ParsePool>>,
    /// The `GUILD_CREATE`s each guild lost in a row, shared by every shard
    /// and kept across reshards, so a guild's count follows it.
    lost_guild_creates: Arc<rda_gateway::pipeline::lost_guilds::LostGuildCreates>,
    /// The running shards' handles, by shard number; empty while the
    /// client is not running.
    shards: Arc<std::sync::Mutex<Vec<ShardHandle>>>,
    /// Told about the interactions that are over; set by tests.
    pub(crate) watch: std::sync::OnceLock<crate::interaction::worker::Watch>,
    /// The presence the shards identify with until another one is set.
    presence: Option<BotPresence>,
    /// Sets the presence, and knows the ones set so far.
    presences: presence::Presences,
    /// Whether guilds with missing members are requested automatically.
    chunk_guilds: bool,
    /// How long shutdown waits for running handlers, when it was set.
    shutdown_grace: Option<std::time::Duration>,
    /// Whether and how sessions are saved for the next process.
    #[cfg(feature = "persist")]
    persistence: Option<crate::persist::Persistence>,
    /// The voice backend the bot's voice events go to.
    voice: Option<Arc<dyn crate::voice::VoiceConnector>>,
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
    /// Whether this run's suspect guilds are fetched again over REST.
    #[cfg(feature = "cache")]
    cache_refresh: bool,
}

impl Inner {
    /// The pipeline stages of one shard: the parse pool while one runs,
    /// and the cache, when it is on.
    fn stages(&self) -> Stages {
        let pool = self
            .parse_pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let stages = Stages::new()
            .metrics(self.metrics.registry.clone())
            .lost_guild_creates(Arc::clone(&self.lost_guild_creates));
        let stages = match pool {
            Some(pool) => stages.parse_pool(pool),
            None => stages,
        };
        #[cfg(feature = "cache")]
        let stages = match &self.cache {
            Some(cache) => stages.cache(Arc::clone(cache)),
            None => stages,
        };
        stages
    }
}

/// Sets or clears the parse pool that new shards use.
fn set_parse_pool(inner: &Inner, pool: Option<ParsePool>) {
    *inner
        .parse_pool
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = pool;
}

/// What a bot without a gateway takes from its plugins.
#[cfg(feature = "http-mode")]
pub(crate) struct HttpParts {
    pub(crate) router: Router,
    pub(crate) plugins: Vec<crate::plugin::PluginRecord>,
    pub(crate) registered: Registered,
    pub(crate) components: Vec<Prefix>,
    pub(crate) modals: Vec<Prefix>,
    /// What the plugins registered that never runs without a gateway.
    pub(crate) idle: Vec<&'static str>,
}

/// How long the handlers of `on_stopped` have together.
const STOPPED_ALLOWANCE: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs what was registered with [`ClientBuilder::on_stopped`].
async fn run_stopped(inner: &Inner) {
    let deadline = inner.clock.mono().saturating_add(STOPPED_ALLOWANCE);
    for handler in &inner.on_stopped {
        let stopped = Stopped {
            states: inner.router.states(),
        };
        // A panic of one must not keep the others from saving their data.
        let work = crate::unwind::CatchPanic::call(|| handler(stopped));
        tokio::select! {
            ended = work => match ended {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::error!(error = ?error, "an `on_stopped` handler failed");
                }
                Err(panic) => tracing::error!("an `on_stopped` handler panicked{panic}"),
            },
            () = inner.clock.sleep_until(deadline) => {
                tracing::error!(
                    "the `on_stopped` handlers took longer than {} s; the rest is left out",
                    STOPPED_ALLOWANCE.as_secs()
                );
                return;
            }
        }
    }
}

/// How long shutdown waits for running handlers, unless something is given
/// longer.
const SHUTDOWN_ALLOWANCE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a job worker gets after its grace period to put the jobs back
/// that did not finish.
const PUT_BACK_ALLOWANCE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long shutdown waits: what the builder `set`, or else long enough
/// for the grace periods of the `tasks` and of the job `workers`.
fn shutdown_allowance(
    set: Option<std::time::Duration>,
    tasks: Option<std::time::Duration>,
    workers: Option<std::time::Duration>,
) -> std::time::Duration {
    // The runs of a task have the grace period, and its `after` hook has it
    // once more.
    let tasks = tasks.map(|grace| grace.saturating_mul(2));
    let workers = workers.map(|grace| grace.saturating_add(PUT_BACK_ALLOWANCE));
    set.unwrap_or_else(|| {
        [tasks, workers]
            .into_iter()
            .flatten()
            .fold(SHUTDOWN_ALLOWANCE, std::time::Duration::max)
    })
}

/// How many interaction frames wait for the worker before new ones are shed.
const INTERACTION_SLOTS: usize = 1024;

/// A bot client: the checked setup, ready to run. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("commands", &self.inner.commands.len())
            .field("intents", &self.inner.intents)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Starts a builder for a bot with `token`.
    pub fn builder(token: Token) -> ClientBuilder {
        let real_clock = RealClock::new();
        let clock: Arc<dyn Clock> = Arc::new(real_clock.clone());
        ClientBuilder {
            token,
            router: Router::new(Arc::clone(&clock)),
            clock,
            real_clock: Some(real_clock),
            intents: Intents::GUILDS,
            listened: Intents::empty(),
            left_out: Intents::empty(),
            listened_by: intent_sources::IntentSources::default(),
            plugins: Vec::new(),
            dev_guild: None,
            allow_mass_delete: false,
            clear_commands_if_none: false,
            command_sync: CommandSyncPolicy::every_start(),
            dev_mode: DevMode::GuildOnly,
            strict_accessibility: false,
            components: Vec::new(),
            modals: Vec::new(),
            registered: Registered::default(),
            events: Handlers::default(),
            event_handler_timeout: crate::executor::DEFAULT_HANDLER_TIMEOUT,
            max_concurrent_handlers: crate::executor::DEFAULT_MAX_CONCURRENT_HANDLERS,
            max_concurrent_interactions:
                crate::interaction::worker::DEFAULT_MAX_CONCURRENT_INTERACTIONS,
            replaced: Vec::new(),
            on_stopped: Vec::new(),
            include_own_messages: false,
            health_address: None,
            metrics_public: false,
            metrics_sink: None,
            owners: crate::interaction::command::Owners::default(),
            #[cfg(feature = "cache")]
            cache: Some(rda_cache::CachePolicy::default()),
            #[cfg(feature = "cache")]
            preflight: true,
            #[cfg(feature = "cache")]
            cache_refresh: true,
            #[cfg(feature = "i18n")]
            locales: None,
            presence: None,
            chunk_guilds: false,
            shutdown_grace: None,
            prefix: None,
            config: None,
            #[cfg(feature = "persist")]
            persistence: None,
            voice: None,
            shards: None,
            shard_multiple: None,
            auto_reshard: true,
            allow_mass_identify: false,
            session_start_reserve: None,
            start_retry_limit: start_up::DEFAULT_START_RETRY_LIMIT,
            identify_queue: None,
            source: None,
            #[cfg(feature = "redis-broker")]
            claim_link: None,
            #[cfg(feature = "record")]
            recorder: None,
            dry_run: None,
            rest_proxy: None,
            network_proxy: None,
            #[cfg(any(feature = "gateway", feature = "flows"))]
            views_secret: None,
        }
    }

    /// Starts a builder from the environment: the bot token as
    /// [`Token::from_env`] reads it (`RDA_TOKEN`, the file named by
    /// `RDA_TOKEN_FILE`, or `DISCORD_TOKEN`; the first one set wins), and
    /// the [dev guild](ClientBuilder::dev_guild) from `RDA_DEV_GUILD` when
    /// that variable is set.
    ///
    /// This is the usual start of a bot's `main`; use
    /// [`Client::builder`] to take the token from somewhere else, or
    /// [`Config::load`](crate::config::Config::load) for `rda.toml` and
    /// the other `RDA_*` settings. A blank `RDA_DEV_GUILD` counts as unset.
    /// The dev guild is used by debug builds only: release builds read and
    /// check the variable too, but sync the commands globally. A later
    /// [`dev_guild`](ClientBuilder::dev_guild) call replaces the guild
    /// read here.
    ///
    /// The environment is read once, here; nothing else on the builder
    /// reads it afterwards for these settings. In particular,
    /// [`Client::builder`] never looks at `RDA_DEV_GUILD`: a bot that
    /// takes its token from elsewhere and wants the variable honoured
    /// reads it itself and passes the guild to
    /// [`dev_guild`](ClientBuilder::dev_guild), or uses a
    /// [configuration](ClientBuilder::config).
    ///
    /// # Errors
    ///
    /// An [`Error`] whose [culprit](Error::culprit) is
    /// [`Config`](rda_base::error::Culprit::Config) (so `#[rda::main]`
    /// exits with code 78) when:
    ///
    /// - no token variable is set, the token file cannot be read, or the
    ///   token is not a valid bot token; the message names the variable
    ///   and never contains the token,
    /// - `RDA_DEV_GUILD` is set but is not a guild ID (a positive number);
    ///   the message names the variable and the value found.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Replies with pong
    /// #[command]
    /// async fn ping(ctx: Ctx) -> Result {
    ///     ctx.reply("Pong!").await?;
    ///     Ok(())
    /// }
    ///
    /// #[rda::main]
    /// async fn main() -> Result {
    ///     Client::from_env()?.commands(ping).run().await
    /// }
    /// ```
    pub fn from_env() -> Result<ClientBuilder> {
        Self::from_lookup(Token::from_env(), |name| std::env::var(name).ok())
    }

    /// [`from_env`](Self::from_env) with the token already read and the
    /// other variables read through `lookup`, so tests need not change the
    /// process environment.
    fn from_lookup(
        token: std::result::Result<Token, rda_model::secret::TokenFromEnvError>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<ClientBuilder> {
        let builder = Self::builder(token?);
        Ok(match crate::config::dev_guild_from_lookup(lookup)? {
            Some(guild) => builder.dev_guild(guild),
            None => builder,
        })
    }

    /// A stream of the events of type `E`, for a loop instead of a
    /// handler; see [`EventStream`](crate::event::EventStream). Open it
    /// before or while the client runs; it ends when the client stops.
    ///
    /// The stream does not add intents: call
    /// [`ClientBuilder::listen`] for `E` (or register a handler for it),
    /// or Discord may never send the events.
    pub fn events<E: crate::event::Event + Sync>(&self) -> crate::event::EventStream<E> {
        self.inner.events.subscribe()
    }

    /// The recurring tasks given with [`ClientBuilder::tasks`] and by
    /// plugins, to [control](crate::tasks::TaskControl) them:
    /// `client.tasks().get("refresh")`. Empty when the bot has none.
    pub fn tasks(&self) -> crate::tasks::Tasks {
        self.inner
            .router
            .states()
            .get::<crate::tasks::Tasks>()
            .map(|tasks| crate::tasks::Tasks::clone(&tasks))
            .unwrap_or_default()
    }

    /// Hands interactions of your own, such as clicks on the bot's website,
    /// to the bot's handlers while the client runs; see
    /// [`interaction::local`](crate::interaction::local). Handlers get it
    /// with `ctx.state::<Interactor>()`.
    pub fn interactor(&self) -> crate::interaction::local::Interactor {
        let interactor = self.inner.router.states().get();
        interactor.map_or_else(
            |_| crate::interaction::local::Interactor::new(),
            |found: crate::interaction::ctx::State<crate::interaction::local::Interactor>| {
                (*found).clone()
            },
        )
    }

    /// The definitions of the registered commands, as synced to Discord.
    pub fn commands(&self) -> &[CommandSpec] {
        &self.inner.commands
    }

    /// The in-memory cache, or `None` if it was turned off with
    /// [`without_cache`](ClientBuilder::without_cache). It fills while the
    /// client runs; reads before `READY` find it empty.
    #[cfg(feature = "cache")]
    pub fn cache(&self) -> Option<&Arc<rda_cache::Cache>> {
        self.inner.cache.as_ref()
    }

    /// The gateway intents.
    pub fn intents(&self) -> Intents {
        self.inner.intents
    }

    /// The IDs of the commands the client synced at start-up, for clickable
    /// command mentions (`</name:id>`); empty until then. Handlers use
    /// [`Ctx::mention_command`](crate::interaction::ctx::Ctx::mention_command).
    pub fn command_ids(&self) -> &CommandIds {
        &self.inner.command_ids
    }

    /// What the bot's application is set up for in the Developer Portal,
    /// as read when the client started: the approved privileged intents,
    /// whether an interactions endpoint URL is set (then interactions do
    /// not arrive over the gateway), user installs and the event webhook
    /// status. [`Capabilities::warnings`] explains settings that are likely
    /// to cause trouble.
    ///
    /// Returns `None` until [`run`](Self::run) has read the application,
    /// which is the first thing it does. To read the capabilities without
    /// starting the client, call [`capabilities`](crate::capabilities::capabilities)
    /// with a REST client.
    pub fn capabilities(&self) -> Option<Capabilities> {
        self.inner
            .capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The client's health now: its [state](crate::health::HealthState),
    /// each shard's readiness, and the liveness and readiness answers. See
    /// the [`health`](crate::health) module. A client that is not running
    /// is [`Stopped`](crate::health::HealthState::Stopped).
    pub fn health(&self) -> Health {
        self.inner.health.snapshot()
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it. Empty while the client is not running.
    /// Handlers have the same list as `ctx.shards()`.
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(&self.inner.router.states())
    }

    /// The time between a heartbeat and Discord's answer, averaged over the
    /// shards this process runs; `None` until the first answer, within about
    /// 41 seconds of connecting. Handlers have `ctx.latency()`, which gives
    /// the value of the shard of their server.
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_from(&self.inner.router.states(), None)
    }

    /// The address the [health server](ClientBuilder::health_server) is
    /// listening on, while the client runs; `None` before it started, after
    /// it stopped, or when no health server was configured. Useful with
    /// port `0`, which picks a free port.
    pub fn health_address(&self) -> Option<SocketAddr> {
        self.inner.health.address()
    }

    /// Stops a running client: [`run`](Self::run) returns once its shards
    /// have closed.
    pub fn shutdown(&self) {
        self.inner.shutdown.cancel();
    }

    /// Sends the [`Reload`](crate::event::Reload) event to its handlers,
    /// as `SIGHUP` does under [`run`](Self::run) on Unix. Does nothing
    /// while the client is not running. Several reloads asked for before
    /// the client gets to them run the handlers once.
    pub fn reload(&self) {
        self.inner
            .reloads
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// The latest configuration given with [`ClientBuilder::config`] (as
    /// re-read by the last reload), or `None` without one.
    pub fn config(&self) -> Option<crate::config::Config> {
        self.inner
            .config
            .as_ref()
            .map(crate::config::LiveConfig::current)
    }

    /// A live view of the configuration given with
    /// [`ClientBuilder::config`], to wait for reloads or follow a section;
    /// `None` without one. See [`ConfigWatch`](crate::config::ConfigWatch).
    pub fn config_watch(&self) -> Option<crate::config::ConfigWatch> {
        self.inner
            .config
            .as_ref()
            .map(crate::config::LiveConfig::watch)
    }

    /// How many gateway events RDA knew but could not parse since the
    /// client was built: the value of the `events_parse_failed_total`
    /// metric, summed over event types. Each failure is also delivered as
    /// an [`EventParseError`](crate::event::EventParseError) event, which
    /// names the event and the error. A count that keeps rising means
    /// Discord changed a payload this version does not handle; update RDA.
    pub fn parse_failures(&self) -> u64 {
        self.inner.events.parse_failures()
    }

    /// Asks shard number `shard` to close its gateway connection and
    /// reconnect at once, resuming the session ([`Reconnect::Resume`]: no
    /// events are lost) or starting a new one ([`Reconnect::Identify`]).
    ///
    /// Use it when a connection looks stuck or the bot's view of Discord
    /// seems wrong; the shards already reconnect on their own whenever
    /// Discord asks or the connection fails. A requested reconnect skips
    /// the backoff and never counts as a failure, but each
    /// [`Reconnect::Identify`] uses one of the bot's daily session starts,
    /// so do not call it in a loop. A shard that is already reconnecting
    /// keeps doing so; an identify request then makes it identify instead
    /// of resuming.
    ///
    /// Shards are numbered from 0 to the shard count minus one; with one
    /// shard (most bots), it is shard 0. An event's shard is
    /// [`EventCtx::shard`](crate::event::EventCtx::shard).
    ///
    /// Returns `false`, and does nothing, when the client is not running
    /// or has no shard with that number.
    pub fn reconnect_shard(&self, shard: u32, how: Reconnect) -> bool {
        let shards = self
            .inner
            .shards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        usize::try_from(shard)
            .ok()
            .and_then(|index| shards.get(index))
            .is_some_and(|handle| handle.reconnect(how))
    }

    /// Changes the bot's presence on every shard this process runs; see
    /// [`set_shard_presence`](Self::set_shard_presence) for how a shard
    /// sends it. Shards also identify with it from now on, so it survives
    /// reconnects and resharding, until the client stops. It replaces what
    /// `set_shard_presence` set before.
    ///
    /// When the bot's shards run in several processes, call it in each of
    /// them.
    ///
    /// Handlers, tasks and jobs do the same with their context's
    /// `set_presence`, such as
    /// [`TaskCtx::set_presence`](crate::tasks::TaskCtx::set_presence).
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for a presence over Discord's
    /// 4096-byte limit, and [`GatewayCommandError::ShardStopped`] when the client
    /// is not running or none of its shards is.
    pub async fn set_presence(&self, presence: BotPresence) -> Result {
        self.inner.presences.set(presence).await
    }

    /// Changes the bot's presence on shard number `shard` only (the
    /// presence is per shard: members of that shard's guilds see it).
    ///
    /// The shard keeps a single pending presence: a newer one replaces one
    /// not yet sent, and it sends at most one per 15 seconds on average
    /// (five back to back) so presence changes never crowd out other
    /// gateway commands. A disconnected shard sends it once connected.
    /// Completes when the shard has taken the presence, before it is sent.
    ///
    /// The shard keeps it across reconnects. A reshard changes which guilds
    /// a shard number has, so the new shards start with what
    /// [`set_presence`](Self::set_presence) set last, or with the presence
    /// the client was built with.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for a presence over Discord's
    /// 4096-byte limit, and [`GatewayCommandError::ShardStopped`] when the client
    /// is not running or runs no shard with that number.
    pub async fn set_shard_presence(&self, shard: u32, presence: BotPresence) -> Result {
        self.inner.presences.set_shard(shard, presence).await
    }

    /// Requests guild members over the gateway and waits for the whole
    /// answer; see the [`members`](crate::members) module.
    ///
    /// The request is checked first ([`MemberRequest::validate`]) against
    /// the client's intents, then sent on the guild's shard with a nonce
    /// (generated when it has none), and the `GUILD_MEMBERS_CHUNK` events
    /// with that nonce are collected until the last one. They still reach
    /// event handlers as usual. A request for every member of a guild runs
    /// once at a time per guild and at most every 30 seconds, as Discord
    /// allows.
    ///
    /// # Errors
    ///
    /// A [`MemberRequestError`](crate::members::MemberRequestError) for a
    /// request Discord would refuse (such as the whole list without the
    /// GUILD_MEMBERS intent); a [`ChunkError`](crate::members::ChunkError)
    /// when the client is not running, the whole list is rate limited or
    /// already being requested, the answer stops coming (10 seconds without a
    /// chunk, 120 in all) or the shard stops before it is complete; a [`GatewayCommandError`] when the shard is
    /// not connected or too many commands wait.
    ///
    /// [`MemberRequest::validate`]: crate::members::MemberRequest::validate
    pub async fn request_members(
        &self,
        request: crate::members::MemberRequest,
    ) -> Result<crate::members::MemberChunks> {
        let states = self.inner.router.states();
        let source = states.get::<crate::members::MemberSource>()?;
        crate::members::request(&source, request).await
    }

    /// The client's commands and the permissions they declare for the bot,
    /// as JSON, for tools that work with the registered commands without
    /// running the bot (`rda commands diff`, `rda invite --from-commands`):
    ///
    /// ```json
    /// {
    /// "format": 1,
    /// "bot_permissions": "8192",
    /// "commands": [{"type": 1, "name": "ping", "description": "Checks that the bot is online"}]}
    /// ```
    ///
    /// `commands` holds the commands in the normalized form the command
    /// sync compares (the form of a `commands.lock` file, ordered by type
    /// and name), with translations applied. `bot_permissions` is the
    /// union of the commands' declared `bot_permissions` as a decimal
    /// string, what a least-privilege invite link asks for (see
    /// [`PermissionsExt::from_commands`](crate::ext::PermissionsExt::from_commands)).
    /// `format` changes only when the layout changes incompatibly.
    pub fn command_manifest(&self) -> String {
        crate::manifest::manifest(&self.inner.commands, self.inner.router.bot_permissions())
    }

    /// Calls `watch` for each interaction that is over (see
    /// [`Watch`](crate::interaction::worker::Watch)) once the client runs.
    pub(crate) fn watch(&self, watch: crate::interaction::worker::Watch) {
        let _ = self.inner.watch.set(watch);
    }

    /// The running shards' handles, by shard number.
    pub(crate) fn shard_handles(&self) -> Vec<ShardHandle> {
        self.inner
            .shards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How far the local clock is estimated to be from Discord's, measured
    /// from the IDs of live messages and interactions; see
    /// [`ClockSkewTracker`]. Its [`estimate`](ClockSkewTracker::estimate)
    /// is the value of the `clock_skew_seconds` metric. An estimate over 2
    /// seconds means the system clock is wrong: enable NTP.
    pub fn clock_skew(&self) -> &ClockSkewTracker {
        &self.inner.clock_skew
    }

    /// Connects and serves until Ctrl-C, SIGTERM (on Unix: what systemd,
    /// Docker and Kubernetes send to stop a process) or
    /// [`shutdown`](Self::shutdown); each starts a graceful shutdown.
    ///
    /// It reads the application, checks the intents against what the
    /// developer portal allows, syncs the commands (to the dev guild in
    /// debug builds if one is set, otherwise globally), and runs the
    /// shards Discord recommends, answering interactions with the
    /// registered handlers. A client without commands skips the sync and
    /// leaves the registered commands untouched, unless
    /// [`clear_commands_if_none`](ClientBuilder::clear_commands_if_none)
    /// is set.
    ///
    /// # Tooling hooks
    ///
    /// These environment variables let the `rda` command-line tool drive
    /// the bot's own binary; a bot run normally never has them set:
    ///
    /// - `RDA_EXPORT_COMMANDS=<file>`: writes the
    ///   [command manifest](Self::command_manifest) to the file and
    ///   returns `Ok(())` at once, without connecting (`rda commands`,
    ///   `rda invite --from-commands`). This applies to
    ///   [`run_until`](Self::run_until) and
    ///   [`run_with_http`](Self::run_with_http) too.
    /// - `RDA_JOBS_REQUEST=<file>` with `RDA_JOBS_RESPONSE=<file>`: answers
    ///   the job management request in the first file (list, inspect,
    ///   retry, cancel or purge jobs, queue counts) through the client's
    ///   [`Jobs`](crate::jobs::Jobs) and its store, writes the answer to
    ///   the second and returns `Ok(())` without connecting (`rda jobs`).
    ///   Setting only the first is an error.
    /// - `RDA_RESHARD_REQUEST=<file>` with `RDA_RESHARD_RESPONSE=<file>`:
    ///   shows the shard generation record in the client's
    ///   [store](ClientBuilder::store), or asks for the next generation
    ///   with a given shard count (see
    ///   [`auto_reshard`](ClientBuilder::auto_reshard)), writes the answer
    ///   to the second file and returns `Ok(())` without connecting
    ///   (`rda reshard`). Setting only the first is an error.
    /// - `RDA_FATAL_REQUEST=<file>` with `RDA_FATAL_RESPONSE=<file>`: shows
    ///   or deletes the crash-loop marker the client keeps in its
    ///   [store](ClientBuilder::store) after a fatal error, writes the
    ///   answer to the second file and returns `Ok(())` without connecting
    ///   (`rda fatal`). Setting only the first is an error.
    /// - `RDA_STOP_ON_STDIN_EOF=1`: also shuts down gracefully, as on
    ///   Ctrl-C, when standard input ends. `rda dev` stops the bot this way
    ///   before starting the next build, on every platform, so the new
    ///   process can resume the sessions the old one saved.
    ///
    /// # Errors
    ///
    /// An [`Error`] when the token is rejected, a privileged intent is not
    /// enabled in the Developer Portal, command sync fails, Discord cannot
    /// be reached for longer than the
    /// [`start_retry_limit`](ClientBuilder::start_retry_limit), or a shard
    /// stops for good (for example an invalid token or disallowed intents).
    /// A rejected token and missing privileged intents are configuration
    /// errors ([`Culprit::Config`](crate::error::Culprit::Config)), with or
    /// without a shard having connected.
    pub async fn run(&self) -> Result {
        let reloads = async {
            #[cfg(unix)]
            if let Ok(mut hangups) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
            {
                while hangups.recv().await.is_some() {
                    self.reload();
                }
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            result = self.run_until(crate::signals::shutdown_signal()) => result,
            () = reloads => Ok(()),
        }
    }

    /// [`run`](Self::run), stopping when `signal` completes instead of on
    /// Ctrl-C or SIGTERM.
    ///
    /// # Errors
    ///
    /// As for [`run`](Self::run).
    pub async fn run_until(&self, signal: impl Future<Output = ()>) -> Result {
        let inner = &self.inner;
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        let mut builder = Http::builder(inner.token.clone());
        if inner.strict_accessibility {
            builder = builder.strict_accessibility();
        }
        if let Some(dry_run) = inner.dry_run {
            builder = builder.dry_run(dry_run);
        }
        if let Some(proxy) = &inner.rest_proxy {
            builder = builder.rest_proxy(proxy.clone());
        }
        if let Some(proxy) = &inner.network_proxy {
            builder = builder.network_proxy(proxy.clone());
        }
        #[cfg(feature = "record")]
        if let Some(recorder) = &inner.recorder {
            let mut config = rda_http::transport::TransportConfig::default();
            if let Some(proxy) = &inner.network_proxy {
                config.network_proxy = proxy.clone();
            }
            let transport = rda_http::transport::ReqwestTransport::new(&config)
                .map_err(|error| Error::from(error).context("building the HTTP client"))?;
            builder = builder.transport(recorder.transport(Arc::new(transport)));
        }
        let (http, _http_task) = builder
            .build(&runtime, Arc::clone(&inner.clock))
            .map_err(|error| Error::from(error).context("building the HTTP client"))?;
        self.run_on(http, tracker, signal).await
    }

    /// [`run_until`](Self::run_until) over a REST client you built, instead
    /// of one the client builds with the default settings.
    ///
    /// Use it to send the client's own requests (the startup reads, the
    /// command sync, interaction responses and the REST calls of handlers)
    /// through a custom [`Transport`](rda_http::transport::Transport), a
    /// recording or mock transport, or with other
    /// [`HttpBuilder`](rda_http::client::HttpBuilder) settings. Build `http`
    /// with the same bot token as the client: the shards identify with the
    /// client's token, so another token would answer for a different bot.
    ///
    /// The client stops when `signal` completes, on
    /// [`shutdown`](Self::shutdown), or when a shard stops for good. It
    /// does not own `http`: the rate limiter task returned by
    /// [`HttpBuilder::build`](rda_http::client::HttpBuilder::build) keeps
    /// running on your runtime until every clone of `http` is dropped.
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::client::Client;
    /// use rda_http::client::Http;
    /// use rda_model::secret::Token;
    /// use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
    ///
    /// # async fn run() -> rda::Result {
    /// let token = Token::new("token").unwrap();
    /// let runtime = TokioRuntime::new(TaskTracker::new());
    /// let (http, _limiter) = Http::builder(token.clone())
    ///     .base_url("http://localhost:3000/api/v10")
    ///     .build(&runtime, Arc::new(RealClock::new()))
    ///     .expect("a valid HTTP setup");
    /// let client = Client::builder(token).build().expect("a valid setup");
    /// client.run_with_http(http, std::future::pending()).await
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As for [`run`](Self::run), and at once when the client was built with
    /// [`ClientBuilder::rest_proxy`]: the proxy belongs on `http` then.
    pub async fn run_with_http(&self, http: Http, signal: impl Future<Output = ()>) -> Result {
        if self.inner.rest_proxy.is_some() {
            return Err(Error::setup(
                "the client has `rest_proxy(..)`, but `run_with_http` uses the REST client it is \
                 given: set the proxy with `HttpBuilder::rest_proxy` on that client instead",
            ));
        }
        self.run_on(http, TaskTracker::new(), signal).await
    }

    /// The body of [`run_until`](Self::run_until) and
    /// [`run_with_http`](Self::run_with_http): serves with the parse pool.
    async fn run_on(
        &self,
        http: Http,
        tracker: TaskTracker,
        signal: impl Future<Output = ()>,
    ) -> Result {
        if let Some(result) = crate::manifest::export_if_requested(|| self.command_manifest()) {
            return result;
        }
        if let Some(result) = jobs_tool::answer_if_requested(self).await {
            return result;
        }
        if let Some(result) = reshard_tool::answer_if_requested(self).await {
            return result;
        }
        if let Some(result) = fatal_tool::answer_if_requested(self).await {
            return result;
        }
        let inner = &self.inner;
        // Not in tests, which run on a clock of their own.
        if inner.real_clock.is_some() && !crate::interaction::router::logging_installed() {
            crate::interaction::router::print_to_stderr(
                "rda: this program has no log, so warnings (such as a missing intent) are not \
                 shown; call `rda::telemetry::init()?` first in `main` (feature `telemetry`) or \
                 install a `tracing` subscriber of your own",
            );
        }
        // Large payloads (the GUILD_CREATE of a big guild) are parsed on a
        // few threads, so a shard's heartbeats and small events are not held
        // up. Without threads, frames are parsed on the shard tasks.
        let pool = ParsePool::new(Arc::clone(&inner.clock)).ok();
        set_parse_pool(inner, pool.clone());
        let result = self.serve(http, tracker, signal).await;
        set_parse_pool(inner, None);
        if let Some(pool) = pool {
            pool.shutdown().await;
        }
        // Export what the run recorded before the program exits.
        #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
        let _ = tokio::task::spawn_blocking(crate::telemetry::flush).await;
        result
    }

    /// Runs with a given HTTP client and task tracker, without the parse
    /// pool (frames are parsed on the processing tasks), for tests that
    /// need to own the tracker. Public code uses
    /// [`run_with_http`](Self::run_with_http).
    pub(crate) async fn serve(
        &self,
        http: Http,
        tracker: TaskTracker,
        signal: impl Future<Output = ()>,
    ) -> Result {
        if http.dry_run().is_some() != self.inner.dry_run.is_some() {
            return Err(Error::setup(
                "the client and its REST client disagree on the dry run: build the REST client \
                 with `HttpBuilder::dry_run` exactly when the client has `dry_run(..)` (or \
                 `mode = \"dry-run\"`)",
            ));
        }
        if self.inner.dry_run.is_some() {
            tracing::warn!(
                "DRY RUN: REST calls that change anything on Discord are logged and not sent; \
                 reads and the gateway are live"
            );
        }
        self.inner
            .health
            .set_read_only(self.inner.dry_run.is_some());
        self.inner.health.set_rest(http.downgrade());
        self.inner.metrics.registry.set(
            rda_base::metrics::DRY_RUN,
            &[],
            f64::from(u8::from(self.inner.dry_run.is_some())),
        );
        let watching = self.start_background_tasks(&tracker);
        // Tasks spawned from prefix commands, event handlers, tasks and
        // jobs belong to this run and stop with it.
        if let Ok(background) = self
            .inner
            .router
            .states()
            .get::<crate::interaction::background::Background>()
        {
            background.attach(tracker.clone());
        }
        let registry: Arc<dyn rda_base::metrics::MetricsSink> = self.inner.metrics.registry.clone();
        // A voice manager given with `ClientBuilder::voice` reports to the
        // bot's registry too, unless it has a sink of its own.
        #[cfg(feature = "voice")]
        if let Ok(voice) = self.inner.router.states().get::<crate::voice::Voice>() {
            voice.attach_metrics(Arc::clone(&registry));
        }
        #[cfg(feature = "lavalink")]
        if let Ok(lavalink) = (self.inner.router.states()).get::<crate::lavalink::Lavalink>() {
            lavalink.attach_metrics(Arc::clone(&registry));
        }
        http.attach_metrics(registry);
        self.inner.metrics.start(&http);
        // Per run, unlike the sweepers: it needs this run's REST client.
        #[cfg(feature = "cache")]
        if self.inner.cache_refresh
            && let Some(cache) = &self.inner.cache
        {
            let repair = refresh::run(
                Arc::clone(cache),
                http.clone(),
                Arc::clone(&self.inner.clock),
            );
            let cancellation = tracker.cancellation().child();
            drop(tracker.spawn(async move {
                cancellation.run_until_cancelled(repair).await;
            }));
        }
        let health = &self.inner.health;
        health.begin();
        // The health server stops with the other tasks on shutdown, or
        // here when startup fails before the shards run.
        let stop_server = tracker.cancellation().child();
        let markers = self.fatal_markers();
        // Taken by the shards. Whoever does not start them drops it before
        // the tasks are waited for: its own task ends only then.
        let mut http = Some(http);
        let result = match self.start_health_server(&tracker, &stop_server).await {
            Ok(()) => {
                let mut signal = std::pin::pin!(signal);
                if self
                    .wait_after_fatal(markers.as_deref(), signal.as_mut())
                    .await
                {
                    if let Some(markers) = &markers {
                        self.clear_fatal_once_ready(Arc::clone(markers), &tracker);
                    }
                    let http = http.take().expect("taken once");
                    self.serve_shards(http, tracker.clone(), signal).await
                } else {
                    Ok(())
                }
            }
            Err(error) => Err(error),
        };
        stop_server.cancel();
        health.finish(&result);
        if let (Some(markers), Err(error)) = (&markers, &result)
            && error.culprit() == crate::error::Culprit::Config
            // A wrong setup is fixed in the code or the settings, and the next
            // start should show at once whether it worked.
            && *error.kind() != crate::error::ErrorKind::Setup
        {
            markers.record(&error.to_string()).await;
        }
        // A shard that stopped for good recorded its reason already; any
        // other error stopped the client before or while it started.
        if result.is_err() && !self.inner.metrics.is_fatal() {
            self.inner.metrics.fatal("startup");
        }
        self.inner.metrics.set_http(None);
        self.inner.metrics.set_executor(None);
        drop(http);
        // Shards that ran have ended the tasks already. A run that stopped
        // before leaves none behind either: the program may go on, and run
        // the client again.
        if !tracker.cancellation().is_cancelled()
            && let Err(timeout) = tracker
                .shutdown(&*self.inner.clock, SHUTDOWN_ALLOWANCE)
                .await
        {
            tracing::warn!("{timeout}");
        }
        if watching {
            let started = &self.inner.watching;
            started.store(false, std::sync::atomic::Ordering::Release);
        }
        result
    }

    /// The result of `work`, or `None` when `signal` or a
    /// [`shutdown`](Self::shutdown) came first, which drops `work`.
    async fn unless_stopped<T>(
        &self,
        signal: std::pin::Pin<&mut impl Future<Output = ()>>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        tokio::select! {
            biased;
            () = signal => None,
            () = self.inner.shutdown.cancelled() => None,
            done = work => Some(done),
        }
    }

    /// The crash-loop marker of this bot, when it has a durable
    /// [`Store`](crate::store::Store) (see [`fatal`]).
    fn fatal_markers(&self) -> Option<Arc<fatal::FatalMarkers>> {
        let store = self
            .inner
            .router
            .states()
            .get::<crate::store::Store>()
            .ok()?;
        Some(Arc::new(fatal_markers_in(&self.inner, &store)))
    }

    /// Waits as long as `markers` asks after an earlier run's fatal error,
    /// showing it as the health state. `false` when `signal` or a shutdown
    /// came first: the run then ends without contacting Discord.
    async fn wait_after_fatal(
        &self,
        markers: Option<&fatal::FatalMarkers>,
        mut signal: std::pin::Pin<&mut impl Future<Output = ()>>,
    ) -> bool {
        let Some(wait) = (match markers {
            Some(markers) => markers.pending().await,
            None => None,
        }) else {
            return true;
        };
        let inner = &self.inner;
        tracing::error!(
            reason = %wait.reason,
            wait_secs = wait.remaining.as_secs(),
            "the last run with this token stopped with a fatal error; waiting before connecting \
             to Discord again, so a restart loop does not use up session starts (fix the cause, \
             then run `rda fatal clear` to start at once; other intents or shards also start at \
             once)"
        );
        inner.health.waiting(format!(
            "{} (the last run stopped with this; connecting again in {} s)",
            wait.reason,
            wait.remaining.as_secs()
        ));
        let waited = tokio::select! {
            () = inner.clock.sleep(wait.remaining) => true,
            () = signal.as_mut() => false,
            () = inner.shutdown.cancelled() => false,
        };
        if waited {
            inner.health.begin();
        }
        waited
    }

    /// Deletes the crash-loop marker once every shard of this run was
    /// ready.
    fn clear_fatal_once_ready(&self, markers: Arc<fatal::FatalMarkers>, tracker: &TaskTracker) {
        /// How often the health is checked.
        const CHECK: std::time::Duration = std::time::Duration::from_secs(5);

        let inner = Arc::clone(&self.inner);
        let cancellation = tracker.cancellation().child();
        drop(tracker.spawn(async move {
            cancellation
                .run_until_cancelled(async move {
                    loop {
                        inner.clock.sleep(CHECK).await;
                        if matches!(
                            inner.health.snapshot().state(),
                            crate::health::HealthState::Ready
                                | crate::health::HealthState::Degraded(_)
                        ) {
                            markers.clear().await;
                            return;
                        }
                    }
                })
                .await;
        }));
    }

    /// Starts, once per client, the clock's jump detector (for the default
    /// clock; a clock passed to the builder is the caller's to watch) and
    /// the cache's default sweepers. Both stop with `tracker`.
    ///
    /// Returns whether this run started them: when it ends, so do they, and
    /// the next run has to start them again.
    fn start_background_tasks(&self, tracker: &TaskTracker) -> bool {
        use std::sync::atomic::Ordering;
        if self.inner.watching.swap(true, Ordering::AcqRel) {
            return false;
        }
        if let Some(clock) = &self.inner.real_clock {
            metrics::watch_stalls(clock, tracker, Arc::clone(&self.inner.metrics.registry));
        }
        if self.inner.metrics.registry.forward().is_some() {
            let collect = metrics::collect_periodically(
                Arc::downgrade(&self.inner),
                Arc::clone(&self.inner.clock),
            );
            let cancellation = tracker.cancellation().child();
            drop(tracker.spawn(async move {
                cancellation.run_until_cancelled(collect).await;
            }));
        }
        if let Some(store) = self.store_to_purge() {
            let purges = run_purges(store, Arc::clone(&self.inner.clock));
            let cancellation = tracker.cancellation().child();
            drop(tracker.spawn(async move {
                cancellation.run_until_cancelled(purges).await;
            }));
        }
        #[cfg(feature = "cache")]
        if let Some(cache) = &self.inner.cache {
            let cache = Arc::clone(cache);
            let clock = Arc::clone(&self.inner.clock);
            let cancellation = tracker.cancellation().child();
            drop(tracker.spawn(async move {
                cancellation
                    .run_until_cancelled(run_sweepers(cache, clock))
                    .await;
            }));
        }
        true
    }

    /// The bot's store, unless a job worker of this client works on the
    /// same one: that one removes the expired entries.
    fn store_to_purge(&self) -> Option<crate::store::Store> {
        let states = self.inner.router.states();
        let store = states.get::<crate::store::Store>().ok()?;
        let worked_on = states
            .get::<crate::jobs::Jobs>()
            .is_ok_and(|jobs| Arc::ptr_eq(jobs.store().kv(), store.kv()));
        (!worked_on).then(|| crate::store::Store::clone(&store))
    }

    /// Binds and starts the health server, if one is configured.
    async fn start_health_server(&self, tracker: &TaskTracker, stop: &Cancellation) -> Result {
        let inner = &self.inner;
        let Some(address) = inner.health_address else {
            return Ok(());
        };
        let listener = crate::health::server::bind(address)
            .await
            .map_err(|error| {
                Error::internal(format!(
                    "the health server could not listen on {address}: {error}; choose a free \
                     port or another address in `health_server`"
                ))
            })?;
        let loopback = listener
            .local_addr()
            .is_ok_and(|address| address.ip().is_loopback());
        let metrics = if loopback || inner.metrics.public {
            let client = Arc::downgrade(inner);
            let source: crate::health::server::MetricsSource = Arc::new(move || {
                let client = client.upgrade().map(|inner| Client { inner });
                Box::pin(async move {
                    match client {
                        Some(client) => client.metrics_text().await,
                        None => String::new(),
                    }
                })
            });
            Some(source)
        } else {
            tracing::warn!(
                %address,
                "the health server does not serve /metrics on a non-loopback address; bind it \
                 to loopback, or allow it with `metrics_public` if only a private network can \
                 reach the port"
            );
            None
        };
        // Tracked: shutdown waits for it.
        let _ = tracker.spawn(crate::health::server::run(
            listener,
            Arc::clone(&inner.health),
            metrics,
            Arc::clone(&inner.clock),
            tracker.clone(),
            stop.clone(),
        ));
        Ok(())
    }

    /// The commands a sync registers. Discord accepts an entry point
    /// command only globally, so a development guild gets the other ones.
    fn synced_commands(&self) -> std::borrow::Cow<'_, [CommandSpec]> {
        let commands = self.inner.commands.as_slice();
        if sync_guild(&self.inner).is_none() {
            return commands.into();
        }
        let of_guilds = self.inner.router.guild_specs().iter();
        commands
            .iter()
            .chain(of_guilds.map(|(_, spec)| spec))
            .filter(|spec| spec.kind() != CommandKind::EntryPoint)
            .cloned()
            .collect::<Vec<_>>()
            .into()
    }

    /// Registers the bot's commands, or, when `leadership` says that
    /// another process does, reads their IDs. Dropped half-way, it leaves
    /// the leases of `leadership` to be given up.
    async fn sync_commands(
        &self,
        start: &start_up::StartUp<'_>,
        http: &Http,
        application: ApplicationId,
        leadership: Option<&leader::Leadership>,
    ) -> Result {
        let inner = &self.inner;
        let commands = self.synced_commands();
        let mut sync = match sync_guild(inner) {
            Some(guild) => CommandSync::guild(guild),
            None => CommandSync::global(),
        };
        if inner.allow_mass_delete {
            sync = sync.allow_mass_delete();
        }
        if inner.dry_run.is_some() {
            // Compares and reports, changes nothing (the change would be
            // refused anyway).
            sync = sync.dry_run();
        }
        // Without commands there is nothing to sync, and an empty list would
        // be refused anyway: the registered commands stay, unless the owner
        // asked to clear them.
        let sync = match (commands.is_empty(), inner.clear_commands_if_none) {
            (false, _) => sync,
            (true, true) => sync.force(),
            (true, false) => {
                tracing::info!(
                    "no commands are registered; the commands on Discord stay as they are"
                );
                return Ok(());
            }
        };
        let claim = match leadership {
            Some(leadership) => leadership.claim().await,
            None => leader::Claim::Alone,
        };
        // Set when the other processes wait for the result.
        let leading = leadership.filter(|_| matches!(claim, leader::Claim::Lead));
        if let leader::Claim::Follow(registered) = claim {
            // Without IDs the leader has not recorded them (yet).
            return match registered {
                Some(registered) => {
                    inner.command_ids.replace(&registered);
                    Ok(())
                }
                None => read_command_ids(inner, start, http, application, sync, &commands).await,
            };
        }
        let work = start.repeat("syncing the commands", start_up::sync_class, || {
            http.sync_commands(application, &sync, &commands)
        });
        let synced = match leading {
            Some(leadership) => leadership.hold(work).await,
            None => work.await,
        };
        let report = match synced {
            Ok(report) => report,
            Err(error) => {
                if let Some(leadership) = leading {
                    leadership.give_up().await;
                }
                if !matches!(error, rda_http::commands::SyncError::MassDelete { .. }) {
                    return Err(sync_failed(error, sync_guild(inner)));
                }
                // An older build after a rollback, or a build that lost
                // commands by mistake: a bot that answers what it can beats
                // one that is down.
                tracing::error!(
                    %error,
                    guild = ?sync_guild(inner),
                    "the commands were not synced; the bot starts with the registered ones. If \
                     removing them is intended, call \
                     `ClientBuilder::allow_command_mass_delete`, or run \
                     `rda commands sync --apply --allow-delete`"
                );
                return read_command_ids(inner, start, http, application, sync, &commands).await;
            }
        };
        inner.command_ids.replace(&report.commands);
        if let Some(leadership) = leading {
            leadership.publish(&report.commands).await;
        }
        tracing::info!(
            commands = commands.len(),
            guild = ?sync_guild(inner),
            "synced the commands"
        );
        if sync_guild(inner).is_some() {
            dev_guild_globals(inner, http, application).await?;
        }
        Ok(())
    }

    /// The body of [`serve`](Self::serve): startup, the shards, shutdown.
    async fn serve_shards(
        &self,
        http: Http,
        tracker: TaskTracker,
        signal: impl Future<Output = ()>,
    ) -> Result {
        let inner = &self.inner;
        let mut signal = std::pin::pin!(signal);
        let start = start_up::StartUp::new(&*inner.clock, inner.start_retry_limit);
        // Every request of the start can wait long (for a rate limit, for
        // Discord to come back), so a stop ends it. Nothing runs yet.
        let read = start.repeat(
            "reading the application",
            rda_http::error::HttpError::retry_class,
            || crate::capabilities::capabilities(&http),
        );
        let Some(capabilities) = self.unless_stopped(signal.as_mut(), read).await else {
            return Ok(());
        };
        let capabilities =
            capabilities.map_err(|error| Error::from(error).context("reading the application"))?;
        *inner
            .capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(capabilities.clone());
        inner.owners.fill(capabilities.owners.clone());
        let missing = capabilities.missing_intents(inner.intents);
        if !missing.is_empty() {
            // The gateway would close with 4014; stop before identifying.
            return Err(Error::from(MissingIntents(
                inner.intent_sources.describe(missing),
            )));
        }
        tracing::info!(
            "{}",
            intent_sources::start_up_line(inner.intents, &inner.intent_sources)
        );
        for warning in capabilities.warnings(inner.intents) {
            tracing::warn!("{warning}");
        }
        // A dry run registers nothing, so it must not look like the leader
        // of its version to the other processes.
        let leadership = leader::Leadership::new(
            &inner.command_sync,
            capabilities.application_id,
            sync_guild(inner),
            &self.synced_commands(),
        )
        .filter(|_| inner.dry_run.is_none());
        let sync = self.sync_commands(
            &start,
            &http,
            capabilities.application_id,
            leadership.as_ref(),
        );
        match self.unless_stopped(signal.as_mut(), sync).await {
            Some(synced) => synced?,
            None => {
                if let Some(leadership) = &leadership {
                    leadership.give_up().await;
                }
                return Ok(());
            }
        }
        let of_guilds = guild_sync::run(self, signal.as_mut(), &http, capabilities.application_id);
        if of_guilds.await.is_none() {
            return Ok(());
        }
        let cancel = inner.shutdown.child();
        // A worker runs no shards: the range is unused.
        let source = inner.source.as_ref();
        let (range, max_concurrency, gateway_url, starts) = match &source {
            Some(_) => (
                crate::config::ShardRange::full(1).expect("one shard"),
                1,
                String::new(),
                None,
            ),
            None => {
                let plan = start.repeat("planning the shards", Error::retry_class, || {
                    self.shard_plan(&http)
                });
                let Some(plan) = self.unless_stopped(signal.as_mut(), plan).await else {
                    return Ok(());
                };
                let (range, total, max_concurrency, gateway_url, limit) = plan?;
                let mut starts = SessionStartGate::new(&limit, Arc::clone(&inner.clock), total)
                    .rest(Arc::new(gateway_rest::ClientRest(http.clone())))
                    .metrics(inner.metrics.registry.clone());
                if inner.allow_mass_identify {
                    starts = starts.allow_mass_identify();
                }
                if let Some(reserve) = inner.session_start_reserve {
                    starts = starts.fixed_reserve(reserve);
                }
                // A store the bot's processes share (Redis, Postgres) holds
                // one session start count for all of them.
                if let Some(store) = inner
                    .router
                    .states()
                    .get::<crate::store::Store>()
                    .ok()
                    .filter(|store| store.is_shared())
                {
                    starts = starts.ledger(rda_store::identify::SessionStartLedger::new(
                        Arc::clone(store.kv()),
                    ));
                    // Discord's answer just read counts every process's
                    // starts so far.
                    starts.publish(&limit).await;
                }
                (range, max_concurrency, gateway_url, Some(Arc::new(starts)))
            }
        };
        // Shards split across processes that share a store reshard
        // together: the generation the processes run now decides this
        // process's shards.
        let mut coordinator = self.coordinator(range, source.is_none());
        let (range, first_generation) = match &mut coordinator {
            Some(coordinator) => {
                let start = coordinator.start();
                let Some(record) = self.unless_stopped(signal.as_mut(), start).await else {
                    return Ok(());
                };
                let record = record.map_err(|error| {
                    Error::internal(format!(
                        "cannot read the shard generation the bot's processes run: {error}"
                    ))
                })?;
                let range = coordinator.range_for(record.total).ok_or_else(|| {
                    Error::internal(format!(
                        "the shard range {range} runs no shard of the current generation of {} \
                         shards",
                        record.total
                    ))
                })?;
                if let Some(starts) = &starts {
                    starts.set_shard_total(record.total);
                }
                (range, record.generation)
            }
            None => (range, 0),
        };
        // Leases the persister gave up, of any shard generation.
        #[cfg(feature = "persist")]
        let (lost_leases, lost_receiver) = mpsc::unbounded_channel::<crate::persist::LostLease>();
        #[cfg(feature = "persist")]
        let mut persisted = match self.persister().filter(|_| source.is_none()) {
            Some(persister) => {
                let starting = Arc::clone(&persister).start(
                    range,
                    first_generation,
                    true,
                    lost_leases.clone(),
                    cancel.clone(),
                );
                let mut starting = std::pin::pin!(starting);
                let started = tokio::select! {
                    started = &mut starting => started,
                    () = &mut signal => {
                        // It gives up the leases it has taken, so the next
                        // process does not wait for them to expire.
                        cancel.cancel();
                        if let Some(started) = starting.await {
                            persister.finish(started, false).await;
                        }
                        None
                    }
                };
                match started {
                    Some(started) => Some((persister, started)),
                    // Stopped while waiting for a shard's lease: nothing
                    // has started yet.
                    None => return Ok(()),
                }
            }
            None => None,
        };
        // Without a coordinator the client numbers its generations itself,
        // above the ones of the sessions it resumes.
        #[cfg(feature = "persist")]
        let first_generation = match (&coordinator, &persisted) {
            (None, Some((_, started))) => started.continue_generation(),
            _ => first_generation,
        };
        if let Ok(events) = inner
            .router
            .states()
            .get::<crate::monetization::EntitlementEvents>()
        {
            events.attach(http.clone());
            #[cfg(feature = "cache")]
            if let Some(cache) = &inner.cache {
                events.attach_cache(Arc::clone(cache));
            }
            if let Some(interval) = events.reconcile_interval() {
                let (events, stop) = (events.clone(), cancel.clone());
                let application = capabilities.application_id;
                let _ = tracker.spawn(async move {
                    events
                        .run_reconciliation(application, interval, stop.cancelled())
                        .await;
                });
            }
        }
        let job_workers = inner
            .router
            .states()
            .get::<crate::jobs::Jobs>()
            .ok()
            .map(|jobs| {
                jobs.attach_metrics(inner.metrics.registry.clone());
                job_workers::JobWorkers::start(
                    crate::jobs::Jobs::clone(&jobs),
                    http.clone(),
                    inner.router.states(),
                    tracker.clone(),
                    cancel.clone(),
                    range,
                )
            });
        // Started once the shards are installed, further down.
        let task_runner = inner
            .router
            .states()
            .get::<crate::tasks::Tasks>()
            .ok()
            .map(|tasks| {
                let mut runner = tasks
                    .runner(Arc::clone(&inner.clock), http.clone())
                    .states(inner.router.states());
                if let Ok(store) = inner.router.states().get::<crate::store::Store>() {
                    runner = runner.store(crate::store::Store::clone(&store));
                }
                if let Ok(jobs) = inner.router.states().get::<crate::jobs::Jobs>() {
                    runner = runner.jobs(crate::jobs::Jobs::clone(&jobs));
                }
                runner
            });
        // Runs the handlers of the client's own signals, answering with
        // this run's REST client.
        let signals = inner.events.with_http(http.clone());
        let (sender, frames) = interaction::channel(INTERACTION_SLOTS);
        let limits = crate::event::Limits {
            clock: Arc::clone(&inner.clock),
            tracker: tracker.clone(),
            limit: inner.event_handler_timeout,
        };
        // What `departures` hears of the bot's guilds, when a handler wants
        // to know of the ones it left. A worker is not told which servers
        // there are.
        let store = inner.router.states().get::<crate::store::Store>().ok();
        let guild_notes = store
            .filter(|_| source.is_none() && inner.events.stores_guilds())
            .map(|store| (store, mpsc::unbounded_channel()));
        let mut dispatcher = inner.events.with_http(http.clone()).with_limits(limits);
        if let Some((_, (notes, _))) = &guild_notes {
            dispatcher = dispatcher.with_guild_notes(notes.clone());
        }
        let events = Executor::new(
            dispatcher,
            Arc::clone(&inner.clock),
            tracker.clone(),
            ExecutorConfig {
                max_concurrent_handlers: inner.max_concurrent_handlers,
                // Each handler has its own limit; this one catches a
                // middleware that never ends.
                handler_timeout: inner.events.longest_event(inner.event_handler_timeout),
                metrics: Some(inner.metrics.registry.clone() as _),
                ..ExecutorConfig::default()
            },
        );
        inner.metrics.set_executor(Some(events.clone()));
        // Collectors and awaited modals need the registry. Prefix commands
        // reach it and the View store through the router, to wait for
        // clicks on the messages they send.
        let components = crate::interaction::background::Components {
            waiters: rda_gateway::waiter::Registry::new(Arc::clone(&inner.clock)),
            views: crate::interaction::view::Views::new(
                Arc::clone(&inner.clock),
                tracker.clone(),
                crate::interaction::view::DEFAULT_VIEW_TIMEOUT,
            ),
        };
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> =
            Some(Arc::new(crate::event::WaitingDispatch {
                waiters: inner.router.states().get()?,
                own: inner.events.own_messages().clone(),
                components: components.waiters.clone(),
                http: http.clone(),
                outgoing: inner.router.middleware_chain(),
                executor: Arc::new(events),
            }));
        // The skew tracker sees live MESSAGE_CREATEs and where replays
        // begin and end.
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                Arc::new(crate::skew::SkewObserved {
                    tracker: inner.clock_skew.clone(),
                    inner: inner_dispatch,
                })
            },
        );
        // A guild the bot left loses its `GuildState` values.
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                match inner
                    .router
                    .states()
                    .get::<crate::interaction::guild_state::GuildValues>()
                {
                    Ok(values) => Arc::new(crate::interaction::guild_state::GuildStateEviction {
                        values,
                        inner: inner_dispatch,
                    }),
                    Err(_) => inner_dispatch,
                }
            },
        );
        // Guilds that arrive without all their members are requested, one
        // at a time per shard.
        let (executor, members) = match executor {
            Some(inner_dispatch) if inner.chunk_guilds && source.is_none() => {
                let (observed, notices) = start_chunking(inner, inner_dispatch, &tracker, &cancel);
                (Some(observed), Some(notices))
            }
            other => (other, None),
        };
        // Guilds, channels and threads the resolver fetched over REST are
        // forgotten when an event changes them.
        #[cfg(feature = "cache")]
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                match inner.router.states().get::<crate::resolve::RestMemo>() {
                    Ok(memo) => Arc::new(crate::resolve::MemoInvalidation {
                        memo: memo.0,
                        inner: inner_dispatch,
                    }),
                    Err(_) => inner_dispatch,
                }
            },
        );
        // The voice backend gets the bot's voice events before the lanes,
        // so a join does not wait behind a busy guild's queue.
        let voice = inner.voice.as_ref().map(|connector| {
            let shards = Arc::downgrade(inner);
            connector.attach(Arc::new(crate::voice::ShardVoiceSender {
                shards: Arc::new(move || {
                    shards.upgrade().map_or_else(Vec::new, |inner| {
                        inner
                            .shards
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                    })
                }),
            }));
            Arc::new(crate::voice::Backend::new(Arc::clone(connector)))
        });
        // The health monitor sees each event too: READY, guilds and
        // disconnects move the shards through their readiness. Each
        // generation of shards wraps the executor in both itself (see
        // `reshard`); what follows is for the events of an external source.
        let unobserved = executor.clone();
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                let observed = Arc::new(crate::health::Observed {
                    monitor: Arc::clone(&inner.health),
                    inner: inner_dispatch,
                    generation: None,
                });
                match &voice {
                    Some(voice) => Arc::new(crate::voice::Observed::new(
                        Arc::clone(voice),
                        observed,
                        None,
                    )),
                    None => observed,
                }
            },
        );
        // Asked again for the shard count when Discord requires more shards.
        let reshard_http = http.clone();
        if let Ok(background) = inner
            .router
            .states()
            .get::<crate::interaction::background::Background>()
        {
            background.attach_components(components.clone());
        }
        let worker = InteractionWorker::new(
            http,
            Arc::clone(&inner.router),
            Arc::clone(&inner.clock),
            tracker.clone(),
            WorkerConfig {
                waiters: Some(components.waiters),
                views: Some(components.views),
                clock_skew: Some(inner.clock_skew.clone()),
                watch: inner.watch.get().cloned(),
                max_concurrent: inner.max_concurrent_interactions,
                ..WorkerConfig::default()
            },
        );
        #[cfg(feature = "redis-broker")]
        if let Some(link) = &inner.claim_link {
            worker.link_claims(link);
        }
        self.interactor().attach(
            &worker,
            capabilities.application_id,
            Arc::clone(&inner.clock),
        );
        let worker_cancel = cancel.clone();
        // Tracked: shutdown waits for it.
        let _ = tracker.spawn(async move { worker.run(frames, worker_cancel).await });

        match &source {
            Some(_) => inner.health.worker(),
            None => inner
                .health
                .set_shards(range.shards(), inner.intents.contains(Intents::GUILDS)),
        }
        // A queue set in the builder, else the one a store shared between
        // processes (Redis) brings, paces IDENTIFY for every process;
        // otherwise this process paces its own shards.
        let queue = inner
            .identify_queue
            .clone()
            .or_else(|| {
                let store = inner.router.states().get::<crate::store::Store>().ok()?;
                store.identify_queue().cloned()
            })
            .unwrap_or_else(|| Arc::new(MemoryIdentifyQueue::new(Arc::clone(&inner.clock))));
        let (exits, mut exited) = mpsc::unbounded_channel::<reshard::Exit>();
        let overlap = rda_gateway::shard::overlap::Overlap::new(
            Arc::clone(&inner.clock),
            rda_gateway::shard::overlap::DEFAULT_OVERLAP_WINDOW,
        );
        // Tells the handlers once that every shard is ready. A worker runs
        // no shards.
        if source.is_none()
            && let Some(dispatch) = unobserved.clone()
        {
            let (health, clock) = (Arc::clone(&inner.health), Arc::clone(&inner.clock));
            let (first, stop) = (range.start(), cancel.clone());
            // Tracked, and it ends with the cancellation: it holds the
            // executor, and so the REST client shutdown waits for.
            let _ = tracker.spawn(async move {
                let shards = tokio::select! {
                    shards = health.all_ready() => shards,
                    () = stop.cancelled() => return,
                };
                tracing::info!(shards, "every shard is ready");
                let notice = Payload::Lifecycle(Lifecycle::all_shards_ready(shards));
                let _ = dispatch.try_dispatch(Envelope::new(first, clock.mono(), notice));
            });
        }
        // Servers left while the bot was offline are found by comparing with
        // the stored ones.
        let guilds = Arc::new(match (guild_notes, &unobserved) {
            (Some((store, (notes, heard))), Some(dispatch)) => {
                let departures = crate::departures::Departures {
                    store: (*store).clone(),
                    http: reshard_http.clone(),
                    clock: Arc::clone(&inner.clock),
                    dispatch: Arc::clone(dispatch),
                    application: capabilities.application_id,
                    max_concurrency,
                };
                let stop = cancel.clone();
                // Tracked: shutdown waits for it.
                let _ = tracker.spawn(async move { departures.run(heard, stop.cancelled()).await });
                crate::joins::KnownGuilds::stored(notes)
            }
            _ => crate::joins::KnownGuilds::default(),
        });
        let launcher = Arc::new(reshard::Launcher {
            guilds: Arc::clone(&guilds),
            inner: Arc::clone(inner),
            executor: unobserved,
            voice: voice.clone(),
            queue,
            gateway_url,
            interactions: sender.clone(),
            tracker: tracker.clone(),
            stop: cancel.clone(),
            overlap: overlap.clone(),
            starts: starts.clone(),
            current: Arc::new(std::sync::atomic::AtomicU64::new(first_generation)),
            exits: exits.clone(),
            job_workers,
            members,
        });
        // Shards with a stored session resume and take no session start.
        #[cfg(feature = "persist")]
        let resuming = persisted.as_ref().map_or(0, |(_, started)| {
            started
                .resume
                .iter()
                .filter(|stored| stored.is_some())
                .count()
        });
        #[cfg(not(feature = "persist"))]
        let resuming = 0;
        let identifying = (range.end() - range.start())
            .saturating_sub(u32::try_from(resuming).unwrap_or(u32::MAX));
        // Refused before any shard starts, so none of the reserve is used.
        let mut refused = starts
            .as_ref()
            .and_then(|starts| starts.check_mass(identifying).err());
        if let Some(starts) = starts.clone().filter(|_| refused.is_none()) {
            let stop = cancel.clone();
            // Tracked: shutdown waits for it.
            let _ = tracker.spawn(async move { starts.run_refresh(stop.cancelled()).await });
        }
        // A worker runs no shards of its own.
        let mut active = (source.is_none() && refused.is_none()).then(|| {
            launcher.launch(
                first_generation,
                range,
                Arc::new(overlap.generation()),
                &mut |number, options| {
                    #[cfg(feature = "persist")]
                    if let Some((_, started)) = &mut persisted {
                        let index = (number - range.start()) as usize;
                        options.resume = started.resume[index].take();
                        // Discord does not list the guilds of a resumed
                        // session; the restored cache knows them.
                        #[cfg(feature = "cache")]
                        if options.resume.is_some()
                            && let Some(cache) = &inner.cache
                        {
                            guilds.restore(first_generation, number, cache.guild_ids());
                        }
                        options.park = Some(started.parks[index].clone());
                    }
                    let _ = (number, options);
                },
            )
        });
        let handles = active
            .as_mut()
            .map(|generation| std::mem::take(&mut generation.handles))
            .unwrap_or_default();
        // The processing tasks hold the executor now. Keeping it here would
        // keep its REST client, and so the client's own task, alive through
        // shutdown.
        #[cfg(rda_worker)]
        let mut source_stopped = source.map(|make| {
            let stages = Arc::clone(inner);
            let target = Arc::downgrade(inner);
            let install: worker::InstallShards = Box::new(move |handles| {
                if let Some(inner) = target.upgrade() {
                    *inner
                        .shards
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = handles;
                }
            });
            worker::start(
                make,
                #[cfg(feature = "cache")]
                inner.cache.clone(),
                executor.clone(),
                move || stages.stages(),
                sender.clone(),
                install,
                &inner.clock,
                &tracker,
                &cancel,
            )
        });
        #[cfg(not(rda_worker))]
        let mut source_stopped: Option<tokio::sync::oneshot::Receiver<Result>> = None;
        drop((sender, exits, executor));
        // A worker's handles come from its source once the shard count is
        // known; this must not overwrite them.
        if source.is_none() {
            *inner
                .shards
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = handles;
        }
        // After the shards are installed, so a task's first run can
        // already reach them (to set the presence, for example).
        if let Some(runner) = task_runner {
            let stop = cancel.clone();
            // Tracked: shutdown waits for the running tasks.
            let _ = tracker.spawn(async move { runner.run(stop.cancelled()).await });
        }

        // Subscribed now: reloads asked for before this run are not seen.
        let mut requested = inner.reloads.subscribe();
        let reloads = async {
            while requested.changed().await.is_ok() {
                // Before the handlers, so they see the new configuration.
                if let Some(config) = &inner.config {
                    config.reload();
                }
                if let Some(work) = signals.signal(ClientSignal::Reload) {
                    // Tracked: shutdown waits for it.
                    let _ = tracker.spawn(work);
                }
            }
            // The client holds the sender, so this is not reached; never
            // end the run because of it.
            std::future::pending::<()>().await;
        };
        let mut source_failed: Option<String> = None;
        // Resharding in one process replaces the whole shard set, so it
        // needs automatic sharding. (Processes that share a store reshard
        // together: see `coordinate`.)
        let reshards = inner.auto_reshard && inner.shard_range.is_none();
        // Shards whose session lease was lost, to stop; and shards whose
        // lease was taken again, to start anew.
        #[cfg(feature = "persist")]
        let mut lost = persisted.is_some().then_some(lost_receiver);
        #[cfg(not(feature = "persist"))]
        let mut lost: Option<mpsc::UnboundedReceiver<std::convert::Infallible>> = None;
        let (reacquired_tx, mut reacquired) = mpsc::unbounded_channel::<(u64, u32, u64)>();
        let mut reloads = Box::pin(reloads);
        let mut preparing: Option<reshard::Preparing> = None;
        // Resharding across processes: the request for a new generation
        // under way, this process's held part of the generation being
        // prepared, the cut-over waiting for it, and whether one of its
        // shards got 4011. With persisted sessions, the held part first
        // takes its session leases in the new generation (`acquiring`),
        // which it keeps in `held_sessions`.
        let mut requesting: Option<coordinate::Requesting> = None;
        let mut held: Option<(reshard::Generation, Option<Arc<reshard::ReadyWatch>>)> = None;
        let mut pending_cutover: Option<(u64, u32)> = None;
        let mut acquiring: Option<
            std::pin::Pin<Box<dyn Future<Output = coordinate::Acquired> + Send>>,
        > = None;
        #[cfg(feature = "persist")]
        let mut held_sessions: Option<crate::persist::Started> = None;
        let mut sharding_required = false;
        if first_generation > 0 {
            inner.metrics.registry.set(
                rda_base::metrics::GATEWAY_SHARD_GENERATION,
                &[],
                first_generation as f64,
            );
        }
        let fatal = loop {
            if let Some(reason) = refused.take() {
                tracing::error!("the shards do not start: {reason}");
                break Some(reason);
            }
            // The cut-over, once this process's part of the new generation
            // runs.
            if let Some((number, _)) = pending_cutover
                && held
                    .as_ref()
                    .is_some_and(|(prepared, _)| prepared.number == number)
            {
                pending_cutover = None;
                let (mut generation, _) = held.take().expect("checked");
                tracing::info!(
                    generation = generation.number,
                    shards = %generation.range,
                    "every process of the bot has its new shards connected: cutting over"
                );
                overlap.open();
                let serving = active.as_ref().map_or(0..0, |old| old.shards.clone());
                launcher.release(&generation, serving);
                // The old shards' handles, to stop them after the grace
                // period; the new ones take their place now.
                let retiring = inner
                    .shards
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                launcher.install(&mut generation);
                inner
                    .metrics
                    .registry
                    .increment(rda_base::metrics::GATEWAY_RESHARDS_TOTAL, &["cut_over"]);
                sharding_required = false;
                // The new generation's leases serve from now on; the old
                // ones are released once its shards have closed.
                #[cfg(feature = "persist")]
                let release: Option<rda_base::rt::BoxFuture<'static, ()>> =
                    match (&mut persisted, held_sessions.take()) {
                        (Some((persister, started)), Some(new)) => {
                            let old = std::mem::replace(started, new);
                            let persister = Arc::clone(persister);
                            Some(Box::pin(async move { persister.finish(old, false).await }))
                        }
                        _ => None,
                    };
                #[cfg(not(feature = "persist"))]
                let release: Option<rda_base::rt::BoxFuture<'static, ()>> = None;
                if let Some(old) = active.replace(generation) {
                    // Kept serving for a moment, until every process has
                    // seen the cut-over.
                    coordinate::retire(
                        old,
                        retiring,
                        release,
                        overlap.clone(),
                        Arc::clone(&inner.clock),
                        &cancel,
                        &tracker,
                    );
                }
            }
            let current = active.as_ref().map_or(0, |generation| generation.number);
            // With persisted sessions, the leases of this process's part of
            // a new generation are taken before its shards start.
            #[cfg(feature = "persist")]
            if acquiring.is_none()
                && held.is_none()
                && let (Some((persister, _)), Some(coordinator)) = (&persisted, &coordinator)
                && let Some((number, total)) =
                    coordinate::wanted(coordinator, pending_cutover, current)
                && let Some(slice) = coordinator.range_for(total)
            {
                acquiring = Some(Box::pin(Arc::clone(persister).start(
                    slice,
                    number,
                    false,
                    lost_leases.clone(),
                    cancel.clone(),
                )));
            }
            tokio::select! {
                () = &mut signal => break None,
                () = cancel.cancelled() => break None,
                exit = exited.recv(), if source.is_none() => match exit {
                    Some((generation, shard, ShardExit::Fatal(FatalReason::ShardingRequired)))
                        if generation >= current && coordinator.is_some() =>
                    {
                        let coordinator = coordinator.as_ref().expect("guarded");
                        if generation > current {
                            // Discord's count moved on while the new shards
                            // connected: give the generation up and ask again.
                            tracing::warn!(
                                generation,
                                shard,
                                "Discord requires more shards than the new generation has; giving \
                                 it up"
                            );
                            coordinate::abandon(coordinator.store().clone(), generation, &tracker);
                            sharding_required = true;
                            continue;
                        }
                        inner.health.disconnected(shard, false);
                        sharding_required = true;
                        if requesting.is_none()
                            && coordinator.last().is_some_and(|last| last.next.is_none())
                        {
                            requesting = Some(coordinate::request(
                                coordinator,
                                &reshard_http,
                                &inner.clock,
                                inner.shard_multiple,
                                starts.clone(),
                            ));
                        }
                    }
                    Some((generation, _, ShardExit::Fatal(FatalReason::ShardingRequired)))
                        if generation == current && reshards =>
                    {
                        if preparing.is_some() {
                            // Another old shard: the new generation is on its way.
                            continue;
                        }
                        let old = active.as_ref().map_or(1, |generation| generation.range.total());
                        let (launcher, http) = (Arc::clone(&launcher), reshard_http.clone());
                        #[cfg(feature = "persist")]
                        let leasing = persisted.as_ref().map(|(persister, started)| {
                            reshard::leasing(persister, started, &cancel)
                        });
                        #[cfg(not(feature = "persist"))]
                        let leasing = None;
                        preparing = Some(Box::pin(async move {
                            launcher.prepare(http, current + 1, old, leasing).await
                        }));
                    }
                    // A shard of the running or the preparing generation.
                    Some((generation, _, ShardExit::Fatal(reason))) if generation >= current => {
                        break Some(reason);
                    }
                    // Stopped because its session lease was lost: started
                    // again once the lease is back.
                    Some((generation, shard, ShardExit::Stopped { epoch, .. })) if generation == current => {
                        launcher.announce_stopped(shard);
                        inner.health.disconnected(shard, true);
                        #[cfg(feature = "persist")]
                        if let Some((persister, started)) = &persisted {
                            persister.reacquire_later(
                                started,
                                shard,
                                epoch,
                                &cancel,
                                &tracker,
                                reacquired_tx.clone(),
                            );
                        }
                        let _ = epoch;
                    }
                    // A replaced generation's shards closing.
                    Some((generation, _, _)) if generation != current => {}
                    _ => break None,
                },
                Some(gone) = async { lost.as_mut().expect("guarded").recv().await },
                    if lost.is_some() =>
                {
                    #[cfg(feature = "persist")]
                    {
                        inner.metrics.registry.increment(
                            rda_base::metrics::GATEWAY_SESSION_LEASE_LOST_TOTAL,
                            &[&gone.shard.to_string(), gone.reason],
                        );
                        // The shards of both generations rely on it.
                        if preparing.is_some() {
                            let error = reshard::lease_lost(gone.shard);
                            tracing::error!(error = %error.message, "cannot reshard");
                            break Some(error.reason);
                        }
                        // A shard of the generation being prepared: without
                        // it this process's part cannot take over, even if
                        // it was reported ready already. The part is given
                        // up as a whole; if the generation goes on, the
                        // part starts again with new leases (see
                        // `acquiring`). A loss of leases given back since
                        // says nothing about the ones held now.
                        if let Some(started) = held_sessions.take_if(|started| {
                            started.generation() == gone.generation && !started.holds(gone.shard)
                        }) {
                            tracing::warn!(
                                generation = gone.generation,
                                shard = gone.shard,
                                "lost the session lease of a new shard; giving the new shard \
                                 generation up"
                            );
                            if let Some((prepared, _)) = held.take() {
                                launcher.discard(&prepared, active.as_ref());
                            }
                            inner.metrics.registry.increment(
                                rda_base::metrics::GATEWAY_RESHARDS_TOTAL,
                                &["aborted"],
                            );
                            if let Some(coordinator) = &coordinator {
                                coordinate::abandon(
                                    coordinator.store().clone(),
                                    gone.generation,
                                    &tracker,
                                );
                            }
                            if let Some((persister, _)) = &persisted {
                                let persister = Arc::clone(persister);
                                // Tracked: shutdown waits for the release.
                                let _ = tracker
                                    .spawn(async move { persister.finish(started, false).await });
                            }
                            continue;
                        }
                        // A replaced generation's shards are closing anyway.
                        let serving = active.as_ref().map_or(0, |generation| generation.number);
                        let handle = (gone.generation == serving)
                            .then(|| {
                                inner
                                    .shards
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .get(gone.shard as usize)
                                    .cloned()
                            })
                            .flatten();
                        // A shard that already stopped is started again
                        // only while the lease is held (checked then).
                        if let Some(handle) = handle {
                            handle.stop();
                        }
                    }
                    #[cfg(not(feature = "persist"))]
                    match gone {}
                }
                Some((number, shard, epoch)) = reacquired.recv() => {
                    #[cfg(feature = "persist")]
                    if let (Some((persister, started)), Some(generation)) = (&persisted, &active)
                        && generation.number == number
                        && started.generation() == number
                    {
                        if started.holds(shard) {
                            let park = started.parks[started.index(shard)].clone();
                            let presence = inner.presences.version();
                            let handle = launcher.relaunch(
                                generation,
                                shard,
                                Arc::new(overlap.generation()),
                                &mut |_, options| {
                                    options.park = Some(park.clone());
                                    // Above the stopped shard's epochs, so
                                    // the cache does not take the new
                                    // session's events for repeats.
                                    options.epoch_base = epoch;
                                },
                            );
                            if let Some(slot) = inner
                                .shards
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .get_mut(shard as usize)
                            {
                                *slot = handle;
                            }
                            launcher.catch_up_presence(presence);
                        } else {
                            // Lost again before the shard started.
                            persister.reacquire_later(
                                started,
                                shard,
                                epoch,
                                &cancel,
                                &tracker,
                                reacquired_tx.clone(),
                            );
                        }
                    }
                    let _ = (number, shard, epoch);
                }
                step = async { coordinator.as_mut().expect("guarded").step().await },
                    if coordinator.is_some() =>
                {
                    let coordinator = coordinator.as_ref().expect("guarded");
                    match step {
                        coordinate::Step::Prepare { generation, total, .. } if generation == current + 1 => {
                            // With persisted sessions the shards start once
                            // their leases are taken (see `acquiring`).
                            #[cfg(feature = "persist")]
                            let leased = persisted.is_some();
                            #[cfg(not(feature = "persist"))]
                            let leased = false;
                            if held.is_none()
                                && !leased
                                && let Some(slice) = coordinator.range_for(total)
                            {
                                tracing::info!(
                                    generation,
                                    shards = %slice,
                                    "starting this process's part of the new shard generation"
                                );
                                let (prepared, watch) =
                                    launcher.launch_held(generation, slice, &mut |_, _| {});
                                coordinate::report_ready(
                                    coordinator.store().clone(),
                                    generation,
                                    slice,
                                    Arc::clone(&watch),
                                    Arc::clone(&inner.clock),
                                    &tracker,
                                    &prepared.cancel,
                                );
                                held = Some((prepared, Some(watch)));
                            }
                        }
                        coordinate::Step::CutOver { generation, total, .. } if generation == current + 1 => {
                            // Done at the top of the loop once this process's
                            // part runs.
                            pending_cutover = Some((generation, total));
                            #[cfg(feature = "persist")]
                            let leased = persisted.is_some() && coordinator.range_for(total).is_some();
                            #[cfg(not(feature = "persist"))]
                            let leased = false;
                            if held.is_none() && !leased {
                                // This process missed the preparation (or runs
                                // none of the new shards): start its part now.
                                held = Some(coordinate::launch_late(&launcher, generation, total, coordinator));
                            }
                        }
                        coordinate::Step::Abandoned { generation, .. } => {
                            if let Some((prepared, _)) = held.take_if(|(prepared, _)| prepared.number == generation) {
                                launcher.discard(&prepared, active.as_ref());
                                inner.metrics.registry.increment(
                                    rda_base::metrics::GATEWAY_RESHARDS_TOTAL,
                                    &["aborted"],
                                );
                            }
                            #[cfg(feature = "persist")]
                            if let (Some((persister, _)), Some(started)) = (&persisted, held_sessions.take()) {
                                let persister = Arc::clone(persister);
                                // Tracked: shutdown waits for the release.
                                let _ = tracker.spawn(async move { persister.finish(started, false).await });
                            }
                            if sharding_required && requesting.is_none() {
                                requesting = Some(coordinate::request(
                                    coordinator,
                                    &reshard_http,
                                    &inner.clock,
                                    inner.shard_multiple,
                                    starts.clone(),
                                ));
                            }
                        }
                        coordinate::Step::Prepare { generation, .. }
                        | coordinate::Step::CutOver { generation, .. }
                            if generation > current + 1 =>
                        {
                            let error = coordinate::left_behind(current, generation);
                            tracing::error!(error = %error.message, "cannot reshard");
                            break Some(error.reason);
                        }
                        _ => {}
                    }
                }
                acquired = async { acquiring.as_mut().expect("guarded").await },
                    if acquiring.is_some() =>
                {
                    #[cfg(feature = "persist")]
                    {
                        acquiring = None;
                    }
                    #[cfg(feature = "persist")]
                    if let (Some(started), Some(coordinator), Some((persister, _))) =
                        (acquired, coordinator.as_ref(), &persisted)
                    {
                        let (number, slice) = (started.generation(), started.range());
                        // One may have been lost while the others were
                        // taken: then all are taken again.
                        let complete = slice.shards().all(|shard| started.holds(shard));
                        if held.is_none()
                            && complete
                            && coordinate::wanted(coordinator, pending_cutover, current)
                                == Some((number, slice.total()))
                        {
                            tracing::info!(
                                generation = number,
                                shards = %slice,
                                "starting this process's part of the new shard generation"
                            );
                            let parks = started.parks.clone();
                            let (prepared, watch) = launcher.launch_held(number, slice, &mut |shard, options| {
                                options.park = Some(parks[(shard - slice.start()) as usize].clone());
                            });
                            coordinate::report_ready(
                                coordinator.store().clone(),
                                number,
                                slice,
                                Arc::clone(&watch),
                                Arc::clone(&inner.clock),
                                &tracker,
                                &prepared.cancel,
                            );
                            held = Some((prepared, Some(watch)));
                            held_sessions = Some(started);
                        } else {
                            // Given up or replaced while the leases were taken.
                            let persister = Arc::clone(persister);
                            // Tracked: shutdown waits for the release.
                            let _ = tracker.spawn(async move { persister.finish(started, false).await });
                        }
                    }
                    #[cfg(not(feature = "persist"))]
                    match acquired {}
                }
                requested = async { requesting.as_mut().expect("guarded").await },
                    if requesting.is_some() =>
                {
                    requesting = None;
                    match requested {
                        Ok(true) => inner.metrics.registry.increment(
                            rda_base::metrics::GATEWAY_RESHARDS_TOTAL,
                            &["requested"],
                        ),
                        Ok(false) => {}
                        Err(error) => {
                            tracing::error!(error = %error.message, "cannot reshard");
                            break Some(error.reason);
                        }
                    }
                }
                generation = async { preparing.as_mut().expect("guarded").await },
                    if preparing.is_some() =>
                {
                    preparing = None;
                    let mut generation = match generation {
                        Ok(generation) => generation,
                        Err(error) => {
                            tracing::error!(error = %error.message, "cannot reshard");
                            break Some(error.reason);
                        }
                    };
                    let range = generation.range;
                    tracing::info!(
                        shards = range.total(),
                        "every shard of the new generation is connected: cutting over"
                    );
                    // The new shards' sessions are the ones to save from now
                    // on. The old shards stop on request, which ends their
                    // sessions: cancelled ones would leave them to resume.
                    #[cfg(feature = "persist")]
                    if let Some((_, started)) = &mut persisted {
                        started.cut_over(
                            generation.number,
                            range,
                            std::mem::take(&mut generation.parks),
                        );
                        for handle in &*inner
                            .shards
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                        {
                            handle.stop();
                        }
                    }
                    launcher.install(&mut generation);
                    if let Some(old) = active.replace(generation) {
                        old.cancel.cancel();
                    }
                    let (overlap, clock, stop) =
                        (overlap.clone(), Arc::clone(&inner.clock), cancel.clone());
                    // Tracked: it ends with the window or at shutdown.
                    let _ = tracker.spawn(async move {
                        tokio::select! {
                            () = clock.sleep(rda_gateway::shard::overlap::DEFAULT_OVERLAP_WINDOW) => {}
                            () = stop.cancelled() => {}
                        }
                        overlap.close();
                    });
                }
                stopped = async { source_stopped.as_mut().expect("guarded").await },
                    if source_stopped.is_some() => match stopped {
                    Ok(Err(error)) => {
                        source_failed = Some(error.to_string());
                        break None;
                    }
                    _ => break None,
                },
                () = &mut reloads => break None,
            }
        };
        let job_grace = launcher.job_workers.as_ref().map(|workers| workers.grace());
        // They hold the REST client, whose task shutdown waits for.
        drop((
            preparing,
            requesting,
            held,
            acquiring,
            coordinator,
            reloads,
            launcher,
            reshard_http,
            starts,
            reacquired_tx,
        ));
        match (&fatal, &source_failed) {
            (Some(reason), _) => {
                inner.metrics.fatal(metrics::fatal_reason(*reason));
                // Also the shards that waited for a larger generation.
                if let (Some(voice), Some(generation)) = (&voice, &active) {
                    voice.closed(generation.shards.clone());
                }
                inner
                    .health
                    .fatal(format!("a shard stopped for good: {reason}"));
            }
            (None, Some(error)) => inner
                .health
                .fatal(format!("the event source stopped for good: {error}")),
            (None, None) => inner.health.draining(),
        }
        tracing::info!("shutting down: waiting for running handlers");
        // The metrics hold a clone of the event executor for scrapes; its
        // ordering-key tasks end only when every clone is gone, so let go
        // of it before waiting for them.
        inner.metrics.set_executor(None);
        if let Some(work) = signals.signal(ClientSignal::Shutdown) {
            // Tracked: shutdown waits for it.
            let _ = tracker.spawn(work);
        }
        // Like the executor, it holds the REST client, whose task shutdown
        // waits for.
        drop(signals);
        // So does an entitlement stream, which outlives the client in the
        // router's state and in the clones handed out.
        if let Ok(events) = inner
            .router
            .states()
            .get::<crate::monetization::EntitlementEvents>()
        {
            events.detach();
        }
        cancel.cancel();
        inner.presences.clear();
        let tasks = inner.router.states().get::<crate::tasks::Tasks>();
        let allowance = shutdown_allowance(
            inner.shutdown_grace,
            tasks.ok().and_then(|tasks| tasks.grace()),
            job_grace,
        );
        let stopped = tracker.shutdown(&*inner.clock, allowance).await;
        // After the drain: the watermarks now cover every finished handler.
        #[cfg(feature = "persist")]
        if let Some((persister, started)) = persisted {
            persister.finish(started, fatal.is_none()).await;
            // The part of a generation being prepared is saved too: if it
            // takes over while this process is down, the next start
            // resumes it.
            if let Some(prepared) = held_sessions {
                persister.finish(prepared, fatal.is_none()).await;
            }
        }

        inner.events.close_streams();
        run_stopped(inner).await;
        if let Some(reason) = fatal {
            return Err(Error::from(ShardStopped {
                reason,
                // The next start asks Discord for the shard count again.
                restart_helps: reason == FatalReason::ShardingRequired
                    && inner.shard_range.is_none(),
            }));
        }
        if let Some(error) = source_failed {
            return Err(Error::internal(format!(
                "the event source stopped for good: {error}"
            )));
        }
        stopped.map_err(|_| {
            Error::internal(format!(
                "some handlers were still running {allowance:?} after shutdown began"
            ))
        })
    }
}

/// The error of [`Client::run`] after a shard stopped for good: its
/// [`Culprit`](crate::error::Culprit) is the configuration, except for a
/// used-up session start limit, which may be retried after its reset, and
/// for a shard count Discord chooses anew at the next start.
#[derive(Debug)]
pub(crate) struct ShardStopped {
    pub(crate) reason: FatalReason,
    /// Starting the client again, with the same configuration, is enough.
    pub(crate) restart_helps: bool,
}

#[cfg(test)]
impl ShardStopped {
    /// A shard stopped by the configuration, for tests.
    pub(crate) fn new(reason: FatalReason) -> Self {
        Self {
            reason,
            restart_helps: false,
        }
    }
}

impl std::fmt::Display for ShardStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a shard stopped for good: {} (see {})",
            if self.restart_helps {
                "the bot is in too many guilds for its shard count; start it again, and it uses the \
                 count Discord recommends now"
                    .to_owned()
            } else {
                self.reason.to_string()
            },
            self.reason.docs_url()
        )
    }
}

impl std::error::Error for ShardStopped {}

/// The error of [`Client::run`] when the application does not have a
/// privileged intent the bot requests, found before any shard connects
/// (the gateway would close with 4014). Its
/// [`Culprit`](crate::error::Culprit) is the configuration, like that
/// close code's.
///
/// Holds each intent with who asked for it
/// ([`IntentSources::describe`](intent_sources::IntentSources::describe)).
#[derive(Debug)]
pub(crate) struct MissingIntents(pub(crate) Vec<String>);

impl std::fmt::Display for MissingIntents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the privileged intent(s) {} are not enabled for this bot; enable them in the \
             Developer Portal under Bot > Privileged Gateway Intents, or remove what asks for \
             them, named in parentheses (see {})",
            self.0.join(", "),
            FatalReason::DisallowedIntents.docs_url()
        )
    }
}

impl std::error::Error for MissingIntents {}

impl Client {
    /// The shards to run: the range, the total, the bot's
    /// `max_concurrency` and the gateway URL, from `GET /gateway/bot` and
    /// the configured range.
    async fn shard_plan(
        &self,
        http: &Http,
    ) -> Result<(
        crate::config::ShardRange,
        u32,
        u32,
        String,
        rda_model::gateway::GatewayBotSessionStartLimit,
    )> {
        let inner = &self.inner;
        let gateway = http
            .api()
            .get_bot_gateway()
            .await
            .map_err(|error| Error::from(error).context("reading the gateway URL"))?;
        // discord: developers/events/gateway.mdx, "Sharding" and "Session Start
        // Limit": the recommended shard count, and identifies allowed at
        // once per 5 s.
        let range = match inner.shard_range {
            Some(range) => range,
            None => {
                crate::config::ShardRange::full(u32::try_from(gateway.shards.max(1)).unwrap_or(1))
                    .ok_or_else(|| Error::internal("Discord recommended zero shards"))?
            }
        };
        let total = range.total();
        if let Some(multiple) = inner
            .shard_multiple
            .filter(|&multiple| multiple != 0 && total % multiple != 0)
        {
            return Err(Error::setup(shard_multiple_problem(total, multiple)));
        }
        let max_concurrency =
            u32::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(1);
        if !range.is_aligned(max_concurrency) {
            // discord: developers/events/gateway.mdx, "Max Concurrency": the identify
            // bucket of a shard is `shard_id % max_concurrency`.
            return Err(Error::setup(format!(
                "the shard range {range} does not own whole identify buckets: this bot's \
                     max_concurrency is {max_concurrency}, so a range must start at a multiple of \
                     it and end at one or at the total; for example run {max_concurrency} or a \
                     multiple of it per process"
            )));
        }
        Ok((
            range,
            total,
            max_concurrency,
            gateway.url.to_string(),
            gateway.session_start_limit,
        ))
    }

    /// The coordinator through which this process reshards together with
    /// the bot's other processes: when it runs a shard range (not every
    /// shard), resharding is on, and its store is shared between
    /// processes. Persisted sessions are kept per shard generation.
    /// `runs_shards` is false for a worker.
    fn coordinator(
        &self,
        range: crate::config::ShardRange,
        runs_shards: bool,
    ) -> Option<coordinate::Coordinator> {
        let inner = &self.inner;
        if !runs_shards || !inner.auto_reshard || inner.shard_range.is_none() {
            return None;
        }
        let store = inner.router.states().get::<crate::store::Store>().ok()?;
        store.is_shared().then(|| {
            coordinate::Coordinator::new(
                rda_store::generation::GenerationStore::new(Arc::clone(store.kv())),
                Arc::clone(&inner.clock),
                range,
            )
        })
    }

    /// The session persister of this run, if sessions are persisted.
    #[cfg(feature = "persist")]
    fn persister(&self) -> Option<Arc<crate::persist::Persister>> {
        let inner = &self.inner;
        let persistence = inner.persistence.clone()?;
        let store = inner.router.states().get::<crate::store::Store>().ok()?;
        // Unique per run: the process, the start time and this client.
        let owner = format!(
            "{}-{}-{:p}",
            std::process::id(),
            inner.clock.wall().as_unix_millis(),
            Arc::as_ptr(inner)
        );
        Some(Arc::new(crate::persist::Persister::new(
            &store,
            persistence,
            Arc::clone(&inner.clock),
            owner,
            inner.token.clone(),
            inner.intents,
            #[cfg(feature = "cache")]
            inner.cache.clone(),
        )))
    }
}

/// Reads the IDs of the registered commands for `commands`, changing
/// nothing on Discord.
async fn read_command_ids(
    inner: &Inner,
    start: &start_up::StartUp<'_>,
    http: &Http,
    application: rda_model::id::ApplicationId,
    sync: CommandSync,
    commands: &[CommandSpec],
) -> Result {
    let sync = sync.force().dry_run();
    let report = start
        .repeat(
            "reading the registered commands",
            start_up::sync_class,
            || http.sync_commands(application, &sync, commands),
        )
        .await
        .map_err(|error| Error::from(error).context("reading the registered commands"))?;
    inner.command_ids.replace(&report.commands);
    Ok(())
}

/// After a sync to the dev guild: warns about global commands, which the
/// guild shows next to its own ([`DevMode::GuildOnly`]), or removes them
/// ([`DevMode::ClearGlobal`]).
async fn dev_guild_globals(
    inner: &Inner,
    http: &Http,
    application: rda_model::id::ApplicationId,
) -> Result {
    match inner.dev_mode {
        DevMode::GuildOnly => {
            // Only a hint: a failed read must not stop startup.
            if let Ok(globals) = http.api().list_application_commands(application).await
                && !globals.is_empty()
            {
                tracing::warn!(
                    global = globals.len(),
                    "the dev guild also shows the bot's {} global command(s) next to its own; \
                     remove them with `.dev_mode(DevMode::ClearGlobal)` or \
                     `Http::clear_commands`",
                    globals.len()
                );
            }
        }
        DevMode::ClearGlobal if inner.dry_run.is_some() => {
            tracing::info!("dry run: the global commands are not cleared (dev mode `ClearGlobal`)");
        }
        DevMode::ClearGlobal => {
            // Keeps an Activity's entry point command, which Discord
            // refuses to remove in an overwrite.
            let entry_points: Vec<_> = inner
                .commands
                .iter()
                .filter(|spec| spec.kind() == CommandKind::EntryPoint)
                .cloned()
                .collect();
            let sync = CommandSync::global().force().allow_mass_delete();
            http.sync_commands(application, &sync, &entry_points)
                .await
                .map_err(|error| Error::from(error).context("clearing the global commands"))?;
            tracing::info!("cleared the global commands (dev mode `ClearGlobal`)");
        }
    }
    Ok(())
}

/// What a debug build that syncs its commands to the
/// [dev guild](ClientBuilder::dev_guild) does with the bot's global
/// commands. A guild shows both its own and the global commands, so a dev
/// guild of a bot that also has global commands lists each twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DevMode {
    /// Syncs to the dev guild and leaves the global commands alone,
    /// logging a warning when there are any. The default: the global
    /// commands may be what the bot's users use.
    #[default]
    GuildOnly,
    /// Syncs to the dev guild and removes every global command (except an
    /// Activity's entry point command). Only for a development
    /// application that no one else uses.
    ClearGlobal,
}

/// The signing key in the environment variable `variable` or the file
/// `{variable}_FILE` names, read through `lookup`; the error says what to
/// set and never contains the secret.
#[cfg(any(feature = "gateway", feature = "flows"))]
fn views_key_from(
    variable: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> std::result::Result<rda_rt::crypto::SigningKey, String> {
    use rda_rt::crypto::{MIN_SECRET_LEN, SigningKey};
    let file_variable = format!("{variable}_FILE");
    let present = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
    let (secret, source) = match (present(variable), present(&file_variable)) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "both {variable} and {file_variable} are set; keep one of them for the \
                 persistent View signing key"
            ));
        }
        (Some(secret), None) => (secret.trim().to_owned(), variable.to_owned()),
        (None, Some(path)) => {
            let path = path.trim();
            let text = std::fs::read_to_string(path).map_err(|error| {
                format!("cannot read the persistent View signing key file {path} ({file_variable}): {error}")
            })?;
            (
                text.trim().to_owned(),
                format!("the file in {file_variable}"),
            )
        }
        (None, None) => {
            return Err(format!(
                "no signing key for persistent Views and flows: set {variable} (or \
                 {file_variable}, naming a file) to at least {MIN_SECRET_LEN} random bytes, \
                 such as the output of `openssl rand -base64 48`"
            ));
        }
    };
    SigningKey::new('A', secret.as_bytes()).map_err(|_| {
        format!(
            "the persistent View signing key in {source} has {} bytes; use at least \
             {MIN_SECRET_LEN} random bytes, such as the output of `openssl rand -base64 48`",
            secret.len()
        )
    })
}

/// The crash-loop marker of the client in `inner` in `store`: its token,
/// its intents and the shard range set in code or configuration.
fn fatal_markers_in(inner: &Inner, store: &crate::store::Store) -> fatal::FatalMarkers {
    let markers = fatal::FatalMarkers::new(Arc::clone(store.kv()), &inner.token, inner.intents);
    match inner.shard_range {
        Some(range) => markers.shards(range.start(), range.end(), range.total()),
        None => markers,
    }
}

/// Why `total` shards do not work for a bot whose large bot sharding
/// number is `multiple`.
fn shard_multiple_problem(total: u32, multiple: u32) -> String {
    // discord: events/gateway.mdx, "Sharding for Large Bots": the shard
    // count must be a multiple of the assigned number, else close 4010.
    format!(
        "{total} shards is not a multiple of {multiple}, the shard number set with \
         `shard_multiple` for large bot sharding; Discord would close every connection with \
         4010 (invalid shard). Use a total such as {}, or check the number Discord assigned",
        total.div_ceil(multiple).max(1) * multiple
    )
}

/// The error of a start-up command sync that failed with `error`, saying
/// what to change where the bot's setup is the cause.
fn sync_failed(error: rda_http::commands::SyncError, guild: Option<GuildId>) -> Error {
    use rda_http::error::codes;

    let Some(guild) = guild else {
        return Error::from(error).context("syncing the commands");
    };
    let error = Error::from(error);
    // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON Error
    // Codes": 50001 is missing access, 10004 an unknown guild.
    if matches!(
        error.discord_code(),
        Some(codes::MISSING_ACCESS | codes::UNKNOWN_GUILD)
    ) {
        return error.into_setup().context(format!(
            "syncing the commands to the dev guild {guild} (from `dev_guild` or \
             `RDA_DEV_GUILD`; check that this is the ID of your test server and that the bot is \
             in it)"
        ));
    }
    error.context(format!("syncing the commands to the dev guild {guild}"))
}

/// The guild commands are synced to, or `None` for global commands.
fn sync_guild(inner: &Inner) -> Option<GuildId> {
    inner.dev_guild.filter(|_| cfg!(debug_assertions))
}

/// The run mode from `RDA_MODE`, for a client without a configuration.
fn mode_from_env() -> std::result::Result<Option<crate::config::Mode>, String> {
    Ok(crate::run_mode::dry_run_from_env()?.map(|dry_run| {
        if dry_run {
            crate::config::Mode::DryRun
        } else {
            crate::config::Mode::Live
        }
    }))
}

/// Removes the expired entries of `store` every hour, forever.
async fn run_purges(store: crate::store::Store, clock: Arc<dyn Clock>) {
    loop {
        clock.sleep(crate::jobs::PURGE_INTERVAL).await;
        match store.purge_expired().await {
            Ok(purged) => tracing::debug!(purged, "purged expired store entries"),
            Err(error) => tracing::warn!(%error, "could not purge expired store entries"),
        }
    }
}

/// Runs the sweepers the cache's policy needs, each at its own interval,
/// forever.
#[cfg(feature = "cache")]
async fn run_sweepers(cache: Arc<rda_cache::Cache>, clock: Arc<dyn Clock>) {
    let sweepers = cache.sweepers();
    let start = clock.mono();
    let mut next: Vec<_> = sweepers
        .iter()
        .map(|(_, interval)| start + *interval)
        .collect();
    loop {
        let Some(&due) = next.iter().min() else {
            return;
        };
        clock.sleep_until(due).await;
        let now = clock.mono();
        for ((sweeper, interval), next) in sweepers.iter().zip(&mut next) {
            if *next <= now {
                let removed = cache.sweep(*sweeper, clock.wall());
                if removed > 0 {
                    tracing::debug!(?sweeper, removed, "cache sweep");
                }
                *next = now + *interval;
                // Each looks at the whole cache: let other tasks in between.
                tokio::task::yield_now().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::command::Command;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(found, _)| *found == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_without_a_job_worker_purges_its_store() {
        use rda_base::time::{Wall, hours, mins};
        use rda_store::Expect;

        let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(1_000_000));
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
        let client = builder().store(store.clone()).build().unwrap();
        let purged = client.store_to_purge().expect("no worker purges it");
        let task = tokio::spawn(run_purges(purged, Arc::new(clock.clone())));
        store
            .kv()
            .put("expires", b"x".to_vec(), Some(mins(1)), Expect::Any)
            .await
            .unwrap();
        clock.advance(mins(2)).await;
        clock.advance(hours(2)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(store.purge_expired().await.unwrap(), 0, "already purged");
        task.abort();
        assert!(builder().build().unwrap().store_to_purge().is_none());
    }

    #[test]
    fn from_env_reads_the_dev_guild() {
        let token = || Ok(Token::new("abc.def").unwrap());
        let builder = Client::from_lookup(token(), env(&[])).unwrap();
        assert_eq!(builder.dev_guild, None);
        let builder = Client::from_lookup(token(), env(&[("RDA_DEV_GUILD", "  ")])).unwrap();
        assert_eq!(builder.dev_guild, None);
        let builder =
            Client::from_lookup(token(), env(&[("RDA_DEV_GUILD", " 81384788765712384\n")]))
                .unwrap();
        assert_eq!(builder.dev_guild, GuildId::new(81_384_788_765_712_384));
    }

    #[test]
    fn from_env_refuses_an_invalid_dev_guild() {
        for value in ["my-server", "0", "-5"] {
            let token = Ok(Token::new("abc.def").unwrap());
            let error = Client::from_lookup(token, env(&[("RDA_DEV_GUILD", value)])).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("RDA_DEV_GUILD"), "{message}");
            assert!(message.contains(&format!("{value:?}")), "{message}");
            assert_eq!(error.culprit(), rda_base::error::Culprit::Config);
        }
    }

    #[test]
    fn from_env_names_the_missing_token_variable() {
        // Reads a variable no test sets; the environment is not changed.
        let token = Token::from_env_var("RDA_TEST_TOKEN_THAT_IS_NEVER_SET");
        let error = Client::from_lookup(token, env(&[("RDA_DEV_GUILD", "my-server")])).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("RDA_TEST_TOKEN_THAT_IS_NEVER_SET"),
            "{message}"
        );
        assert_eq!(error.culprit(), rda_base::error::Culprit::Config);
    }

    #[test]
    fn views_secrets_come_from_the_variable_or_its_file() {
        let secret = "s".repeat(40);
        let lookup = |pairs: Vec<(&'static str, String)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone())
            }
        };
        let key = views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", secret.clone())]));
        assert!(key.is_ok());

        let missing =
            views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", "  ".into())])).unwrap_err();
        assert!(
            missing.contains("set VIEW_SECRET (or VIEW_SECRET_FILE"),
            "{missing}"
        );
        let short = views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET", "short".into())]))
            .unwrap_err();
        assert!(short.contains("has 5 bytes; use at least 32"), "{short}");
        assert!(
            !short.contains("short has"),
            "never shows the secret: {short}"
        );
        let both = views_key_from(
            "VIEW_SECRET",
            lookup(vec![
                ("VIEW_SECRET", secret.clone()),
                ("VIEW_SECRET_FILE", "/run/secrets/view".into()),
            ]),
        )
        .unwrap_err();
        assert!(
            both.contains("both VIEW_SECRET and VIEW_SECRET_FILE"),
            "{both}"
        );

        let path = std::env::temp_dir().join(format!("rda-view-secret-{}", std::process::id()));
        std::fs::write(&path, format!("{secret}\n")).unwrap();
        let file = path.to_string_lossy().into_owned();
        let from_file = views_key_from("VIEW_SECRET", lookup(vec![("VIEW_SECRET_FILE", file)]));
        std::fs::remove_file(&path).unwrap();
        assert!(from_file.is_ok());
        let unreadable = views_key_from(
            "VIEW_SECRET",
            lookup(vec![(
                "VIEW_SECRET_FILE",
                path.to_string_lossy().into_owned(),
            )]),
        )
        .unwrap_err();
        assert!(unreadable.contains("(VIEW_SECRET_FILE)"), "{unreadable}");
    }

    #[test]
    fn the_documented_rotation_accepts_what_the_old_secret_signed() {
        use rda_rt::crypto::{CustomIdSigner, SigningKey};
        let secret = "0123456789abcdef0123456789abcdef";
        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let from_env = views_key_from("VIEW_SECRET", |name| {
            (name == "VIEW_SECRET").then(|| format!("{secret}\n"))
        })
        .unwrap();
        let old = CustomIdSigner::new(from_env, Arc::clone(&clock));
        let id = old.sign("tally", b"", None).unwrap();

        let previous = SigningKey::new('A', secret.as_bytes()).unwrap();
        let new = SigningKey::new('B', &[7; 32]).unwrap();
        let rotated = CustomIdSigner::new(new, clock)
            .with_previous(previous, None)
            .unwrap();
        assert_eq!(rotated.verify(&id, b"").unwrap().body, "tally");
        let id = rotated.sign("tally", b"", None).unwrap();
        assert!(old.verify(&id, b"").is_err());
    }

    #[test]
    fn a_views_secret_becomes_the_signer_or_a_build_problem() {
        use rda_rt::crypto::{CustomIdSigner, SigningKey};
        let key = || SigningKey::new('A', &[7; 32]).unwrap();
        let mut with_key = Client::builder(Token::new("token").unwrap());
        with_key.views_secret = Some(Ok(key()));
        let client = with_key.build().unwrap();
        assert!(client.inner.router.states().get::<CustomIdSigner>().is_ok());

        let mut broken = Client::builder(Token::new("token").unwrap());
        broken.views_secret = Some(Err("no signing key for persistent Views".to_owned()));
        let error = broken.build().unwrap_err().to_string();
        assert!(
            error.contains("no signing key for persistent Views"),
            "{error}"
        );

        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let mut twice = Client::builder(Token::new("token").unwrap())
            .custom_id_signer(CustomIdSigner::new(key(), clock));
        twice.views_secret = Some(Ok(key()));
        let error = twice.build().unwrap_err().to_string();
        assert!(error.contains("keep one"), "{error}");
    }

    #[cfg(feature = "cache")]
    #[test]
    fn privileged_cache_gaps_say_what_still_arrives() {
        let members = privileged_cache_gap(Intents::GUILD_MEMBERS).unwrap();
        assert!(members.contains("the bot's own membership"), "{members}");
        let presences = privileged_cache_gap(Intents::GUILD_PRESENCES).unwrap();
        assert!(presences.contains("voice channels"), "{presences}");
        // Each privileged intent a cache resource needs has a description.
        let policy = rda_cache::CachePolicy::default()
            .members(rda_cache::MemberPolicy::all())
            .thread_members(true)
            .presences(true);
        let required = policy.required_intents() & Intents::PRIVILEGED;
        assert!(!required.is_empty());
        for intent in required.iter() {
            assert!(privileged_cache_gap(intent).is_some(), "{intent:?}");
        }
        assert_eq!(privileged_cache_gap(Intents::MESSAGE_CONTENT), None);
    }

    #[cfg(feature = "cache")]
    #[test]
    fn handlers_whose_old_value_the_cache_never_keeps_are_named() {
        use crate::event::{GuildMemberUpdate, MessageDelete, MessageUpdate, VoiceStateUpdate};
        use rda_cache::{CachePolicy, Lru, MemberPolicy};

        let mut events = Handlers::default();
        events.add(|_: MessageUpdate| async { Ok(()) });
        events.add(|_: MessageDelete| async { Ok(()) });
        events.add(|_: GuildMemberUpdate| async { Ok(()) });
        events.add(|_: VoiceStateUpdate| async { Ok(()) });
        let notes = old_value_notes(&events, Some(&CachePolicy::default()));
        let [messages, members, voice] = notes.as_slice() else {
            panic!("one line for each reason: {notes:?}");
        };
        assert!(
            messages.contains("`MessageUpdate`, `MessageDelete`"),
            "{messages}"
        );
        assert!(messages.contains("CachePolicy::messages"), "{messages}");
        assert!(members.contains("`GuildMemberUpdate`"), "{members}");
        assert!(members.contains("CachePolicy::members"), "{members}");
        assert!(voice.contains("voice_states(true)"), "{voice}");

        let keeping = CachePolicy::default()
            .messages(Lru(10))
            .members(MemberPolicy::own().or(MemberPolicy::owner()))
            .voice_states(true);
        assert!(old_value_notes(&events, Some(&keeping)).is_empty());
        assert!(old_value_notes(&events, None).is_empty(), "cache off");
        let quiet = old_value_notes(&Handlers::default(), Some(&CachePolicy::default()));
        assert!(quiet.is_empty(), "no handlers, nothing to say");
    }

    #[cfg(feature = "cache")]
    #[test]
    fn a_policy_without_the_bots_own_member_is_warned_about() {
        use rda_cache::{CachePolicy, MemberPolicy};

        let warned = |members: MemberPolicy| {
            // The setter would add the bot's own member.
            let mut policy = CachePolicy::default();
            policy.members = members;
            own_member_warning(Some(&policy)).is_some()
        };
        assert!(warned(MemberPolicy::voice().or(MemberPolicy::owner())));
        assert!(!warned(MemberPolicy::own().or(MemberPolicy::voice())));
        assert!(!warned(MemberPolicy::own()));
        assert!(!warned(MemberPolicy::all()));
        assert!(!warned(MemberPolicy::none()), "asked for");
        assert!(own_member_warning(None).is_none());
    }

    fn builder() -> ClientBuilder {
        Client::builder(Token::new("token").unwrap())
    }

    #[test]
    fn a_failed_command_sync_says_what_to_change() {
        use rda_http::commands::SyncError;
        use rda_http::error::{DiscordError, HttpError};

        let guild = GuildId::new(5);
        let refused = |status, body: &str| {
            let error = DiscordError::parse(body.as_bytes());
            SyncError::Http(HttpError::__status(
                "PUT /x",
                status,
                error,
                Default::default(),
            ))
        };
        let access = r#"{"code":50001,"message":"Missing Access"}"#;
        let error = sync_failed(refused(403, access), guild);
        assert_eq!(error.code(), "setup");
        assert_eq!(
            error.discord_code(),
            Some(50001),
            "still the request's error"
        );
        let text = error.to_string();
        assert!(
            text.contains("dev guild 5") && text.contains("`RDA_DEV_GUILD`"),
            "{text}"
        );

        let outage = sync_failed(refused(503, ""), guild);
        assert_eq!(outage.code(), "http");
        assert!(!outage.to_string().contains("RDA_DEV_GUILD"), "{outage}");
        assert_eq!(
            sync_failed(refused(403, access), None).code(),
            "missing-access"
        );
    }

    #[test]
    fn task_and_job_contexts_get_the_outgoing_middleware() {
        use crate::middleware::{self, OutgoingMiddleware};

        let client = builder().build().unwrap();
        assert!(OutgoingMiddleware::from_states(&client.inner.router.states()).is_none());

        let client = builder()
            .middleware(middleware::outgoing(
                async |reply: crate::builders::Reply, next| next.run(reply).await,
            ))
            .build()
            .unwrap();
        assert!(OutgoingMiddleware::from_states(&client.inner.router.states()).is_some());
    }

    #[test]
    fn build_takes_the_dev_guild_from_code_or_config_only() {
        // Without a dev guild in code or a configuration the client syncs
        // globally; `build` has no environment lookup to fall back to.
        let client = builder().build().unwrap();
        assert_eq!(client.inner.dev_guild, None);

        let guild = GuildId::new(81_384_788_765_712_384).unwrap();
        let client = builder().dev_guild(guild).build().unwrap();
        assert_eq!(client.inner.dev_guild, Some(guild));

        let config = |value: &str| {
            crate::config::Config::loader()
                .without_file()
                .env([("RDA_DEV_GUILD", value.to_owned())])
                .args(Vec::<String>::new())
                .load()
                .unwrap()
        };
        let client = builder().config(config("5")).build().unwrap();
        assert_eq!(client.inner.dev_guild, GuildId::new(5));
        let client = builder()
            .config(config("5"))
            .dev_guild(guild)
            .build()
            .unwrap();
        assert_eq!(client.inner.dev_guild, Some(guild), "the code wins");
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        let on = builder()
            .include_own_messages_if(true)
            .allow_command_mass_delete_if(true)
            .strict_accessibility_if(true)
            .metrics_public_if(true)
            .allow_mass_identify_if(true);
        assert!(on.include_own_messages && on.allow_mass_delete && on.strict_accessibility);
        assert!(on.metrics_public && on.allow_mass_identify);
        let off = builder()
            .include_own_messages()
            .allow_command_mass_delete()
            .strict_accessibility()
            .metrics_public()
            .allow_mass_identify()
            .include_own_messages_if(false)
            .allow_command_mass_delete_if(false)
            .strict_accessibility_if(false)
            .metrics_public_if(false)
            .allow_mass_identify_if(false);
        assert!(!off.include_own_messages && !off.allow_mass_delete && !off.strict_accessibility);
        assert!(!off.metrics_public && !off.allow_mass_identify);
        #[cfg(feature = "cache")]
        {
            assert!(builder().preflight, "on by default");
            assert!(!builder().preflight(false).preflight);
            assert!(builder().preflight(false).preflight(true).preflight);
            assert!(builder().cache_refresh);
            assert!(!builder().cache_refresh(false).cache_refresh);
        }
    }

    struct Fake(CommandSpec);

    impl Command for Fake {
        fn spec(&self) -> CommandSpec {
            self.0.clone()
        }

        fn call(
            &self,
            _: crate::interaction::IncomingInteraction,
        ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
            Box::pin(async { Ok(()) })
        }
    }

    struct Route(&'static str);

    impl Component for Route {
        fn prefix(&self) -> &'static str {
            self.0
        }

        fn call(
            &self,
            _: crate::interaction::IncomingInteraction,
        ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
            Box::pin(async { Ok(()) })
        }
    }

    impl crate::interaction::modal::ModalHandler for Route {
        fn prefix(&self) -> &'static str {
            self.0
        }

        fn call(
            &self,
            _: crate::interaction::IncomingInteraction,
        ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn a_valid_setup_builds() {
        let client = builder()
            .commands((
                Fake(CommandSpec::slash("ping", "Pong")),
                Fake(CommandSpec::user("ping")),
            ))
            .components((Route("vote:"), Route("poll:")))
            .modals(Route("vote:"))
            .build()
            .unwrap();
        assert_eq!(client.commands().len(), 2, "same name, different kinds");
    }

    #[test]
    fn build_lists_every_problem() {
        let error = builder()
            .commands((
                Fake(CommandSpec::slash("ping", "Pong")),
                Fake(CommandSpec::slash("ping", "Pong again")),
                Fake(CommandSpec::slash("Bad Name", "Invalid")),
            ))
            .components((Route("vote:"), Route("vote:yes:")))
            .build()
            .unwrap_err();
        let text = error.to_string();
        assert_eq!(error.problems().len(), 3, "{text}");
        assert!(text.contains("`ping` is registered 2 times"), "{text}");
        assert!(text.contains("`Bad Name`"), "{text}");
        assert!(text.contains("`vote:` and `vote:yes:` overlap"), "{text}");
    }

    #[test]
    fn a_message_handler_without_message_text_is_warned_about() {
        let guilds = Intents::GUILD_MESSAGES;
        assert!(super::hidden_text_warning(true, guilds).is_some());
        assert!(super::hidden_text_warning(false, guilds).is_none());
        assert!(super::hidden_text_warning(true, guilds | Intents::MESSAGE_CONTENT).is_none());
        assert!(super::hidden_text_warning(true, Intents::DIRECT_MESSAGES).is_none());
    }

    #[test]
    fn view_prefixes_are_refused_for_routes() {
        let error = builder()
            .components(Route("v:vote:"))
            .modals(Route("v:form:"))
            .build()
            .unwrap_err();
        let text = error.to_string();
        assert_eq!(error.problems().len(), 2, "{text}");
        assert!(
            text.contains("component prefix `v:vote:` starts with `v:`"),
            "{text}"
        );
        assert!(
            text.contains("modal prefix `v:form:` starts with `v:`"),
            "{text}"
        );
        // A prefix that only looks alike is fine.
        builder().components(Route("vote:")).build().unwrap();
    }

    #[test]
    fn tasks_that_need_a_store_are_warned_about() {
        use crate::tasks::{TaskCtx, TaskOptions, TaskScope};
        let options = TaskOptions::every(std::time::Duration::from_secs(60));
        let run = async |_: TaskCtx| Ok(());
        let tasks = cluster_tasks("report")
            .add("plain", options.clone(), run)
            .add("single", options.scope(TaskScope::Singleton), run);
        let warning = task_store_warning(&tasks, false).unwrap();
        assert!(warning.contains("`report`, `single`"), "{warning}");
        assert_eq!(task_store_warning(&tasks, true), None);
        assert_eq!(task_store_warning(&Default::default(), false), None);
    }

    /// A job that does nothing.
    struct Remind;

    impl crate::jobs::JobHandler for Remind {
        type Payload = ();
        const NAME: &'static str = "remind";

        fn run(
            &self,
            _ctx: crate::jobs::JobCtx,
            (): (),
        ) -> rda_base::rt::BoxFuture<'static, Result> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn job_functions_need_a_store() {
        let text = builder().jobs(Remind).build().unwrap_err().to_string();
        assert!(text.contains("no store to save them in"), "{text}");
    }

    #[test]
    fn job_functions_are_saved_in_the_store_given_later() {
        let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
        let mut builder = builder().jobs((Remind,)).store(store.clone());
        let mut problems = Vec::new();
        builder.bind_jobs(&mut problems);
        assert!(problems.is_empty(), "{problems:?}");
        let jobs = builder.router.states().get::<crate::jobs::Jobs>().unwrap();
        assert!(jobs.is_bound());
        assert!(jobs.is_registered("remind"));
        assert!(Arc::ptr_eq(jobs.store().kv(), store.kv()));
    }

    /// A cluster task that does nothing.
    fn cluster_tasks(name: &str) -> crate::tasks::Tasks {
        use crate::tasks::{TaskCtx, TaskOptions, TaskScope, Tasks};
        let options =
            TaskOptions::every(std::time::Duration::from_secs(60)).scope(TaskScope::Cluster);
        Tasks::new().add(name, options, async |_: TaskCtx| Ok(()))
    }

    #[test]
    fn cluster_tasks_of_the_bot_and_its_plugins_run_as_jobs() {
        use crate::jobs::Jobs;
        use crate::plugin::App;

        let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
        let own = cluster_tasks("clean-up");
        let jobs = Jobs::new(store.clone()).register(own.occurrences());
        let plugin = |app: &mut App| {
            let tasks = cluster_tasks("thumbnails").merge(cluster_tasks("charts"));
            app.jobs(tasks.occurrences()).tasks(tasks);
            Ok(())
        };
        // Both register the job that runs their occurrences.
        let client = builder()
            .store(store.clone())
            .jobs(jobs)
            .tasks(own)
            .plugin_fn(plugin)
            .build()
            .unwrap();
        let states = client.inner.router.states();
        let tasks = states.get::<crate::tasks::Tasks>().unwrap();
        assert_eq!(tasks.names().count(), 3);
        assert!(states.get::<Jobs>().unwrap().is_registered("rda:task"));

        // A bot that registers none still has it, with or without jobs of
        // its own.
        for builder in [builder(), builder().jobs(Remind)] {
            let client = builder
                .store(store.clone())
                .tasks(cluster_tasks("clean-up"))
                .build()
                .unwrap();
            let states = client.inner.router.states();
            assert!(states.get::<Jobs>().unwrap().is_registered("rda:task"));
        }
    }

    /// A View with a persistent type of the name `NAME`.
    #[cfg(feature = "framework")]
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Poll;

    #[cfg(feature = "framework")]
    impl crate::interaction::view::View for Poll {
        type Action = String;

        fn render(&self, _: &mut crate::interaction::view::Ui<Self>) {}

        async fn on_action(
            &mut self,
            _: crate::interaction::component::ComponentCtx,
            _: String,
        ) -> crate::error::Result {
            Ok(())
        }
    }

    #[cfg(feature = "framework")]
    impl crate::interaction::persistent::PersistentView for Poll {
        const NAME: &'static str = "poll";
        const REMOVE_ON_EXPIRY: bool = true;
    }

    #[cfg(feature = "framework")]
    #[test]
    fn views_that_remove_their_components_need_no_registered_job() {
        use crate::interaction::persistent::PersistentViewExpiry;
        use crate::jobs::{JobHandler, Jobs};

        let store = crate::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
        let signer = || {
            let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
            rda_rt::crypto::CustomIdSigner::new(key, Arc::new(RealClock::new()))
        };
        for jobs in [
            None,
            Some(Jobs::new(store.clone()).register(PersistentViewExpiry)),
        ] {
            let mut builder = builder()
                .view::<Poll>()
                .custom_id_signer(signer())
                .store(store.clone());
            if let Some(jobs) = jobs {
                builder = builder.jobs(jobs);
            }
            let client = builder.build().unwrap();
            let jobs = client.inner.router.states().get::<Jobs>().unwrap();
            assert!(jobs.is_registered(PersistentViewExpiry::NAME));
        }
        // Without a store it builds, with a warning.
        let client = builder()
            .view::<Poll>()
            .custom_id_signer(signer())
            .build()
            .unwrap();
        assert!(client.inner.router.states().get::<Jobs>().is_err());

        #[cfg(feature = "flows")]
        {
            use crate::flow::{Flow, FlowBuilder, FlowTimeouts};

            let survey = FlowBuilder::new("survey", 1).run(async |_: Flow| Ok(()));
            let client = builder()
                .flows(survey)
                .custom_id_signer(signer())
                .store(store)
                .build()
                .unwrap();
            let jobs = client.inner.router.states().get::<Jobs>().unwrap();
            assert!(jobs.is_registered(FlowTimeouts::NAME));
        }
    }

    #[test]
    fn shutdown_waits_for_the_longest_grace_unless_told_otherwise() {
        use rda_base::time::secs;
        let default = Some(secs(5));
        assert_eq!(shutdown_allowance(None, None, None), secs(10));
        assert_eq!(shutdown_allowance(None, default, default), secs(10));
        assert_eq!(shutdown_allowance(None, default, Some(secs(30))), secs(35));
        // The runs of the tasks, and then their `after` hooks.
        assert_eq!(shutdown_allowance(None, Some(secs(20)), default), secs(40));
        assert_eq!(
            shutdown_allowance(Some(secs(3)), Some(secs(20)), Some(secs(30))),
            secs(3)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_panic_while_an_on_stopped_handler_is_called_stays_in_it() {
        let saved = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = Arc::clone(&saved);
        let client = builder()
            .on_stopped(|_: Stopped| {
                panic!("no such state");
                #[allow(unreachable_code)]
                async {
                    Ok(())
                }
            })
            .on_stopped(move |_: Stopped| {
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                async { Ok(()) }
            })
            .build()
            .unwrap();
        run_stopped(&client.inner).await;
        assert!(saved.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn each_run_starts_the_background_tasks_of_the_client() {
        let client = builder().build().unwrap();
        for _ in 0..2 {
            // No route is answered: the run ends when it reads the
            // application.
            let discord = rda_test::mock::MockDiscord::new();
            let tracker = TaskTracker::new();
            let (http, _limiter) = Http::builder(Token::new("token").unwrap())
                .transport(discord.transport())
                .build(
                    &TokioRuntime::new(TaskTracker::new()),
                    Arc::new(RealClock::new()),
                )
                .unwrap();
            let run = client.serve(http, tracker, std::future::pending());
            run.await.unwrap_err();
            let watching = &client.inner.watching;
            assert!(!watching.load(std::sync::atomic::Ordering::Acquire));
        }
    }

    #[test]
    fn too_many_commands_are_rejected() {
        let menus: Vec<_> = (0..16)
            .map(|i| Fake(CommandSpec::message(format!("Menu {i}"))))
            .collect();
        let mut builder = builder();
        for menu in menus {
            builder = builder.commands(menu);
        }
        let text = builder.build().unwrap_err().to_string();
        assert!(text.contains("16 message menu commands"), "{text}");
    }
}
