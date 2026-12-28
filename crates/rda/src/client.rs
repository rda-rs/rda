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

use rda_base::metrics::MetricsSink as _;
use rda_base::time::Clock;
use rda_gateway::persist::fatal;
use rda_gateway::pipeline::parse_pool::ParsePool;
use rda_gateway::pipeline::process::Stages;
use rda_gateway::shard::control::ShardHandle;
use rda_http::client::Http;
use rda_http::dry_run::DryRun;
use rda_http::proxy::RestProxy;
use rda_http::transport::NetworkProxy;
use rda_model::command::CommandSpec;
use rda_model::gateway::Intents;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use rda_rt::tokio::{Cancellation, RealClock, TaskTracker, TokioRuntime};
use rda_store::identify::IdentifyQueue;

use crate::capabilities::Capabilities;
use crate::error::{Error, Result};
use crate::event::{Dispatcher, Handlers};
use crate::health::{Health, HealthMonitor};
use crate::interaction::mention::CommandIds;
use crate::interaction::router::Router;
use crate::setup::{Prefix, Registered};
use crate::skew::ClockSkewTracker;

mod build;
mod builder;
mod commands;
mod errors;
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
mod register;
mod reshard;
mod reshard_tool;
mod rest_settings;
mod serve;
mod start_up;
mod tooling;
mod upkeep;
mod views_key;
#[cfg(rda_worker)]
mod worker;

use self::build::{lacks_members, start_chunking, task_store_warning};
pub use self::commands::DevMode;
use self::commands::{mode_from_env, sync_guild};
pub(crate) use self::errors::{MissingIntents, ShardStopped};
pub use self::guild_requests::GatewayRequestError;
pub use self::leader::CommandSyncPolicy;
pub use self::metrics::METRICS_COLLECT_INTERVAL;
#[cfg(feature = "http-mode")]
pub(crate) use self::register::HttpParts;
pub use self::rest_settings::RestSettings;
use self::upkeep::run_purges;
#[cfg(feature = "cache")]
use self::upkeep::run_sweepers;
#[cfg(any(feature = "gateway", feature = "flows"))]
pub(crate) use self::views_key::{views_key_from, views_signer};
pub use crate::executor::{DEFAULT_HANDLER_TIMEOUT, DEFAULT_MAX_CONCURRENT_HANDLERS};
pub use crate::setup::{BuildError, IntoCommands, IntoComponents, IntoModals};
pub use rda_gateway::shard::command::{BotActivity, BotPresence};
pub use rda_gateway::shard::control::Reconnect;
pub use rda_gateway::shard::outbound::GatewayCommandError;

/// How many events of one shard may wait to be parsed. Bursts arrive
/// faster than one task parses them; the byte budget bounds their memory.
const EVENT_SLOTS: usize = 1024;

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
    message_nonces: bool,
    components: Vec<Prefix>,
    modals: Vec<Prefix>,
    /// Who registered what, for the checks of `build`.
    pub(crate) registered: Registered,
    pub(crate) events: Handlers,
    event_handler_timeout: Duration,
    interaction_timeout: Duration,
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
    rest: RestSettings,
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
    interaction_timeout: Duration,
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
    message_nonces: bool,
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
    rest: RestSettings,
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
    /// A bot with [`guild_commands`](ClientBuilder::guild_commands) also has
    /// `guild_commands`, an object with the list of commands of each server
    /// under its ID.
    /// `format` changes only when the layout changes incompatibly.
    pub fn command_manifest(&self) -> String {
        let router = &self.inner.router;
        let mut of_guilds = std::collections::BTreeMap::<GuildId, Vec<CommandSpec>>::new();
        for (home, spec) in router.guild_specs() {
            for guild in home.named() {
                of_guilds.entry(*guild).or_default().push(spec.clone());
            }
        }
        let permissions = router.bot_permissions();
        crate::manifest::manifest(&self.inner.commands, &of_guilds, permissions)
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
    /// [`shutdown`](Self::shutdown); each starts a graceful shutdown. So do
    /// Ctrl-Break and closing the console window on Windows; see
    /// [`shutdown_signal`](crate::shutdown_signal).
    ///
    /// A second Ctrl-C (or SIGTERM) ends the process at once: running
    /// handlers are cut off, sessions are not saved, and nothing after `run`
    /// is reached. On Linux and macOS the exit code is then 130 for Ctrl-C
    /// and 143 for SIGTERM, and a signal within half a second of the first
    /// is ignored, because process managers may deliver one twice.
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
        let (ask, asked) = tokio::sync::oneshot::channel::<()>();
        // Beside the run, not as its signal, which is no longer polled once
        // a shutdown has begun.
        let stops = async {
            crate::signals::shutdown_signal().await;
            tracing::info!(
                "asked to stop, waiting for running handlers; {}",
                crate::signals::SECOND_SIGNAL
            );
            let _ = ask.send(());
            crate::signals::asked_again(&*self.inner.clock).await
        };
        let signal = async {
            let _ = asked.await;
        };
        tokio::select! {
            result = self.run_until(signal) => result,
            () = reloads => Ok(()),
            code = stops => {
                tracing::warn!("asked to stop again: the program ends without waiting");
                std::process::exit(code)
            }
        }
    }

    /// [`run`](Self::run), stopping when `signal` completes instead of on
    /// Ctrl-C, SIGTERM and the others of
    /// [`shutdown_signal`](crate::shutdown_signal).
    ///
    /// # Errors
    ///
    /// As for [`run`](Self::run).
    pub async fn run_until(&self, signal: impl Future<Output = ()>) -> Result {
        let inner = &self.inner;
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        let (http, _http_task) = self
            .http_builder()?
            .build(&runtime, Arc::clone(&inner.clock))
            .map_err(|error| Error::from(error).context("building the HTTP client"))?;
        self.run_on(http, tracker, signal).await
    }

    /// The REST client as the settings of this client want it: what
    /// [`run_until`](Self::run_until) sends its requests with.
    fn http_builder(&self) -> Result<rda_http::client::HttpBuilder> {
        let inner = &self.inner;
        let mut builder = self.http_checks();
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
        Ok(builder)
    }

    /// The settings that decide what is sent, without those that say over
    /// which connection. The test kit has a connection of its own.
    pub(crate) fn http_checks(&self) -> rda_http::client::HttpBuilder {
        let inner = &self.inner;
        let mut builder = Http::builder(inner.token.clone()).message_nonces(inner.message_nonces);
        if inner.strict_accessibility {
            builder = builder.strict_accessibility();
        }
        if let Some(dry_run) = inner.dry_run {
            builder = builder.dry_run(dry_run);
        }
        inner.rest.apply(builder)
    }

    /// The clock the client was built with.
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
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
    /// [`ClientBuilder::rest_proxy`] or has settings from
    /// [`ClientBuilder::rest`]: they belong on `http` then.
    pub async fn run_with_http(&self, http: Http, signal: impl Future<Output = ()>) -> Result {
        if self.inner.rest_proxy.is_some() {
            return Err(Error::setup(
                "the client has `rest_proxy(..)`, but `run_with_http` uses the REST client it is \
                 given: set the proxy with `HttpBuilder::rest_proxy` on that client instead",
            ));
        }
        if !self.inner.rest.is_default() {
            return Err(Error::setup(
                "the client has settings from `rest(..)`, but `run_with_http` uses the REST \
                 client it is given: call the `HttpBuilder` methods of the same names on that \
                 client instead",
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
                    // On the heap: the futures of a whole run are large, and in
                    // a debug build every caller has a copy of them on its
                    // stack, which is 1 MiB for the main thread on Windows.
                    Box::pin(self.serve_shards(http, tracker.clone(), signal)).await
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

#[cfg(test)]
mod tests;
