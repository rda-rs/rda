//! RDA (Rust Discord API): an easy, reliable Discord library for Rust.
//!
//! This is the main crate. It has the gateway [`Client`],
//! slash, context-menu and prefix commands, buttons, selects and modals,
//! typed events, the cache, tasks and jobs, HTTP-mode bots, and it
//! re-exports the lower-level RDA crates (such as [`model`] and
//! [`builders`]) so most bots depend on `rda` alone.
//!
//! [The guide](https://rda.rs/guide/) walks through building a bot step by
//! step; every error code has [a page](https://rda.rs/e/) that explains it
//! ([`Error::docs_url`] links to it).
//!
//! # A first bot
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Says hello
//! #[command]
//! async fn hello(ctx: Ctx) -> Result {
//!     ctx.reply(format!("Hello, {}!", ctx.user_id().mention()))
//!         .await?;
//!     Ok(())
//! }
//!
//! #[rda::main]
//! async fn main() -> Result {
//!     Client::from_env()?.commands(hello).run().await
//! }
//! ```
//!
//! `Client::from_env` reads the bot token from `RDA_TOKEN`,
//! `RDA_TOKEN_FILE` or `DISCORD_TOKEN`, and a test server to sync the
//! commands to from `RDA_DEV_GUILD`; `#[rda::main]` starts the async
//! runtime.
//!
//! [`prelude`] holds the names most bots need. The modules hold the rest:
//! [`interaction`] for commands, components and modals, `event` for gateway
//! events, `tasks` and `jobs` for background work, [`store`] for state
//! shared by several processes, and [`http_mode`] for
//! bots that receive interactions over HTTP.
//!
//! # Feature flags
//!
//! Items that need a feature say so in their documentation. The defaults
//! are `gateway`, `framework`, `cache`, `compress-zlib` and `tls-aws-lc`.
//!
//! | Feature | Enables |
//! |---|---|
//! | `gateway` | The gateway [`Client`], events, the cache feed, tasks and jobs; includes `framework` |
//! | `framework` | The command and component framework shared by gateway and HTTP-mode bots |
//! | `cache` | The in-memory cache ([`cache`]) and cache-aware helpers |
//! | `compress-zlib` | zlib-stream gateway compression (pure Rust) |
//! | `compress-zstd` | zstd-stream gateway compression (compiles C) |
//! | `http-mode` | Interactions received over HTTP (`http_mode`); builds without `gateway` and on wasm32 |
//! | `worker-09` | Cloudflare Workers adapter on the `worker` 0.9 crate (wasm32 only) |
//! | `webhook-events` | Discord's webhook events received over HTTP (native targets) |
//! | `i18n` | Command localization and translated messages from Fluent files |
//! | `telemetry` | `telemetry::init()`: one-call log setup |
//! | `metrics-025` | `metrics::MetricsFacade`: RDA's metrics through the `metrics` 0.25 facade (`ClientBuilder::metrics_sink`) |
//! | `otel-033` | OpenTelemetry 0.33: `metrics::OtelMeterSink`, and OTLP export of metrics, spans and logs in `telemetry` (`Telemetry::otlp`); includes `telemetry` |
//! | `oauth` | OAuth2 user authorizations (`oauth`): single-use state, the checked callback, encrypted token storage and single-flight refresh |
//! | `flows` | Flows: one `async fn` that spans several interactions |
//! | `config-file` | Reading `rda.toml` with typed user sections |
//! | `persist` | Saving gateway sessions on shutdown and resuming them at the next start |
//! | `lavalink` | Music through Lavalink v4 servers; `playback::PlaybackControl` |
//! | `voice` | Voice channels without Lavalink: `voice::Voice`, `ClientBuilder::voice`, `playback::PlaybackControl` (builds libopus: needs CMake) |
//! | `voice-receive` | Receiving other members' audio, with their consent |
//! | `cron` | Cron schedules for recurring tasks |
//! | `local-store` | `Store::local`: the bot's store in one file on disk |
//! | `redis` | Redis as the bot's store |
//! | `redis-cluster` | `redis` with Redis Cluster |
//! | `postgres` | Postgres as the bot's store |
//! | `tokio-postgres-07` | Transactional jobs in a `tokio_postgres` 0.7 transaction of your own |
//! | `sqlx-09` | IDs, permissions and timestamps in the queries of sqlx 0.9, for tables of your own |
//! | `memstats` | Estimated cache memory per resource |
//! | `tls-aws-lc` | TLS and signature checks through aws-lc-rs (default; needs a C toolchain) |
//! | `tls-ring` | The same through ring; with `tls-aws-lc` also on, aws-lc-rs is used |
//! | `full` | Every stable feature with the preferred backends (not `tls-ring`, `compress-zstd`, `redis-cluster`, `kafka-tls`, `sqlx-09`, `worker-09`, `unstable-*`, `test-util`) |
//! | `record` | Recording a running bot's traffic for replay in tests |
//! | `redis-broker`, `nats`, `kafka` | Workers of a split deployment, fed by the Redis, NATS JetStream or Kafka broker of `rda-proxy gateway` |
//! | `kafka-tls` | `kafka` with TLS connections; compiles `ring` as well |
//! | `unstable-event-source` | Workers on an event source or log of your own; may change in a minor release |
//! | `anyhow` | Downcasting through `anyhow::Error`, and `From<rda::Error> for anyhow::Error` |
//! | `test-util` | Test helpers (never in production builds) |
//!
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(feature = "gateway", doc = "[`Client`]: client::Client")]
#![cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
#![cfg_attr(not(feature = "cache"), doc = "[`cache`]: crate#feature-flags")]
#![cfg_attr(not(feature = "http-mode"), doc = "[`http_mode`]: crate#feature-flags")]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[`interaction`]: crate#feature-flags"
)]
//!
#![cfg_attr(not(feature = "framework"), doc = "[`prelude`]: crate#feature-flags")]
#![cfg_attr(docsrs, feature(doc_cfg))]
// `framework` alone has the router but nothing that feeds it: `gateway`
// and `http-mode` add the two receivers. Their shared parts are unused
// until one of them is enabled.
// wasm32 has one thread: values shared through `Arc` there need not be
// `Send + Sync` (see `MaybeSend`), and the code stays the same on both.
#![cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
#![cfg_attr(
    all(
        feature = "framework",
        not(feature = "gateway"),
        not(feature = "http-mode")
    ),
    allow(dead_code, unreachable_pub)
)]

// The gateway needs sockets and threads, which wasm32 does not have; the
// framework and HTTP mode build there without it.
#[cfg(all(feature = "gateway", target_arch = "wasm32"))]
compile_error!(
    "the `gateway` feature of rda (on by default) does not build for wasm32; \
     use `default-features = false, features = [\"http-mode\"]` there"
);
use rda_store as _;

#[cfg(any(
    feature = "gateway",
    feature = "http-mode",
    feature = "webhook-events",
    feature = "flows",
    feature = "oauth"
))]
pub mod activity;
#[cfg(any(
    feature = "gateway",
    feature = "http-mode",
    feature = "webhook-events",
    feature = "flows",
    feature = "oauth"
))]
mod base64url;
#[cfg(all(rda_worker, not(target_arch = "wasm32")))]
pub mod broker;
#[cfg(feature = "framework")]
pub mod builtins;
pub mod capabilities;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod client;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod config;
#[cfg(feature = "framework")]
pub mod context;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
mod departures;
#[cfg(feature = "worker-09")]
mod durable;
#[cfg(any(
    feature = "http-mode",
    all(feature = "webhook-events", not(target_arch = "wasm32"))
))]
mod endpoint;
pub mod error;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod event;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
mod executor;
#[cfg(feature = "framework")]
pub mod ext;
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
pub mod flow;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod health;
pub mod helpers;
#[cfg(feature = "http-mode")]
pub mod http_mode;
#[cfg(feature = "i18n")]
pub mod i18n;
#[cfg(feature = "framework")]
pub mod interaction;
#[cfg(all(
    any(feature = "gateway", feature = "http-mode"),
    not(target_arch = "wasm32")
))]
mod manifest;
// Jobs run in a gateway bot, and on Cloudflare Workers through a Durable
// Object (`rda::workers::JobQueue`).
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
pub mod jobs;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
mod joins;
pub mod linked_roles;
#[cfg(any(
    feature = "telemetry",
    all(feature = "gateway", not(target_arch = "wasm32"))
))]
mod log_format;
#[cfg(all(feature = "framework", not(target_arch = "wasm32")))]
mod main_entry;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod members;
#[cfg(feature = "framework")]
pub mod middleware;
#[cfg(feature = "framework")]
pub mod monetization;
#[cfg(all(feature = "oauth", not(target_arch = "wasm32")))]
pub mod oauth;
#[cfg(feature = "framework")]
mod observe;
#[cfg(all(feature = "persist", not(target_arch = "wasm32")))]
pub mod persist;
#[cfg(all(
    any(feature = "voice", feature = "lavalink"),
    not(target_arch = "wasm32")
))]
pub mod playback;
#[cfg(feature = "framework")]
pub mod plugin;
#[cfg(any(
    feature = "framework",
    all(feature = "oauth", not(target_arch = "wasm32"))
))]
mod race;
#[cfg(all(feature = "record", not(target_arch = "wasm32")))]
pub mod record;
#[cfg(feature = "cache")]
pub mod resolve;
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    feature = "http-mode"
))]
mod run_mode;
mod sealed;
#[cfg(all(
    any(feature = "http-mode", feature = "webhook-events"),
    not(target_arch = "wasm32")
))]
mod server;
#[cfg(feature = "framework")]
mod setup;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod shards;
#[cfg(all(
    any(feature = "gateway", feature = "http-mode", feature = "webhook-events"),
    not(target_arch = "wasm32")
))]
mod signals;
#[cfg(feature = "framework")]
pub mod skew;
pub mod store;
#[cfg(feature = "framework")]
mod sync;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod tasks;
#[cfg(feature = "telemetry")]
pub mod telemetry;
#[cfg(all(test, any(feature = "framework", feature = "telemetry")))]
mod test_logs;
#[cfg(all(test, feature = "redis", not(target_arch = "wasm32")))]
mod test_redis;
pub mod texts;
#[cfg(feature = "framework")]
mod traces;
#[cfg(any(
    feature = "framework",
    all(feature = "webhook-events", not(target_arch = "wasm32"))
))]
mod unwind;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod voice;
#[cfg(feature = "framework")]
mod waiting;
#[cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]
pub mod webhook_events;
#[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
pub mod workers;

pub use self::error::{Error, ErrorKind, OrUser, Result, ResultExt, ServerProblem};
#[cfg(all(
    any(feature = "gateway", feature = "http-mode", feature = "webhook-events"),
    not(target_arch = "wasm32")
))]
pub use self::signals::shutdown_signal;

/// The names most bots need, in one line: `use rda::prelude::*;`.
///
/// It holds the client, the handler contexts and extractors, every
/// attribute macro and derive the enabled features offer (`#[command]`,
/// `#[task]`, `#[job]`, `#[flow]`, ...; `#[rda::main]` and `#[rda::test]`
/// keep their path), every event type, the common IDs, the
/// message builders, duration helpers and errors. Only names that are used
/// often and unlikely to clash with your own go here; everything else lives
/// in its module, such as the derive `rda::RoleConnectionMetadata`. If an event name clashes with a type of yours, your local
/// type wins.
///
/// ```
/// use rda::prelude::*;
///
/// /// Replies with Pong!
/// #[command]
/// async fn ping(ctx: Ctx) -> Result {
///     ctx.reply("Pong!").await?;
///     Ok(())
/// }
/// # let _ = ping;
/// ```
#[cfg(feature = "framework")]
pub mod prelude {
    #[cfg(feature = "gateway")]
    pub use crate::client::{BotActivity, BotPresence, Client, ClientBuilder};
    #[cfg(feature = "gateway")]
    pub use crate::config::{ConfigSection, GuildConfig};
    pub use crate::context::{CanOpenModal, CanUpdate, Context, InteractionContext};
    #[cfg(feature = "gateway")]
    pub use crate::event::*;
    pub use crate::ext::{
        AsHttp, AttachmentExt, ChannelIdExt, GuildIdExt, MessageExt, MessageRef, PermissionsExt,
        UserIdExt, WebhookIdExt,
    };
    #[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
    pub use crate::flow::Flow;
    pub use crate::interaction::autocomplete::AutocompleteCtx;
    pub use crate::interaction::component::ComponentCtx;
    pub use crate::interaction::ctx::{Author, Ctx, GuildState, Origin, State, Target};
    #[cfg(feature = "cache")]
    pub use crate::interaction::ctx::{CurrentChannel, CurrentGuild};
    pub use crate::interaction::modal::{Modal, ModalCtx};
    #[cfg(feature = "gateway")]
    pub use crate::interaction::persistent::PersistentView;
    #[cfg(feature = "gateway")]
    pub use crate::interaction::prefix::{EphemeralFallback, PrefixConfig};
    #[cfg(feature = "gateway")]
    pub use crate::interaction::prompt::Paginator;
    pub use crate::interaction::resolved::{
        CategoryChannel, ForumChannel, Member, Mentionable, ResolvedChannel, TextChannel, Thread,
        UserOrMember, VoiceChannel,
    };
    pub use crate::interaction::router::ErrorCtx;
    pub use crate::interaction::view::{Ui, View, ViewAction, ViewHandle, ViewTimeout};
    // The derive; the trait of the same name comes from `interaction::view`.
    pub use crate::ViewAction;
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    ))]
    pub use crate::jobs::{Job, JobCtx, Jobs};
    pub use crate::monetization::{ApplicationIdExt, EntitlementExt};
    pub use crate::store::Store;
    #[cfg(feature = "gateway")]
    pub use crate::tasks::TaskCtx;
    pub use crate::{action, view};
    // From the macro crate: `crate::flow` would also bring the module.
    #[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
    pub use rda_macros::flow;
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    ))]
    pub use rda_macros::job;
    #[cfg(feature = "gateway")]
    pub use rda_macros::task;
    // The derive; the trait of the same name comes from `interaction::modal`.
    pub use crate::Modal;
    pub use crate::interaction::component::{Selected, SelectedOne};
    pub use crate::plugin::{App, Plugin, Toggle};
    pub use crate::{Args, Choice, command, component, group, modal};
    pub use crate::{Error, OrUser, Result, ResultExt, bail, ensure};

    #[cfg(feature = "cache")]
    pub use crate::cache::{Cache, CachePolicy, MemberPolicy};
    #[cfg(all(feature = "cache", feature = "framework"))]
    pub use crate::helpers::moderation::ModerationExt;
    pub use crate::helpers::typing::{TypingExt, TypingGuard};
    pub use rda_http::builders::component::{
        Button, Component, Container, Section, Select, SelectOption, Separator, Thumbnail,
    };
    pub use rda_http::builders::modal::{Form, TextInput};
    pub use rda_http::builders::poll::Poll;
    pub use rda_http::builders::upload::Upload;
    pub use rda_http::builders::{AllowedMentions, Embed, Reply};
    pub use rda_http::client::Http;
    pub use rda_http::webhook::{WebhookCredentials, WebhookHttp};
    pub use rda_model::channel::{Channel, ChannelType};
    pub use rda_model::color::Color;
    pub use rda_model::format::Mention;
    pub use rda_model::gateway::Intents;
    // `Member` (above) is the member type handlers take; the trait brings
    // `id()`, `roles()`, `display_name()` and the rest to the other member
    // shapes (events, cache, REST) without taking a name.
    pub use rda_model::guild::{Emoji, Guild, MemberData as _, Role};
    pub use rda_model::id::{ChannelId, EmojiId, GuildId, MessageId, RoleId, UserId};
    pub use rda_model::message::Attachment;
    pub use rda_model::message::{Message, MessageFlags};
    pub use rda_model::permissions::{ModerationAction, ModerationBlock, Permissions};
    pub use rda_model::secret::Token;
    pub use rda_model::timestamp::Timestamp;
    pub use rda_model::user::{Locale, User};

    pub use core::time::Duration;
    pub use rda_base::time::{days, hours, mins, ms, secs};
}

/// The Discord data model: IDs, payload types, permissions, limits and the
/// bot token (the `rda-model` crate).
pub use rda_model as model;

/// The in-memory cache (the `rda-cache` crate). A gateway
/// [`Client`] fills it; handlers read it by taking an
/// `Arc<Cache>` parameter.
///
#[cfg_attr(feature = "gateway", doc = "[`Client`]: client::Client")]
#[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
#[cfg(feature = "cache")]
pub use rda_cache as cache;
/// The Lavalink v4 client (feature `lavalink`): play music on a Lavalink
/// server. Add it with
/// [`ClientBuilder::lavalink`](crate::client::ClientBuilder::lavalink).
#[cfg(all(feature = "lavalink", not(target_arch = "wasm32")))]
pub use rda_lavalink as lavalink;

/// Redis backends (feature `redis`): the store and the identify queue of
/// bots that run in several processes (the `rda-redis` crate). Most bots
/// only need
/// [`Store::redis`](crate::store::Store::redis).
///
/// For programs that send REST requests with one bot token or from one IP
/// address in several processes, it also has the rate limits they share:
/// [`RedisRateLimits`](crate::redis::RedisRateLimits) and
/// [`RedisSharedCounters`](crate::redis::RedisSharedCounters).
#[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
pub use rda_redis as redis;

/// The NATS JetStream event broker (feature `nats`; the `rda-nats`
/// crate): its settings, for
/// [`Broker::nats_with`](crate::broker::Broker::nats_with). Most workers only
/// need [`Broker::nats`](crate::broker::Broker::nats).
#[cfg(all(feature = "nats", not(target_arch = "wasm32")))]
pub use rda_nats as nats;

/// The Apache Kafka event broker (feature `kafka`; the `rda-kafka`
/// crate): its settings, for
/// [`Broker::kafka_with`](crate::broker::Broker::kafka_with). Most workers
/// only need [`Broker::kafka`](crate::broker::Broker::kafka).
#[cfg(all(feature = "kafka", not(target_arch = "wasm32")))]
pub use rda_kafka as kafka;

/// Postgres backends (feature `postgres`): the store of bots that keep
/// their state in a PostgreSQL database (the `rda-postgres` crate). Most
/// bots only need [`Store::postgres`](crate::store::Store::postgres).
#[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
pub use rda_postgres as postgres;

/// The REST client (the `rda-http` crate): [`Http`](rda_http::client::Http)
/// and its every-endpoint view [`Http::api`](rda_http::client::Http::api),
/// the request builder, routes and errors.
///
/// Bots get their client from the context (`ctx.http()`); for using the
/// REST API on its own, from a script or a web backend,
/// [`Http::new`](rda_http::client::Http::new) is enough:
///
/// ```no_run
/// # async fn run() -> rda::Result {
/// use rda::http::api::CreateMessageRequest;
/// use rda::prelude::*;
///
/// let http = Http::new(Token::from_env()?);
/// let channel = ChannelId::new(80351110224678912).unwrap();
/// http.api()
///     .create_message(channel, CreateMessageRequest::new().content("Deploy finished"))
///     .await?;
/// # Ok(()) }
/// ```
pub use rda_http as http;

/// The TLS backend of the bot's connections (native targets): which
/// crypto library the features `tls-aws-lc` (the default) and `tls-ring`
/// selected. Every connection names its provider explicitly, so enabling
/// both never makes rustls's process-wide default ambiguous for RDA;
/// aws-lc-rs is used then.
///
/// ```
/// match rda::tls::TlsBackend::selected() {
///     Some(backend) => println!("TLS through {backend} (feature `{}`)", backend.feature()),
///     None => println!("no TLS backend: REST and the gateway cannot connect"),
/// }
/// ```
#[cfg(not(target_arch = "wasm32"))]
pub mod tls {
    pub use rda_rt::tls::{Identity, TlsBackend, TlsError, TrustRoots};
}

/// The clock the bot's parts read the time from, and points in time.
///
/// A bot rarely needs more than the durations of the `prelude`
/// (`secs(30)`, `days(7)`) and `ctx.now()`. The rest is for parts built by
/// hand: a store, a `CustomIdSigner` or a task runner takes a
/// [`Clock`](time::Clock), which is `RealClock` outside of tests.
///
/// ```
/// # #[cfg(not(target_arch = "wasm32"))]
/// # #[tokio::main(flavor = "current_thread")] async fn main() {
/// use rda::prelude::*;
/// use rda::time::RealClock;
/// use std::sync::Arc;
///
/// let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
/// # let _ = store;
/// # }
/// ```
pub mod time {
    pub use rda_base::time::{Clock, Mono, Wall, days, hours, mins, ms, secs};
    #[cfg(not(target_arch = "wasm32"))]
    pub use rda_rt::tokio::RealClock;
    #[cfg(target_arch = "wasm32")]
    pub use rda_rt::wasm::WasmClock;
}

/// What the async parts of RDA are made of.
///
/// [`TaskHandle`](rt::TaskHandle) is what `ctx.spawn(..)` returns: it can stop
/// the work. The rest is for implementing a trait of RDA, such as
/// [`Kv`](store::Kv), whose methods return a [`BoxFuture`](rt::BoxFuture).
/// [`MaybeSend`](rt::MaybeSend) and [`MaybeSync`](rt::MaybeSync) mean `Send`
/// and `Sync`, except on wasm32, where everything runs on one thread.
///
/// ```
/// use rda::prelude::*;
/// use rda::rt::TaskHandle;
///
/// /// Counts down, until the returned handle stops it.
/// fn countdown(ctx: &Ctx) -> TaskHandle {
///     ctx.spawn(async move {
///         // ...
///     })
/// }
/// ```
pub mod rt {
    pub use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync, TaskHandle};
}

/// The keys of a bot: the application's [`PublicKey`](crypto::PublicKey),
/// which checks what Discord sends over HTTP, and the bot's own
/// [`SigningKey`](crypto::SigningKey), which signs the custom IDs of
/// persistent Views and flows.
///
/// ```
/// use rda::crypto::PublicKey;
///
/// // "Public Key" on the General Information page of the Developer Portal.
/// let key: PublicKey = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
///     .parse()?;
/// # let _ = key;
/// # Ok::<(), rda::crypto::PublicKeyError>(())
/// ```
#[cfg(any(
    feature = "gateway",
    feature = "http-mode",
    feature = "webhook-events",
    feature = "flows",
    feature = "oauth"
))]
pub mod crypto {
    pub use rda_rt::crypto::{
        CustomIdSigner, MIN_SECRET_LEN, PublicKey, PublicKeyError, SignError, SignedIdError,
        SigningKey, SigningKeyError,
    };

    #[cfg(feature = "test-util")]
    pub use rda_rt::crypto::RequestSigner;
}

/// Message, component, embed and modal builders (from `rda-http`).
pub use rda_http::builders;

/// Lazy pagers over lists Discord returns a page at a time, such as the
/// voters of a poll answer (from `rda-http`).
pub use rda_http::paginate;

/// The stable names of the metrics RDA reports, and of their labels (from
/// `rda-base`). Renaming one is a breaking change, so dashboards and alerts
/// can rely on them.
pub use rda_base::metrics;
/// Turns an async function into a slash or context-menu command.
///
/// ```
/// use rda::interaction::IncomingInteraction;
///
/// /// Rolls a die
/// #[rda::command]
/// async fn roll(
///     interaction: IncomingInteraction,
///     /// Number of sides
///     #[option(min = 2, max = 100)]
///     sides: Option<i64>,
/// ) -> rda::Result {
///     let _ = (interaction, sides.unwrap_or(6));
///     Ok(())
/// }
///
/// # fn routes(router: rda::interaction::router::Router) -> rda::interaction::router::Router {
/// router.register(roll)
/// # }
/// ```
///
/// The function stays as written and callable as `roll::run(..)`; the
/// macro puts it in an associated function of a unit struct with the
/// function's name, which implements
/// [`Command`](crate::interaction::command::Command). The first parameter
/// is the context: [`Ctx`](crate::interaction::ctx::Ctx) or the raw
/// [`IncomingInteraction`](crate::interaction::IncomingInteraction). Every other parameter
/// is an option read through
/// [`SlashOption`](crate::interaction::command::SlashOption) (`Option<T>`
/// makes it optional), a group of options (`#[derive(Args)]`) or an
/// extractor filled from the context
/// ([`Extract`](crate::interaction::ctx::Extract), such as
/// [`State<T>`](crate::interaction::ctx::State)), which adds no option.
///
/// The description comes from the first paragraph of the doc comment, or
/// `desc = ".."`. Command keys: `name = ".."`, `desc = ".."`,
/// `user_menu = ".."` and `message_menu = ".."` (context-menu entries, which
/// take no options), `entry_point` (the command that launches the app's
/// Activity; it takes no options, needs a description, is synced only
/// globally, and its handler usually calls
/// [`Ctx::launch_activity`](crate::interaction::ctx::Ctx::launch_activity)),
/// `guild_only`, `nsfw`, `contexts = [guild, bot_dm,
/// private_channel]` (where it can be used), `install = [guild, user]`
/// (which installations show it), `default_permissions = BAN_MEMBERS |
/// KICK_MEMBERS` (who sees it by default; `admins_only` for
/// administrators), `permissions = BAN_MEMBERS` (shorthand for the same
/// flags as `default_permissions`, `user_permissions` and
/// `bot_permissions` together; a separate key wins over it for its side;
/// top-level only, like `default_permissions`), `user_permissions = ..`
/// (what the user must be allowed to do in the channel, checked on every
/// use, also when a server admin lets others see the command),
/// `bot_permissions = ..` (the same for the bot, so that the user reads
/// which permission it lacks), `owners_only` (only the owners of the
/// application, or its team), `requires_sku = SKU` (a
/// [`SkuId`](crate::model::id::SkuId) expression: only with an active
/// entitlement to it; everyone else gets the upgrade button), `check = path` (repeatable: an `async fn(Ctx) ->
/// rda::Result` that must pass before the command runs; its user error is
/// shown to the user; `all(a, b)` needs every check and shows the first
/// rejection, `any(a, b)` needs one and shows the last rejection, so put
/// the most helpful check last; `requires_role(ROLE)` and
/// `any_role(A, B)` are ready-made checks for members with one of these
/// roles), `defer = off | auto | ephemeral` (whether a command
/// with no answer after 2.5 s is deferred, and how; default `auto`),
/// `ephemeral` (replies, followups and the automatic defer are seen only
/// by the user), `hidden` (left out of help listings such as
/// [`builtins::help`]; the command is still
/// registered and works, see
/// [`Command::is_hidden`](crate::interaction::command::Command::is_hidden)),
/// `category = "Moderation"` (the heading help listings show the command
/// under; for a group, all its subcommands), `cooldown = per_user(secs(5))` (also `per_member`,
/// `per_channel`, `per_guild`, `global`, `.uses(3)` for 3 uses per
/// period, and `.limit_by(path)` for a limit that depends on the user; see [`Cooldown`](crate::interaction::cooldown::Cooldown); on a
/// group one count covers all its subcommands), `concurrency =
/// per_guild(1)` (how many uses run at once; `.queue()` makes extra uses
/// wait instead of being rejected; see
/// [`Concurrency`](crate::interaction::concurrency::Concurrency)),
/// `on_error = path` (an `async fn(ErrorCtx) -> rda::Result` that gets the
/// command's errors before its groups', its plugin's and the global error
/// handler; return
/// [`ctx.propagate()`](crate::interaction::router::ErrorCtx::propagate) to
/// hand an error on), `middleware = path` (repeatable: an `async fn(Ctx,
/// Next<point::Command>) -> rda::Result` that runs around the command's
/// uses only, inside the global, plugin and group middleware; see
/// [`scope`](crate::interaction::scope) for the order), `prefix` (the
/// command is used from a message too, such as `!roll`; see below),
/// `prefix_only` (only from messages; it is not registered with Discord),
/// `aliases = ["r"]` (more names for the prefix form), `typing` (the
/// prefix form shows "the bot is typing" while it runs), `rerun_on_edit`
/// (with `prefix`: editing the message runs the command a second time; for
/// commands that only show something, see
/// [`PrefixSpec::rerun_on_edit`](crate::interaction::prefix::PrefixSpec::rerun_on_edit)),
/// `crate = path` (where the macro finds `rda`, for a crate that re-exports
/// it).
///
/// With `prefix`, one function is both a slash command and a prefix
/// command. The client needs a prefix (`ClientBuilder::prefix`) and the
/// Message Content intent, and the options are read from the words after the
/// name; see [`prefix`](crate::interaction::prefix):
///
/// ```
/// use rda::prelude::*;
///
/// /// Repeats a text: `/echo` and `!echo 3 good morning`
/// #[command(prefix, aliases = ["say"])]
/// async fn echo(ctx: Ctx, times: u8, #[option(rest)] text: String) -> Result {
///     ctx.reply(text.repeat(usize::from(times))).await?;
///     Ok(())
/// }
/// # let _ = echo;
/// ```
///
/// The same keys work on `#[group]`, where checks run before every
/// subcommand's own, `defer`/`ephemeral` are inherited by subcommands that
/// do not set them, `on_error` gets every subcommand's errors after the
/// subcommand's own error handler, `middleware` runs around every
/// subcommand, and `hidden` hides the group with all its subcommands.
///
/// ```
/// use rda::interaction::ctx::Ctx;
/// use rda::interaction::router::ErrorCtx;
/// use rda::middleware::{Next, point};
///
/// async fn explain(ctx: ErrorCtx) -> rda::Result {
///     if ctx.error().is_user() {
///         return ctx.propagate();
///     }
///     ctx
///         .reply(rda::builders::Reply::new().content("The archive is offline."))
///         .await?;
///     Ok(())
/// }
///
/// async fn audit(ctx: Ctx, next: Next<point::Command>) -> rda::Result {
///     let user = ctx.user_id();
///     let result = next.run(ctx).await;
///     let _ = user; // record the use here
///     result
/// }
///
/// /// Searches the archive
/// #[rda::command(on_error = explain, middleware = audit)]
/// async fn search(ctx: Ctx, query: String) -> rda::Result {
///     ctx.reply(format!("Nothing found for {query}.")).await?;
///     Ok(())
/// }
/// # let _ = search;
/// ```
///
/// The command becomes a unit struct of the function's name. A parameter
/// of the command itself may share that name (`color` with an option
/// `color`). Other variables and parameters in the same module cannot: Rust
/// reads such a binding as a pattern matching the struct (a type mismatch
/// error mentioning the struct). Name them differently from commands and
/// groups.
///
/// Without `name`, the command is called like the function: `level_roles`
/// is `/level_roles`. For hyphens (`/level-roles`), as Discord's own
/// commands have them, put this into the `Cargo.toml` of the crate; it is
/// for all its commands and groups that do not set a name:
///
/// ```toml
/// [package.metadata.rda]
/// command-names = "kebab-case"
/// ```
///
/// An option is described by the first paragraph of the doc comment on its
/// parameter, or `desc = ".."`; with neither, by the parameter's name. Rust
/// itself allows no doc comment there: the macro takes it off.
///
/// Option keys (`#[option(..)]`): `name`, `desc`, `min`, `max`,
/// `min_length`, `max_length`, `choices = ["red", "blue"]` or
/// `choices = [1, 5, 10]` (the only values of a `String`, integer or `f64`
/// option, at most 25; see below), `channel_types = [text, voice]` (the
/// channel types a channel option offers: `text`, `dm`, `voice`,
/// `group_dm`, `category`, `announcement`, `announcement_thread`,
/// `public_thread`, `private_thread`, `stage_voice` (or `stage`),
/// `directory`, `forum`, `media`; the channel types of
/// [`resolved`](crate::interaction::resolved) such as `TextChannel` set it by
/// themselves and reject the key),
/// `types = ["image", ".zip"]` (the files an
/// [`Attachment`](crate::model::message::Attachment) option accepts:
/// `image`, `video`, `audio` or dot-prefixed extensions, at most 10;
/// Discord filters the picker and RDA rejects other files with a user
/// error, see
/// [`check_file_types`](crate::interaction::resolved::check_file_types)),
/// `default = expr` (the option becomes optional while the parameter keeps
/// its plain type `T`, not `Option<T>`; a missing option, or a missing
/// word in a prefix use, takes the expression's value, evaluated each
/// time; a string literal converts with `Into`, so `default = "en"` works
/// for `String`; Discord never sees the value, so name it in the
/// description if users should know it),
/// for the prefix form `rest` (the last option takes the rest of the text as
/// typed), `greedy` (a `Vec<T>` takes as many words as parse as `T`;
/// `prefix_only` commands only) and `flag` (a `bool` that is `true` when the
/// text has `--name`, or another type that takes the word after it, as in
/// `--days 7`), of which an option takes at most one,
/// and `autocomplete = path` naming an
/// `async fn(AutocompleteCtx, String) -> impl IntoSuggestions` that gets what
/// the user typed so far (see
/// [`autocomplete`](crate::interaction::autocomplete)). The command's
/// permissions, `owners_only`, `requires_sku` and `check` functions run
/// before the completer, and a user who fails them gets no suggestions;
/// `checks = false` next to `autocomplete` skips them for that option (see
/// [`Command::autocomplete_checks_at`](crate::interaction::command::Command::autocomplete_checks_at)).
///
/// With `choices`, Discord lets users pick one of the values and nothing
/// else. In a prefix use a text may be typed in any case and reaches the
/// handler as the list has it; anything that is not listed is refused with
/// the allowed values, or left for the parameters after it when the option
/// is optional. Discord shows each value as it is: for names of their own,
/// or a type that the compiler checks a `match` on, derive
/// [`Choice`](macro@Choice) on an enum.
///
/// ```
/// use rda::prelude::*;
///
/// /// Buys tickets: `/tickets` and `!tickets window 5`
/// #[command(prefix)]
/// async fn tickets(
///     ctx: Ctx,
///     #[option(choices = ["window", "aisle"])] seat: String,
///     #[option(choices = [1, 2, 5], default = 1)] count: u8,
/// ) -> Result {
///     ctx.reply(format!("{count} at the {seat}")).await?;
///     Ok(())
/// }
/// # let _ = tickets;
/// ```
///
/// Names, descriptions and option counts are checked at compile time. That
/// optional options come last, as Discord demands, is too for the plain
/// types; the client checks it for all when it is built. The options of a
/// `prefix_only` command, which Discord never sees, can have any order: a
/// word that is no value of an optional one is left for the next.
#[cfg(feature = "framework")]
pub use rda_macros::command;

/// Makes a fieldless enum a slash command option with one predefined
/// choice per variant.
///
/// ```
/// #[derive(rda::Choice, Debug, PartialEq)]
/// enum Unit {
///     Celsius,
///     #[choice(name = "°F")]
///     Fahrenheit,
/// }
///
/// assert_eq!(Unit::Fahrenheit.choice_name(), "°F");
/// ```
///
/// The user sees each variant's name (or `#[choice(name = "..")]`); the
/// value Discord sends back is the variant name in snake_case (or
/// `#[choice(value = "..")]`). Values are stable strings, not positions, so
/// adding or reordering variants keeps registered choices meaning the same;
/// renaming a variant changes its value unless `value` pins it. At most 25
/// variants (use autocomplete for more); names and values are 1-100
/// characters and values must be unique, all checked at compile time.
/// `Option<Unit>` makes the option optional. The derive also adds
/// `choice_name()`, the name shown for a value, and `choice_value()`, the
/// value itself. A string enum is read from its value with `text.parse()`
/// ([`FromStr`](std::str::FromStr)), so `Selected<Unit>` reads a select menu
/// whose option values are the choice values.
///
/// # More uses of the same enum
///
/// Every `Choice` fits in more places than a slash command:
///
/// - It is an option of commands with a prefix form too
///   ([`FromArg`](crate::model::utils::args::FromArg)). Users type the value
///   or the name of a choice, in any case; a name with spaces needs quotes.
/// - `CHOICES` is a slice of all variants, and `select_options()` gives them
///   as options of a select menu (`select_option()` for one of them).
/// - It can be a placeholder of a custom ID
///   ([`IdSegment`](crate::interaction::component::IdSegment)), written as
///   its value. An enum with a `:` in a value cannot, since that separates
///   the parts of the ID.
///
/// ```
/// use rda::prelude::*;
///
/// #[derive(Choice, Clone, Copy, Debug, PartialEq)]
/// enum Unit {
///     Celsius,
///     Fahrenheit,
/// }
///
/// /// Shows the weather: `/weather` and `!weather fahrenheit`
/// #[command(prefix)]
/// async fn weather(ctx: Ctx, unit: Unit) -> Result {
///     let units = Select::string(unit_chosen::id()).options(Unit::select_options());
///     let again = Button::primary(refresh::id(unit), "Refresh");
///     ctx.reply("12°")
///         .component(Component::row([units]))
///         .component(Component::row([again]))
///         .await?;
///     Ok(())
/// }
///
/// #[component("refresh:{unit}")]
/// async fn refresh(ctx: ComponentCtx, unit: Unit) -> Result {
///     ctx.update(format!("12° {}", unit.choice_name())).await?;
///     Ok(())
/// }
///
/// #[component("unit")]
/// async fn unit_chosen(ctx: ComponentCtx, Selected(units): Selected<Unit>) -> Result {
///     Ok(())
/// }
/// # assert_eq!(Unit::CHOICES, [Unit::Celsius, Unit::Fahrenheit]);
/// # let _ = weather;
/// ```
///
/// # Numbers
///
/// `#[choice(integer)]` or `#[choice(number)]` on the enum makes an
/// integer or number option instead. Each variant then needs its value:
/// a discriminant (`Small = 25`, integers only) or
/// `#[choice(value = 0.5)]`; `choice_value()` returns it as `i64` or
/// `f64`. Integer values must lie between -(2^53 - 1) and 2^53 - 1.
///
/// ```
/// #[derive(rda::Choice)]
/// #[choice(integer)]
/// enum Size {
///     Small = 25,
///     Large = 40,
/// }
///
/// assert_eq!(Size::Large.choice_value(), 40);
/// ```
#[cfg(feature = "framework")]
pub use rda_macros::Choice;

/// Makes a struct the values of an application's linked roles
/// ([`RoleMetadata`](crate::linked_roles::RoleMetadata)); see
/// [`linked_roles`].
///
/// Each field is one role connection metadata record, marked with the
/// comparison servers can require of it:
///
/// | Comparison | Field type | The user's value must be |
/// |---|---|---|
/// | `integer_gte`, `integer_lte` | an integer (`i64`, `u32`, ..) | at least / at most the server's |
/// | `integer_eq`, `integer_neq` | an integer | equal / not equal to the server's |
/// | `datetime_gte`, `datetime_lte` | a [`Timestamp`](crate::model::timestamp::Timestamp) | at most / at least so many days ago |
/// | `boolean_eq`, `boolean_neq` | `bool` | true / false |
///
/// An `Option` of the type leaves the value out when `None`. Other field
/// keys:
///
/// - `key = ".."`: the record's key, 1-50 characters of `a-z`, `0-9` and
///   `_`; the field name by default. Renaming a key changes the record:
///   servers that required the old one lose the requirement.
/// - `name = ".."`: the name server admins see (1-100 characters); the
///   field name in words by default (`trophy_count` → "Trophy count").
/// - `description = ".."` (1-200 characters); the first paragraph of the
///   field's doc comment by default. One of the two is required.
/// - `name_localizations("de" = "..", ..)` and
///   `description_localizations(..)`: translations by Discord locale.
///
/// A field marked `#[meta(platform_username)]` (a `String`, or an
/// `Option<String>`) is the user's name on your platform instead, and
/// `#[meta(skip)]` leaves a field out. Every field needs one of these
/// markers. Discord's limits (at most five records, unique keys, the key
/// characters, the lengths, the locales) are checked at compile time.
/// `#[meta(crate = path)]` on the struct changes the `rda` path.
///
/// ```
/// use rda::linked_roles::RoleMetadata;
/// use rda::model::timestamp::Timestamp;
///
/// #[derive(rda::RoleConnectionMetadata)]
/// struct Rank {
///     /// Reached at least this level
///     #[meta(integer_gte, name = "Level")]
///     level: i64,
///     /// Played for at least this many days
///     #[meta(datetime_lte, key = "first_game", name = "Playing since")]
///     first_game: Option<Timestamp>,
/// }
///
/// let rank = Rank { level: 3, first_game: None };
/// assert_eq!(Rank::records().len(), 2);
/// assert_eq!(
///     serde_json::to_string(&rank.to_connection()).unwrap(),
///     r#"{"metadata":{"level":"3"}}"#,
/// );
/// ```
pub use rda_macros::RoleConnectionMetadata;

/// Makes a struct with named fields a typed modal form
/// ([`Modal`](crate::interaction::modal::Modal)); see
/// [`interaction::modal`].
///
/// `#[modal(title = "..")]` (1-45 characters) on the struct; each field is
/// a text input in a label: `String` is required, `Option<String>`
/// optional (`None` when left empty). Field keys (`#[input(..)]`): `label`
/// (required, 1-45 characters), `description` (up to 100), `placeholder`
/// (up to 100, for text boxes and menus; radio buttons and color pickers
/// show none),
/// `paragraph` (a multi-line box), `min_length`,
/// `max_length` (up to 4000), `min` and `max` for a number or a
/// `Duration` (`max = 28`, `min = mins(1)`) and for how many values a `Vec`
/// takes (`min = 1` makes it required), `channel_types = [text]` for
/// a `ChannelId` or `ResolvedChannel`, and `types = ["image", ".pdf"]` for an
/// `Attachment` (all as in [`#[command]`](macro@crate::command)). Other field types show inputs of
/// their own; see [`ModalField`](crate::interaction::modal::ModalField). At
/// most 5 fields. `#[modal(crate = path)]`
/// changes the `rda` path.
#[cfg(feature = "framework")]
pub use rda_macros::Modal;

/// Makes an `async fn` a modal submission handler routed by a custom ID
/// template, with a typed `id(..)` builder; see [`interaction::modal`].
///
/// The template works as in [`component`]; the first parameter is
/// [`ModalCtx`](crate::interaction::modal::ModalCtx), `Ctx` or
/// `IncomingInteraction`, and a parameter whose type derives
/// [`Modal`](crate::interaction::modal::Modal) receives the parsed form.
/// Register it with
/// [`Router::register_modal`](crate::interaction::router::Router::register_modal).
#[cfg(feature = "framework")]
pub use rda_macros::modal;

/// Makes an `async fn` a component handler routed by a custom ID template,
/// with a typed `id(..)` builder; see
/// [`interaction::component`].
///
/// `#[component("vote:{poll}:{choice}")]`: the template starts with a fixed
/// prefix, and each `{name}` placeholder is a parameter of that name whose
/// type implements
/// [`IdSegment`](crate::interaction::component::IdSegment); placeholders
/// are separated by fixed text. The first parameter is the context
/// ([`ComponentCtx`](crate::interaction::component::ComponentCtx), `Ctx` or
/// `IncomingInteraction`); the other parameters are extractors. Keys after the
/// template: `unbounded` (allows a last `String` placeholder),
/// `defer = update | reply | off` and `crate = path`. A template whose
/// longest ID exceeds 100 characters does not compile.
///
/// `defer` chooses what happens to a click not answered within 2.5
/// seconds: `update` (the default) acknowledges it and leaves the clicked
/// message as it is until the handler changes it; `reply` shows a new
/// "thinking…" message that the handler's reply fills; `off` does nothing,
/// for a handler that opens a modal late or answers in time itself.
/// `#[modal]` takes the same key; a form that was not opened from a message
/// has none to leave as it is, so `update` shows "thinking…" there too.
///
/// A message with buttons can be seen, and clicked, by more people than
/// used the command. These keys of [`command`] work here too, and on
/// `#[modal]`: `guild_only`, `user_permissions`, `bot_permissions`,
/// `permissions` (both), `owners_only`, `requires_sku`, `check`,
/// `cooldown` and `concurrency`. They are checked before the parameters are
/// read, with the same messages as for commands.
///
/// `ephemeral`, `on_error` and `middleware` work as on a command as well:
/// only the user sees the replies, an error handler of its own gets its
/// errors first, and its [`middleware::component`] functions (of a
/// `#[modal]`, [`middleware::modal`] ones) run around it. For a slow click whose answer only the user should see, write
/// `defer = reply, ephemeral`.
///
/// ```
/// use rda::prelude::*;
///
/// #[component("settings:reset", user_permissions = MANAGE_GUILD)]
/// async fn reset(ctx: ComponentCtx) -> Result {
///     ctx.update("Everything is back to the start.").await?;
///     Ok(())
/// }
/// ```
#[cfg(feature = "framework")]
pub use rda_macros::component;

/// Makes an inherent impl block a [`View`](crate::interaction::view::View):
/// its `render` builds the message, and each `#[action] async fn` is one
/// thing its buttons and selects do. See [`interaction::view`].
///
/// ```no_run
/// use rda::prelude::*;
///
/// struct Counter {
///     count: i64,
/// }
///
/// #[view]
/// impl Counter {
///     fn render(&self, ui: &mut Ui<Self>) {
///         ui.content(format!("Count: **{}**", self.count));
///         // A method path names its action; go-to-definition works.
///         ui.button("+1", Self::inc).button("-1", Self::dec);
///         // So does the generated enum, for any other button style.
///         ui.button_with(CounterAction::Reset, |id| Button::danger("Reset", id));
///     }
///
///     /// Adds one.
///     #[action]
///     async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
///         self.count += 1;
///         Ok(())
///     }
///
///     #[action]
///     async fn dec(&mut self, _ctx: ComponentCtx) -> Result {
///         self.count -= 1;
///         Ok(())
///     }
///
///     /// Extra parameters are extractors, as in a command.
///     #[action]
///     async fn reset(&mut self, ctx: ComponentCtx, State(limit): State<u32>) -> Result {
///         ensure!(self.count.unsigned_abs() <= u64::from(*limit), "Too far gone to reset.");
///         self.count = 0;
///         ctx.reply("Reset.").ephemeral().await?;
///         Ok(())
///     }
/// }
///
/// /// A counter with buttons
/// #[command]
/// async fn counter(ctx: Ctx) -> Result {
///     ctx.reply_view(Counter { count: 0 }).await?;
///     Ok(())
/// }
/// # let _ = counter;
/// ```
///
/// The macro generates:
///
/// - `pub enum {Type}Action` (here `CounterAction`), one variant per
///   `#[action]` method in PascalCase (`Inc`, `Dec`, `Reset`), with
///   [`ViewAction`](crate::interaction::view::ViewAction): its custom ID
///   text is the method's name, so keep names short;
/// - `impl View`, with `render` moved into it and `on_action` calling the
///   method of the clicked action. The method's parameters after
///   `&mut self` and the context are
///   [extractors](crate::interaction::ctx::Extract); one that fails stops
///   the action with its error. An action returns `Result`; an error goes
///   to the router's error handlers, as a command's does.
///
/// To put data on a button, name the parameters it fills in
/// `#[action(..)]`; they come right after the context, and their types are
/// those of custom ID placeholders (whole numbers, `bool`, IDs, `String` as
/// the last one, and types with
/// [`IdSegment`](crate::interaction::component::IdSegment)). The enum's
/// variant carries them, which is how a button names such an action:
///
/// ```no_run
/// use rda::prelude::*;
///
/// struct Lights {
///     on: [bool; 5],
/// }
///
/// #[view]
/// impl Lights {
///     fn render(&self, ui: &mut Ui<Self>) {
///         for (index, on) in (0u8..).zip(self.on) {
///             ui.button(if on { "on" } else { "off" }, LightsAction::Switch(index));
///         }
///     }
///
///     #[action(index)]
///     async fn switch(&mut self, _ctx: ComponentCtx, index: u8) -> Result {
///         let light = self.on.get_mut(usize::from(index));
///         let light = light.or_user("There is no such light.")?;
///         *light = !*light;
///         Ok(())
///     }
/// }
/// ```
///
/// A method marked `#[check]`, `fn(&self, ctx: &ComponentCtx) -> Result`
/// (`async` if it has to wait), runs before every action; an error keeps
/// the action from running (see
/// [`View::check`](crate::interaction::view::View::check)).
///
/// `ui.button("+1", Self::inc)` finds the action of the method item
/// while rendering; a method without `#[action]` makes the render fail
/// with an internal error that names it.
///
/// Keys: `timeout = mins(2)` closes the View after two minutes without
/// clicks instead of five, and `disable_on_timeout` then grays out its
/// buttons, selects and menu items; for anything else at that moment, mark an
/// `async fn(&mut self, ctx: ViewTimeout) -> Result` of the block with
/// `#[on_timeout]` (see
/// [`View::on_timeout`](crate::interaction::view::View::on_timeout)).
/// `persistent` also implements
/// `interaction::persistent::PersistentView`
/// (feature `gateway`; the type must implement serde's
/// `Serialize` and `Deserialize`), with `name = ".."` (default: the type
/// name; changing it ends the open Views of the type), `version = N`,
/// `state_in_kv` and `remove_on_expiry`. A `fn ttl(&self) -> Duration` in
/// a persistent block moves into that impl. `crate = path` changes the
/// `rda` path.
///
/// The type cannot be generic, and the block needs a `render` and at
/// least one action.
///
/// ```compile_fail
/// use rda::prelude::*;
///
/// struct Counter;
///
/// #[view]
/// impl Counter {
///     fn render(&self, ui: &mut Ui<Self>) {}
///
///     #[action]
///     fn inc(&mut self, _ctx: ComponentCtx) {} // not an `async fn`
/// }
/// ```
#[cfg(feature = "framework")]
pub use rda_macros::view;

/// Marks a method of a [`#[view]`](crate::view) impl block as one of the
/// View's actions. `#[view]` reads it; on its own it is a compile error.
///
/// ```compile_fail
/// use rda::prelude::*;
///
/// struct Counter;
///
/// impl Counter {
///     #[action] // no `#[view]` on the block
///     async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
///         Ok(())
///     }
/// }
/// ```
#[cfg(feature = "framework")]
pub use rda_macros::action;

/// Implements [`ViewAction`](crate::interaction::view::ViewAction) for an
/// enum: each variant's custom ID text is its name in `snake_case`, for a
/// hand-written [`View`](crate::interaction::view::View); `#[view]`
/// generates its own enum. `#[view_action(crate = path)]` changes the `rda`
/// path.
///
/// A variant may carry data, `Cell(u8, u8)`, whose text follows the name
/// after dots (`cell.2.0`): whole numbers, `bool`, IDs and types with
/// [`IdSegment`](crate::interaction::component::IdSegment), and a `String`
/// as the last one. The texts must be free of `:`, and all but the last of
/// dots. A custom ID has at most 100 characters.
///
/// ```
/// use rda::interaction::view::ViewAction;
///
/// #[derive(rda::ViewAction, Debug, PartialEq)]
/// enum Step {
///     Next,
///     GoBack,
///     Jump(u32),
/// }
///
/// let mut text = String::new();
/// Step::GoBack.write(&mut text);
/// assert_eq!(text, "go_back");
/// assert_eq!(Step::parse("next"), Some(Step::Next));
/// assert_eq!(Step::parse("jump.12"), Some(Step::Jump(12)));
/// assert_eq!(Step::parse("jump.far"), None);
/// ```
#[cfg(feature = "framework")]
pub use rda_macros::ViewAction;

/// Makes a unit struct a slash command made of subcommands.
///
/// ```
/// use rda::interaction::IncomingInteraction;
///
/// /// Manage tags
/// #[rda::group(subcommands(tag_add, tag_config))]
/// pub struct tag;
///
/// /// Add a tag
/// #[rda::command(name = "add")]
/// async fn tag_add(interaction: IncomingInteraction, name: String) -> rda::Result {
///     let _ = (interaction, name);
///     Ok(())
/// }
///
/// /// Tag settings
/// #[rda::group(name = "config", subcommands(tag_config_reset))]
/// pub struct tag_config;
///
/// /// Reset the settings
/// #[rda::command(name = "reset")]
/// async fn tag_config_reset(interaction: IncomingInteraction) -> rda::Result {
///     let _ = interaction;
///     Ok(())
/// }
///
/// # fn routes(router: rda::interaction::router::Router) -> rda::interaction::router::Router {
/// router.register(tag) // `/tag add`, `/tag config reset`
/// # }
/// ```
///
/// The subcommands are `#[command]`s or nested groups (Discord allows two
/// levels: `/tag config reset`). Only the top group is registered; uses and
/// autocomplete requests are routed down the subcommand path. A subcommand
/// takes its name from its own `name` key. Keys: `subcommands(..)`,
/// `name`, `desc` (default: the first doc paragraph), `default = path`
/// (with `prefix`: the subcommand that runs when a message names none, so
/// `!tag rules` works like `!tag show rules`; see
/// [`PrefixSpec::default_subcommand`](crate::interaction::prefix::PrefixSpec::default_subcommand)),
/// `prefix` (the group is used from messages too: every subcommand needs
/// `prefix` or `prefix_only` as well), `prefix_only` (from messages only),
/// `aliases = [".."]`, the top-level keys of [`command`], and `crate`.
///
/// The keys that change who sees the command and where
/// (`guild_only`, `nsfw`, `permissions`, `default_permissions`,
/// `contexts`, `install`) apply to the whole command, so they go on the top group. A listed
/// subcommand or nested group that sets one fails to compile, rather than
/// being registered without it:
///
/// ```compile_fail
/// use rda::interaction::IncomingInteraction;
///
/// /// Moderation
/// #[rda::group(subcommands(moderation_ban))]
/// pub struct moderation;
///
/// /// Ban a member
/// #[rda::command(name = "ban", default_permissions = BAN_MEMBERS)]
/// async fn moderation_ban(interaction: IncomingInteraction) -> rda::Result {
///     let _ = interaction;
///     Ok(())
/// }
/// ```
///
/// Commands made with
/// [`GroupBuilder`](crate::interaction::builder::GroupBuilder) are checked
/// when the client is built, like every command definition.
#[cfg(feature = "framework")]
pub use rda_macros::group;

/// Makes an `async fn` a background job: a unit struct of the same name
/// that implements [`JobHandler`](crate::jobs::JobHandler); see
/// [`jobs`].
///
/// ```
/// use rda::jobs::{Job, JobCtx};
/// use rda::prelude::*;
///
/// /// Deletes a channel after a while.
/// #[rda::job(max_attempts = 5, timeout = secs(30), backoff = exponential(secs(5), hours(1)))]
/// async fn delete_later(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
///     ctx.http().api().delete_channel(channel).await?;
///     Ok(())
/// }
///
/// # fn jobs(store: rda::store::Store) -> rda::jobs::Jobs {
/// rda::jobs::Jobs::new(store).register(delete_later)
/// # }
/// ```
///
/// The first parameter is the [`JobCtx`](crate::jobs::JobCtx), the second
/// the payload as `Job(value): Job<T>` (or `payload: Job<T>`), where `T`
/// is serde-serializable. Shared values may follow, as in other handlers:
/// [`State<T>`](crate::interaction::ctx::State), `Arc<Cache>`, `Resolver`,
/// `Http` and types of your own that implement
/// [`FromContext`](crate::context::FromContext).
/// Keys: `name = "..."` (the saved name; the
/// function's name by default), `former_names = ["..."]` (the names it had
/// before, so that jobs saved under them still run),
/// `max_attempts`, `timeout`, `outage_limit` (how long
/// [outages](crate::jobs#outages) use no attempt),
/// `backoff = exponential(base, cap)` or `fixed(wait)`,
/// `misfire = fire_now()`, `fire_within(max_late)`,
/// `skip()` or `skip_after(threshold)`, `priority = High`, `Normal`, `Low`
/// or `Bulk`, `unique = args`, `queue = "name"` (see
/// [`JobOptions`](crate::jobs::JobOptions)),
/// `version = n` with `migrate_from = Old` or `[Oldest, .., Old]` (the
/// payload types of the versions before `n`, each converting with `From`
/// into the next; see [`JobHandler::migrate`](crate::jobs::JobHandler::migrate))
/// and `crate = path`. Durations use [`secs`](crate::prelude::secs) and the
/// other helpers, which are in scope inside the keys.
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
pub use rda_macros::job;

/// Makes an `async fn` a recurring task: a unit struct of the same name
/// that implements [`TaskHandler`](crate::tasks::TaskHandler); see
/// [`tasks`].
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::{TaskCtx, Tasks};
///
/// struct Db;
///
/// impl Db {
///     async fn purge_expired(&self) -> Result {
///         Ok(())
///     }
/// }
///
/// /// Deletes expired rows every hour.
/// #[rda::task(every = hours(1), jitter = mins(1))]
/// async fn cleanup(ctx: TaskCtx, State(db): State<Db>) -> Result {
///     ctx.guard().await?;
///     db.purge_expired().await
/// }
///
/// let tasks = Tasks::new().register(cleanup);
/// # let _ = tasks;
/// ```
///
/// The first parameter is the [`TaskCtx`](crate::tasks::TaskCtx); each
/// further one is a shared value, read on every run: `State(value):
/// State<T>`, `Arc<Cache>`, `Resolver`, `Http` or a type of your own that
/// implements [`FromContext`](crate::context::FromContext). Keys: the schedule, `every = period` (fixed rate),
/// `fixed_delay = delay` or `cron = "pattern", tz = "Zone/Name"` (feature
/// `cron`, see [`Cron`]; an invalid pattern or zone
/// panics when the task is registered); `start_after`, `jitter`, `overlap = Skip`,
/// `Queue1` or `Allow`;
/// `scope = process` (every process runs the task, the default),
/// `scope = singleton` (one process at a time, see
/// [singletons](crate::tasks#singletons)) with `lease_ttl`, or
/// `scope = cluster` (once per occurrence across processes, see
/// [cluster tasks](crate::tasks#cluster-tasks)) with `misfire = coalesce`,
/// `skip` or `fire_all(max)` (see [`TaskOptions`](crate::tasks::TaskOptions));
/// `count = n` (stop after `n` runs in this process); `retry(times, delay)`
/// (repeat a failed run, see
/// [`TaskOptions::retry`](crate::tasks::TaskOptions::retry)); `timeout = limit`
/// (end a run that takes longer, see
/// [`TaskOptions::timeout`](crate::tasks::TaskOptions::timeout)); `before = path` and
/// `after = path`, each an `async fn(TaskCtx) -> Result` run once before
/// the first run and after the last one (see
/// [`TaskOptions::before`](crate::tasks::TaskOptions::before));
/// `name = "..."` (the function's name by default) and `crate = path`.
/// A running task is controlled with a
/// [`TaskControl`](crate::tasks::TaskControl).
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::{TaskCtx, Tasks};
///
/// async fn connect(ctx: TaskCtx) -> Result {
///     println!("{}: connecting", ctx.name());
///     Ok(())
/// }
///
/// async fn disconnect(ctx: TaskCtx) -> Result {
///     println!("{}: disconnecting", ctx.name());
///     Ok(())
/// }
///
/// /// Retries the import three times, a minute apart.
/// #[rda::task(every = mins(1), count = 3, before = connect, after = disconnect)]
/// async fn import(ctx: TaskCtx) -> Result {
///     Ok(())
/// }
///
/// let tasks = Tasks::new().register(import);
/// let runs = tasks.of::<import>().map(|control| control.runs());
/// assert_eq!(runs, Some(0));
/// ```
/// Durations use [`secs`](crate::prelude::secs) and the other helpers,
/// which are in scope inside the keys.
///
#[cfg_attr(feature = "cron", doc = "[`Cron`]: crate::tasks::Cron")]
#[cfg_attr(not(feature = "cron"), doc = "[`Cron`]: crate#feature-flags")]
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub use rda_macros::task;

/// Makes an `async fn` a flow: a unit struct of the same name that
/// implements [`IntoFlow`](crate::flow::IntoFlow); see [`flow`](mod@flow).
///
/// ```no_run
/// use rda::flow::Flow;
/// use rda::prelude::*;
///
/// struct Tickets;
///
/// #[rda::flow(version = 1, idle = mins(10), ttl = hours(24))]
/// async fn ticket(flow: Flow, State(tickets): State<Tickets>) -> Result {
///     let urgent = flow.confirm("urgent", "Is it urgent?").await?;
///     let number: u64 = flow
///         .once("create", async || {
///             let _ = (&tickets, urgent); // save the ticket here
///             Ok(7)
///         })
///         .await?;
///     flow.finish(format!("Ticket #{number} opened.")).await
/// }
///
/// /// Opens a ticket
/// #[command]
/// async fn open_ticket(ctx: Ctx) -> Result {
///     ctx.start_flow(ticket).await
/// }
///
/// # fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
/// # let builder = Client::builder(Token::from_env()?);
/// let builder = builder.state(Tickets).commands(open_ticket).flows((ticket,));
/// # let _ = builder;
/// # Ok(())
/// # }
/// ```
///
/// The first parameter is the [`Flow`](crate::flow::Flow); each further
/// one is a `State<T>` (or another
/// [`FromContext`](crate::context::FromContext)), read again on every run.
/// Keys: `name = "..."` (the saved name; the function's name by default),
/// `version = n` (from 1; raise it when the steps change), `idle` and
/// `ttl` (see [`FlowBuilder`](crate::flow::FlowBuilder); durations use
/// [`mins`](crate::prelude::mins) and the other helpers, which are in
/// scope inside the keys), `shared` (anyone may answer) and
/// `crate = path`.
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
pub use rda_macros::flow;

/// Generates typed translation keys from a folder of Fluent files.
///
/// `i18n!("locales")` reads `locales/<discord-locale>/*.ftl` (relative to
/// the crate's `Cargo.toml`) at compile time and expands to a `msg`
/// module with:
///
/// - one struct per message, named after its key (`ticket-created` →
///   `msg::TicketCreated`), with one public field per `$variable`
///   (`$user-name` → `user_name`). Fields take any
///   [`ToArg`](crate::i18n::ToArg) value: text, a number, an ID, a mention or
///   a formatted time.
///   A message without variables is a unit struct.
/// - `msg::locales()`, every file built into the binary as
///   [`Locales`](crate::i18n::Locales), ready for
///   [`ClientBuilder::locales`](crate::client::ClientBuilder::locales).
///
/// ```ignore
/// rda::i18n!("locales");
///
/// async fn roll(ctx: Ctx) -> rda::Result {
///     ctx.reply(ctx.t(msg::Rolled { user: "Ana", number: 4 })).await?;
///     Ok(())
/// }
/// ```
///
/// The fields of a message are the variables any locale uses for it.
/// Keys starting with `cmd-`, `user-cmd-`, `msg-cmd-` or `entry-cmd-`
/// (command translations) or `rda-` (RDA's own texts, see
/// [`texts`]) get no struct.
///
/// Compile errors: a folder not named after a Discord locale, no folder
/// for the default locale, a key translated in some locale but missing
/// from the default one, two keys or variables that become the same Rust
/// name, and a path outside the crate. Fluent syntax errors are reported
/// by `msg::locales()` at start-up.
///
/// Settings: `default = "en-GB"` picks the default locale (`en-US`
/// otherwise); `crate = path` names the `rda` crate when it is renamed.
///
/// Cargo rebuilds when an existing file changes; after adding a new file
/// or folder, touch the file that invokes the macro.
#[cfg(feature = "i18n")]
pub use rda_macros::i18n;

/// `include_skus!("skus.lock")` reads the SKU lock file (relative to the
/// crate's `Cargo.toml`, see [`model::sku_lock`] for the format) at
/// compile time and expands to a `skus` module with one
/// [`SkuId`](model::id::SkuId) constant per line, ready for
/// `#[command(requires_sku = skus::PRO)]` and premium buttons, and
/// `skus::LOCK`, the file's text.
///
/// ```ignore
/// rda::include_skus!("skus.lock");
///
/// #[command(requires_sku = skus::PRO)]
/// async fn export(ctx: Ctx) -> rda::Result { /* .. */ Ok(()) }
/// ```
///
/// Compile errors: a missing or unreadable file, a line that does not
/// follow the format, a name used twice, and a path outside the crate.
/// Whether the SKUs still exist on Discord cannot be known at compile
/// time: check that at start-up with
/// `rda::monetization::verify_skus(&http, application, skus::LOCK)`.
/// Write the file from Discord's list with
/// [`model::sku_lock::render`].
///
/// `crate = path` names the `rda` crate when it is renamed:
/// `include_skus!("skus.lock", crate = my_rda)`. Cargo rebuilds when the
/// file changes.
///
/// A missing file does not compile:
///
/// ```compile_fail
/// rda::include_skus!("no-such-file.lock");
/// ```
pub use rda_macros::include_skus;

/// Makes a struct with named fields a group of options
/// ([`Args`](crate::interaction::command::Args)); as a command parameter
/// its fields are flattened into the command's options.
///
/// ```
/// use rda::interaction::IncomingInteraction;
///
/// #[derive(rda::Args)]
/// struct Location {
///     /// City name
///     city: String,
///     /// Two-letter country code
///     #[option(max_length = 2)]
///     country: Option<String>,
/// }
///
/// /// Shows the weather
/// #[rda::command]
/// async fn weather(interaction: IncomingInteraction, location: Location) -> rda::Result {
///     let _ = (interaction, location.city, location.country);
///     Ok(())
/// }
/// ```
///
/// Each field is one option, named after the field (or `#[option(name)]`)
/// and described by the first paragraph of its doc comment (or
/// `#[option(desc)]`; the field name if neither). The field keys are those
/// of `#[command]` parameters (`min`, `max`, `min_length`, `max_length`,
/// `choices`, `channel_types`, `types`, `default`, `autocomplete`,
/// `checks`). Several `Args` and plain options can be mixed in one
/// command; overlapping option names are rejected when the command is
/// validated. `#[args(crate = path)]` changes the `rda` path.
///
/// `#[args(prefix)]` makes the group usable in commands with a
/// [prefix form](macro@command) too: its fields are read from the message one
/// after the other, where the group stands among the parameters. Each field is
/// then of a type a message can hold, as a parameter of such a command.
#[cfg(feature = "framework")]
pub use rda_macros::Args;

/// Runs `async fn main` on a multi-threaded async runtime, so a bot needs
/// no runtime crate of its own:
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
///
/// The function returns [`Result`] (or a `Result` whose error converts
/// into [`Error`]), or nothing. An `Err` is written to standard error and
/// to the log, and sets the process exit code from the error's
/// [`culprit`](Error::culprit) and [`retry_class`](Error::retry_class),
/// so a supervisor can tell a wrong setup from a passing outage:
///
/// | Exit code | When |
/// |---|---|
/// | 0 | `main` returned `Ok` (a normal shutdown, after Ctrl-C, SIGTERM or on Windows Ctrl-Break, a closed console or a system shutdown) |
/// | 78 (`EX_CONFIG`) | the configuration is at fault: a missing or invalid token, an invalid `RDA_DEV_GUILD` or other setting, a privileged intent the application may not use, an invalid shard setup, a setup the client builder refuses |
/// | 75 (`EX_TEMPFAIL`) | trying again later may work: the daily session start limit is used up, the store is unreachable, Discord rate-limits the bot |
/// | 70 (`EX_SOFTWARE`) | any other error |
///
/// Logging is not set up: call
#[cfg_attr(feature = "telemetry", doc = "[`telemetry::init`]")]
#[cfg_attr(not(feature = "telemetry"), doc = "`rda::telemetry::init()`")]
/// (feature `telemetry`) first in `main`, or install a `tracing`
/// subscriber of your own.
///
/// The function runs on a thread with a stack of 8 MiB, and the runtime's
/// worker threads, which run the handlers, have 4 MiB. The main thread of a
/// Windows process has only 1 MiB, which deeply nested futures that hold
/// large responses can use up in a debug build.
///
/// The macro takes no arguments, and the function no parameters. Without
/// it, the same `main` is written as (start a thread with a larger stack in
/// it if yours needs one, see [`std::thread::Builder::stack_size`]):
///
/// ```ignore
/// fn main() -> std::process::ExitCode {
///     let runtime = tokio::runtime::Builder::new_multi_thread()
///         .enable_all()
///         .thread_stack_size(4 * 1024 * 1024)
///         .build()
///         .expect("the runtime starts");
///     let bot = async { Client::builder(Token::from_env()?).run().await };
///     let result: rda::Result = runtime.block_on(bot);
///     match result {
///         Ok(()) => std::process::ExitCode::SUCCESS,
///         Err(error) => {
///             eprintln!("Error: {error}");
///             std::process::ExitCode::from(70) // or 75, 78 as above
///         }
///     }
/// }
/// ```
///
/// It goes on an `async fn`:
///
/// ```compile_fail
/// #[rda::main]
/// fn main() {}
/// ```
///
/// and the function returns `()` or a `Result` of `()`:
///
/// ```compile_fail
/// #[rda::main]
/// async fn main() -> u32 {
///     7
/// }
/// ```
#[cfg(all(feature = "framework", not(target_arch = "wasm32")))]
pub use rda_macros::main;

/// Runs an `async fn` as a test on a single-threaded runtime whose clock
/// starts paused, like `#[tokio::test(start_paused = true)]`.
///
/// With the clock paused, timers fire as soon as every task is idle:
/// cooldowns, timeouts and collectors that would take minutes finish at
/// once, and the outcome does not depend on how fast the machine is.
/// [`TestBot`](https://docs.rs/rda-test) and `MockDiscord` work on it
/// unchanged. The test may return `()` or a `Result`.
///
/// It needs the `test-util` feature of `rda`, which `rda-test` turns on;
/// without it the macro fails to compile with a message naming the
/// feature. Never enable `test-util` in a production build.
///
/// ```ignore
/// #[rda::test]
/// async fn ping_answers() {
///     let bot = rda_test::bot::TestBot::new(|router| router.register(ping));
///     let out = bot.slash("ping").send().await;
///     assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
/// }
/// ```
pub use rda_macros::test;

/// The runtime of `#[rda::test]`.
#[cfg(feature = "test-util")]
#[doc(hidden)]
#[macro_export]
macro_rules! __test_runtime {
    () => {
        $crate::__private::tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("the test runtime starts")
    };
}

/// The runtime of `#[rda::test]`, without the feature it needs.
#[cfg(not(feature = "test-util"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __test_runtime {
    () => {
        ::core::compile_error!(
            "#[rda::test] needs the `test-util` feature of rda; add `rda-test` as a dev-dependency or enable `rda/test-util` for tests"
        )
    };
}

/// Items the macros' generated code refers to. Not a public API.
#[doc(hidden)]
#[cfg(feature = "framework")]
pub mod __private {
    pub use crate::interaction::worker::Onward;
    // Runs a `Router` without a client: for `rda-test` and RDA's own tests.
    #[cfg(feature = "test-util")]
    pub use crate::interaction::router::ErrorWatch;
    pub use crate::interaction::worker::{
        InteractionHandler, InteractionWorker, WorkerConfig, WorkerStats,
    };
    pub use rda_base::rt::BoxFuture;

    #[cfg(any(feature = "test-util", not(target_arch = "wasm32")))]
    pub use tokio;

    #[cfg(not(target_arch = "wasm32"))]
    pub use crate::main_entry::{MainOutput, run_main, run_main_fn};

    pub use crate::context::ContextParam;
    pub use crate::error::bail::{UserError, UserErrorFromMessage, UserErrorFromText};

    pub use crate::interaction::command::{Defer, RequiredPermissions, ResponseSettings};
    pub use crate::interaction::concurrency::Concurrency;
    pub use crate::interaction::cooldown::Cooldown;
    pub use rda_base::time::{days, hours, mins, ms, secs};
    pub use rda_http::builders::component::SelectOption;
    pub use rda_model::application::ApplicationIntegrationType;
    pub use rda_model::channel::ChannelType;
    pub use rda_model::command::{ChoiceValue, CommandOption, CommandSpec, OptionKind};
    pub use rda_model::interaction::InteractionContextType;
    pub use rda_model::permissions::Permissions;
    pub use rda_model::raw::RawValue;
    pub use rda_model::utils::args::{ArgErrorKind, Args as PrefixText, FromArg};

    #[cfg(feature = "flows")]
    pub use crate::flow::{Flow, FlowBuilder, FlowDef, IntoFlow};
    pub use crate::interaction::IncomingInteraction;
    pub use crate::interaction::autocomplete::{
        AutocompleteCtx, IntoSuggestions, Suggestion, suggest,
    };
    pub use crate::interaction::checks::{any_role, requires_role};
    pub use crate::interaction::command::param::Param;
    pub use crate::interaction::command::{
        Args, Command, Focused, OptionError, Options, SlashOption,
    };
    pub use crate::interaction::component::{Component, ComponentCtx, ComponentId, IdSegment};
    pub use crate::interaction::ctx::sealed::EntryImpl;
    pub use crate::interaction::ctx::{Ctx, Entry, Extract, HybridExtract};
    pub use crate::interaction::modal::{Modal, ModalField, ModalHandler, StringChoice};
    pub use crate::interaction::needs::StateNeeds;
    #[cfg(feature = "gateway")]
    pub use crate::interaction::persistent::PersistentView;
    pub use crate::interaction::prefix::choices::{
        check_choice, known_choice, prefix_choice, prefix_optional_choice,
    };
    pub use crate::interaction::prefix::param::{
        PrefixGreedy, PrefixGroup, PrefixParam, PrefixRest, check_bounds, prefix_args,
        prefix_finish, prefix_flag_value, prefix_flags, prefix_only_option, prefix_required_flag,
        prefix_text,
    };
    pub use crate::interaction::prefix::{
        PrefixArg, PrefixArgKind, PrefixSpec, prefix_started, prefix_subcommand_at,
    };
    pub use crate::interaction::resolved::sealed::FileTypesImpl;
    pub use crate::interaction::scope::Scope;
    pub use crate::interaction::view::{View, ViewAction, ViewTimeout};
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    ))]
    pub use crate::jobs::{Backoff, Job, JobCtx, JobHandler, JobOptions, JobPriority, Misfire};
    pub use crate::middleware::{
        command as command_middleware, component as component_middleware, modal as modal_middleware,
    };
    #[cfg(feature = "gateway")]
    pub use crate::tasks::{Overlap, TaskCtx, TaskHandler, TaskMisfire, TaskOptions, TaskScope};

    /// The value of the choice that a user typed as `text`: of `choices`
    /// (name and value), the one with this value, or else with this name,
    /// in any case.
    pub fn typed_choice<'a>(text: &str, choices: &[(&str, &'a str)]) -> Option<&'a str> {
        let text = text.trim().to_lowercase();
        let by_value = choices
            .iter()
            .find(|(_, value)| value.to_lowercase() == text);
        // `2` for the number that is written `2.0`.
        let by_number = || {
            let typed: f64 = text.parse().ok()?;
            choices.iter().find(|(_, value)| value.parse() == Ok(typed))
        };
        let by_name = || choices.iter().find(|(name, _)| name.to_lowercase() == text);
        by_value
            .or_else(by_number)
            .or_else(by_name)
            .map(|(_, value)| *value)
    }

    /// The [`TypeId`](std::any::TypeId) of `value`'s type: of a method
    /// item, for the action table `#[view]` generates.
    pub fn type_id_of<T: 'static>(value: &T) -> std::any::TypeId {
        let _ = value;
        std::any::TypeId::of::<T>()
    }

    /// The options of `#[task(cron = pattern, tz = zone)]` for task
    /// `name`.
    ///
    /// # Panics
    ///
    /// When the pattern or the zone is invalid; the task is registered at
    /// startup, so the mistake shows at once.
    #[cfg(all(feature = "cron", feature = "gateway"))]
    pub fn cron_task(pattern: &str, zone: &str, name: &str) -> TaskOptions {
        match crate::tasks::Cron::new(pattern, zone) {
            Ok(cron) => TaskOptions::cron(cron),
            Err(error) => panic!("task `{name}`: {error}"),
        }
    }

    /// Without the `cron` feature, a `#[task(cron = ..)]` fails to compile
    /// with this type in the message.
    #[cfg(all(not(feature = "cron"), feature = "gateway"))]
    #[derive(Debug)]
    pub struct EnableTheCronFeatureOfRda;

    /// See [`EnableTheCronFeatureOfRda`].
    #[cfg(all(not(feature = "cron"), feature = "gateway"))]
    pub fn cron_task(pattern: &str, zone: &str, name: &str) -> EnableTheCronFeatureOfRda {
        let _ = (pattern, zone, name);
        EnableTheCronFeatureOfRda
    }
    pub use crate::{Error, Result};
    pub use rda_http::builders::modal::{Form as ModalForm, Label, ModalInput, TextInput};
    pub use rda_model::interaction::ModalSubmitData;

    // Hooks of generated code and of rda-test. They forward to
    // crate-private functions, so the public modules do not carry them.

    /// Read by `#[group]` as `<T>::__RDA_TOP_LEVEL_SETTINGS` for each
    /// listed subcommand: `#[command]` and `#[group]` structs shadow it
    /// with an inherent constant that is `true` when they set keys only a
    /// top-level command can have; any other command gets this `false`.
    pub trait TopLevelSettings {
        /// Whether the command sets keys only a top-level command can have.
        const __RDA_TOP_LEVEL_SETTINGS: bool = false;
    }

    impl<T: ?Sized> TopLevelSettings for T {}

    /// The name of the subcommand at `depth` of a command interaction.
    ///
    /// # Errors
    ///
    /// When the interaction has no subcommand there.
    pub fn subcommand_at(interaction: &IncomingInteraction, depth: usize) -> Result<String> {
        crate::interaction::command::subcommand_at(interaction, depth)
    }

    /// The error for a subcommand the code does not know.
    pub fn unknown_subcommand(name: &str) -> Error {
        crate::interaction::command::unknown_subcommand(name)
    }

    /// Runs the subcommand `name` that a plugin added to the group
    /// `interaction` uses.
    ///
    /// # Errors
    ///
    /// The subcommand's error, or that of a subcommand nobody added.
    pub async fn call_added(interaction: IncomingInteraction, depth: usize, name: &str) -> Result {
        match crate::interaction::extend::of_interaction(&interaction, depth, name) {
            Some(command) => command.call_at(interaction, depth + 1).await,
            None => Err(unknown_subcommand(name)),
        }
    }

    /// Answers an autocomplete request for the subcommand `name` that a
    /// plugin added to the group `interaction` uses.
    ///
    /// # Errors
    ///
    /// As for [`call_added`].
    pub async fn autocomplete_added(
        interaction: IncomingInteraction,
        depth: usize,
        name: &str,
    ) -> Result {
        match crate::interaction::extend::of_interaction(&interaction, depth, name) {
            Some(command) => command.autocomplete_at(interaction, depth + 1).await,
            None => Err(unknown_subcommand(name)),
        }
    }

    /// Runs the subcommand `name` that a plugin added to the group the
    /// message of `ctx` uses.
    ///
    /// # Errors
    ///
    /// As for [`call_added`].
    pub async fn call_prefix_added(ctx: Ctx, depth: usize, name: &str) -> Result {
        match crate::interaction::extend::of_message(&ctx, depth, name) {
            Some(command) => command.call_prefix_at(ctx, depth + 1).await,
            None => Err(unknown_subcommand(name)),
        }
    }

    /// Whether the checks run on an autocomplete request for the subcommand
    /// `name` that a plugin added to the group `interaction` uses.
    pub fn autocomplete_checks_added(
        interaction: &IncomingInteraction,
        depth: usize,
        name: &str,
    ) -> bool {
        crate::interaction::extend::of_interaction(interaction, depth, name)
            .is_none_or(|command| command.autocomplete_checks_at(interaction, depth + 1))
    }

    /// Splits a component's custom ID into its segments around `literals`.
    ///
    /// # Errors
    ///
    /// When the custom ID does not match the literals.
    pub fn split_custom_id<'a>(custom_id: &'a str, literals: &[&str]) -> Result<Vec<&'a str>> {
        crate::interaction::component::split_custom_id(custom_id, literals)
    }

    /// Reads segment `name` of a custom ID.
    ///
    /// # Errors
    ///
    /// When the segment does not parse.
    pub fn parse_segment<T: IdSegment>(text: &str, name: &str) -> Result<T> {
        crate::interaction::component::parse_segment(text, name)
    }

    /// The interaction `ctx` answers.
    ///
    /// # Errors
    ///
    /// For a prefix command.
    pub fn require_interaction(ctx: &Ctx) -> Result<&IncomingInteraction> {
        crate::interaction::ctx::require_interaction(ctx)
    }

    /// The interaction `ctx` answers, taken out of it.
    ///
    /// # Errors
    ///
    /// For a prefix command.
    pub fn take_interaction(ctx: Ctx) -> Result<IncomingInteraction> {
        crate::interaction::ctx::take_interaction(ctx)
    }

    /// The value of a modal field that is not a text.
    ///
    /// # Errors
    ///
    /// When a required field is missing or the value cannot be read.
    pub fn modal_field<T: crate::interaction::modal::ModalField>(
        submission: &IncomingInteraction,
        custom_id: &str,
    ) -> Result<T> {
        crate::interaction::modal::field(submission, custom_id)
    }

    /// The value of a modal field that is not a text; errors about what the
    /// user entered name it `label`.
    ///
    /// # Errors
    ///
    /// When a required field is missing or the value cannot be read.
    pub fn labelled_field<T: crate::interaction::modal::ModalField>(
        submission: &IncomingInteraction,
        custom_id: &str,
        label: &str,
    ) -> Result<T> {
        crate::interaction::modal::labelled_field(submission, custom_id, label)
    }

    /// See `rda::interaction::modal::within`.
    ///
    /// # Errors
    ///
    /// A user error when `value` is out of bounds.
    pub fn field_within<T: crate::interaction::modal::Bounded>(
        value: T,
        label: &str,
        min: Option<T::Bound>,
        max: Option<T::Bound>,
    ) -> Result<T> {
        crate::interaction::modal::within(value, label, min, max)
    }

    /// See `rda::interaction::modal::with_placeholder`.
    pub fn with_placeholder(input: ModalInput, text: &'static str) -> ModalInput {
        crate::interaction::modal::with_placeholder(input, text)
    }

    /// See `rda::interaction::modal::with_channel_types`.
    pub fn with_channel_types(input: ModalInput, types: &[ChannelType]) -> ModalInput {
        crate::interaction::modal::with_channel_types(input, types)
    }

    /// See `rda::interaction::modal::with_file_types`.
    pub fn with_file_types(input: ModalInput, types: &[&'static str]) -> ModalInput {
        crate::interaction::modal::with_file_types(input, types)
    }

    /// See `rda::interaction::modal::with_count`.
    pub fn with_count(input: ModalInput, min: Option<u8>, max: Option<u8>) -> ModalInput {
        crate::interaction::modal::with_count(input, min, max)
    }

    /// See `rda::interaction::modal::choice_input`.
    pub fn choice_input(
        custom_id: &str,
        options: &[(&'static str, &'static str)],
        current: Option<&str>,
    ) -> ModalInput {
        crate::interaction::modal::choice_input(custom_id, options, current)
    }

    /// See `rda::interaction::modal::chosen`.
    pub fn chosen<'a>(submission: &'a ModalSubmitData, custom_id: &str) -> Option<&'a str> {
        crate::interaction::modal::chosen(submission, custom_id)
    }

    /// The text of a required modal field.
    ///
    /// # Errors
    ///
    /// When the field is missing.
    pub fn required_text(submission: &IncomingInteraction, custom_id: &str) -> Result<String> {
        crate::interaction::modal::required_text(submission, custom_id)
    }

    /// The text of an optional modal field.
    pub fn optional_text(submission: &IncomingInteraction, custom_id: &str) -> Option<String> {
        crate::interaction::modal::optional_text(submission, custom_id)
    }

    /// Answers an autocomplete request with no suggestions after `error`.
    ///
    /// # Errors
    ///
    /// When the answer cannot be sent.
    pub async fn withhold_suggestions(
        interaction: &IncomingInteraction,
        error: Error,
    ) -> core::result::Result<(), crate::interaction::ResponseError> {
        crate::interaction::autocomplete::withhold_suggestions(interaction, error).await
    }

    /// Records a use against the cooldowns command `id` declared.
    ///
    /// # Errors
    ///
    /// A user error while one of them runs.
    pub async fn command_cooldowns(
        ctx: &Ctx,
        id: core::any::TypeId,
        type_name: &'static str,
        make: impl FnOnce() -> Vec<Cooldown>,
    ) -> Result {
        ctx.command_cooldowns(id, type_name, make).await
    }

    /// Takes a slot of the concurrency limit command `id` declared.
    ///
    /// # Errors
    ///
    /// A user error when the limit is reached.
    pub async fn command_concurrency(
        ctx: &Ctx,
        id: core::any::TypeId,
        make: impl FnOnce() -> Concurrency,
    ) -> Result<crate::interaction::concurrency::ConcurrencyPermit> {
        ctx.command_concurrency(id, make).await
    }

    /// The error for a job payload saved in an unknown version.
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    ))]
    pub fn unsupported_version(name: &str, version: u32) -> Error {
        crate::jobs::unsupported_version(name, version)
    }

    /// Runs `client` with `http` and `tracker` until `signal`, without the
    /// parse pool, for rda-test's replays.
    ///
    /// # Errors
    ///
    /// As [`Client::run_with_http`](crate::client::Client::run_with_http).
    #[cfg(feature = "gateway")]
    pub async fn serve_client(
        client: &crate::client::Client,
        http: rda_http::client::Http,
        tracker: rda_rt::tokio::TaskTracker,
        signal: impl core::future::Future<Output = ()>,
    ) -> Result {
        client.serve(http, tracker, signal).await
    }

    /// The REST client that `client` would send with, but for the connection,
    /// and its clock. For rda-test.
    #[cfg(feature = "gateway")]
    pub fn http_of(
        client: &crate::client::Client,
    ) -> (
        rda_http::client::HttpBuilder,
        std::sync::Arc<dyn rda_base::time::Clock>,
    ) {
        (client.http_checks(), std::sync::Arc::clone(client.clock()))
    }

    /// Calls `over` with the ID of each interaction once its handler has
    /// ended, or with `true` once a waiting handler has taken it. Call it
    /// before `client` runs. For rda-test.
    #[cfg(feature = "gateway")]
    pub fn watch_interactions(
        client: &crate::client::Client,
        over: impl Fn(rda_model::id::InteractionId, bool) + Send + Sync + 'static,
    ) {
        client.watch(crate::interaction::worker::Watch(std::sync::Arc::new(over)));
    }

    /// Whether the handlers of `client` are done with event `seq` of its first
    /// shard; `None` while it has not arrived. For rda-test.
    #[cfg(feature = "gateway")]
    pub fn is_event_handled(client: &crate::client::Client, seq: u64) -> Option<bool> {
        client.shard_handles().first()?.is_handled(seq)
    }

    /// Waits until the first shard of `client` has sent what it was told to
    /// send before, except what its rate limit holds back. For rda-test.
    #[cfg(feature = "gateway")]
    pub async fn gateway_commands_sent(client: &crate::client::Client) {
        let shard = client.shard_handles().first().cloned();
        if let Some(shard) = shard {
            // A shard takes its requests in order. Without a session it
            // sends nothing, so an error is as good.
            let _ = shard.commands_left().await;
        }
    }
    pub use rda_model::json::from_slice as json_from_slice;
}
#[cfg(not(any(feature = "cache", feature = "framework")))]
use rda_model as _;
