# Compatibility

What RDA supports, and what it needs, for the release chosen in the
version menu at the top of the page.

## Rust

| | |
|---|---|
| Minimum Rust version (MSRV) | **1.95** |
| Edition | 2024 |
| Async runtime | Tokio (multi-threaded runtime recommended) |

The minimum version is checked in CI, and raising it is noted in the
changelog.

## Platforms

| Platform | Status |
|---|---|
| Linux | Supported, tested in CI |
| Windows | Supported, tested in CI |
| macOS | Supported, but not covered by the regular CI runs: a separate weekly job tests it when a runner is free |
| `wasm32-unknown-unknown` | `rda` with `default-features = false` and `http-mode` (commands, components, modals, middleware, `HttpBot::into_handler`) or `worker-09` (Cloudflare Workers), without tokio; the low-level crates `rda-base`, `rda-rt`, `rda-model`, `rda-cache`, `rda-store` and `rda-http` (feature `fetch`). The gateway client is native-only. See [Serverless and Cloudflare Workers](workers.md). |

Building needs a C toolchain for the default TLS backend (aws-lc-rs): `cc`
or `clang` on Linux and macOS, the Visual Studio build tools on Windows.
The `tls-ring` feature uses ring instead, which builds faster and needs
only a basic C compiler for its small C and assembly parts; turn off the
default features to leave aws-lc-rs out (see [the feature
table](#feature-flags-of-rda)). A native build needs one of the two. If
both are enabled, aws-lc-rs is used: every connection names its crypto
provider, so RDA never depends on rustls's process-wide default (which is
ambiguous with both). Certificates are checked with the operating
system's verifier.

## Discord

| | |
|---|---|
| REST API | v10 |
| Gateway | v10, JSON encoding |
| Tokens | Bot tokens. User-account automation (self-bots) is not supported. |

Types and endpoints are generated from Discord's official OpenAPI schema.
Fields Discord adds later do not break parsing.

## Feature flags of `rda`

| Feature | Default | What it enables |
|---|---|---|
| `gateway` | yes | The gateway `Client`, event handlers, prefix commands, tasks and jobs, and persistent Views (`rda::interaction::persistent`, whose buttons keep working after a restart; see [Views that survive a restart](persistent-views.md)) (native targets). Implies `framework`. |
| `framework` | yes | Commands, components, modals, middleware and the prelude: the part gateway bots and HTTP-mode bots share. |
| `cache` | yes | The in-memory cache (`rda::cache`, `Arc<Cache>` parameters, old values on update events). |
| `memstats` | no | Estimated cache memory per resource: `cache.stats().bytes_by_resource()` and the `rda_cache_bytes_estimate` metric. Implies `cache`. |
| `tls-aws-lc` | yes | TLS (REST, gateway, voice, Lavalink, Redis, Postgres, NATS) and signature checks through aws-lc-rs; needs a C toolchain. Takes precedence over `tls-ring` when both are on. Native builds need it or `tls-ring`. |
| `tls-ring` | no | The same through ring: faster to build and fewer requirements, but no post-quantum key exchange. Use with `default-features = false` to leave aws-lc-rs out. With both backends on, a `rediss://` store needs a crypto provider installed at the start of `main`, because the Redis client takes rustls's process-wide one. |
| `compress-zlib` | yes | zlib-stream compression of gateway traffic (pure Rust). |
| `compress-zstd` | no | zstd-stream compression of gateway traffic; compiles the C zstd library. |
| `i18n` | no | Translations from Fluent files: command names, descriptions and choices for every Discord locale, and `Ctx::t` for replies in the user's language. |
| `telemetry` | no | `rda::telemetry::init()` and `init_with(Telemetry::json())`: installs a log subscriber writing text or JSON lines to standard error, filtered by `RUST_LOG`. |
| `metrics-025` | no | `rda::metrics::MetricsFacade`: RDA's metrics through the `metrics` 0.25 facade, to whichever recorder the program installed; pass it to `ClientBuilder::metrics_sink`. |
| `otel-033` | no | OpenTelemetry 0.33: `Telemetry::otlp` exports metrics, spans and logs to a collector over OTLP/HTTP (native targets), and `rda::metrics::OtelMeterSink` records the metrics into a `Meter` of your own. Implies `telemetry`. See [Traces and OpenTelemetry](tracing.md). |
| `http-mode` | no | `rda::http_mode::HttpBot`: receive interactions on an Interactions Endpoint URL with the same commands, components and modals. Implies `framework`, not `gateway`: an HTTP-only bot builds without the gateway stack; enable both for a bot that runs either way. |
| `worker-09` | no | `rda::workers`: answer interactions from a Cloudflare Worker's `fetch` handler, on the `worker` 0.9 crate (`wasm32` only; adds nothing elsewhere). Implies `http-mode`. See [Serverless and Cloudflare Workers](workers.md). |
| `webhook-events` | no | `rda::webhook_events`: receive webhook events (app authorizations, entitlements and more) over HTTP (native targets). |
| `oauth` | no | `rda::oauth`: users sign in with Discord, and their tokens are kept encrypted in the store and refreshed (native targets). See [OAuth2](oauth2.md). |
| `flows` | no | `rda::flow`: one `async fn` that spans several interactions and is resumed after a restart by replaying its recorded steps. Implies `gateway`. See [Flows](flows.md). |
| `config-file` | no | `Config::load` also reads `rda.toml`, with typed sections of your own that are read again on a reload. Implies `gateway`. See [Configuration](configuration.md). |
| `persist` | no | `rda::persist`: zero-downtime deploys that save the gateway sessions on shutdown and resume them at the next start. Implies `gateway`. See [Zero-downtime deploys](updating.md#zero-downtime-deploys). |
| `lavalink` | no | `rda::lavalink` and `ClientBuilder::lavalink`: play music through Lavalink v4 servers (implies `gateway`). See [Music with Lavalink](music.md). |
| `voice` | no | `rda::voice::Voice` and `ClientBuilder::voice`: join voice channels and play audio without Lavalink, with DAVE end-to-end encryption. Builds libopus from source: needs CMake and a C compiler. Implies `gateway`. See [Voice without Lavalink](voice.md). |
| `voice-receive` | no | Receiving and recording other members' audio, with their consent (`rda::voice::receive`). Implies `voice`. |
| `cron` | no | Cron schedules with IANA time zones for recurring tasks (`rda::tasks::Cron`, `#[task(cron = .., tz = ..)]`). Implies `gateway`. See [Recurring tasks](tasks.md). |
| `local-store` | no | `Store::local`: the bot's store in one file on disk, for a bot that runs in one process. Not available on `wasm32`. See [Choosing a store](stores.md). |
| `redis-cluster` | no | `redis` on a Redis Cluster: `redis+cluster://host:port,host:port` URLs and `RedisStore::cluster`. |
| `redis` | no | `Store::redis` and `rda::redis`: Redis as the bot's store (state, leases, queues and identify pacing shared by several processes; `rediss://` URLs use TLS), and the Redis cache projection for `rda::resolve`. |
| `postgres` | no | `Store::postgres` and `rda::postgres`: PostgreSQL as the bot's store (state, leases and queues shared by several processes; `sslmode=require` URLs use TLS). |
| `tokio-postgres-07` | no | Adds a job inside a `tokio_postgres` 0.7 transaction of your own in one call (`TransactionalJob::execute`). Implies `postgres`. See [Jobs in your own Postgres transaction](jobs-postgres.md). |
| `sqlx-09` | no | IDs, `Permissions` and `Timestamp` in the queries of sqlx 0.9, for tables of your own: `.bind(ctx.user_id())`. See [Use a database](database.md). |
| `record` | no | `rda::record` and `ClientBuilder::record`: write a redacted recording of the bot's gateway dispatches and REST calls, for replay with the `replay` feature of `rda-test`. See [Recording, replay and dry runs](debugging.md). |
| `redis-broker`, `nats`, `kafka` | no | `rda::broker`, `ClientBuilder::source`: workers of a split deployment, fed by the Redis, NATS JetStream or Kafka broker of `rda-proxy gateway`. See [The gateway proxy](gateway-proxy.md). |
| `kafka-tls` | no | TLS connections to Kafka (`rda::kafka::KafkaLogBuilder::tls`). Compiles `ring` as well. |
| `unstable-event-source` | no | `Broker::custom`, `Broker::log`: workers on an event source or log of your own (the gateway's event source API). Unstable: may change in a minor release. |
| `anyhow` | no | Interop with `anyhow` 1.x: `rda::Error::downcast_ref` sees through an `anyhow::Error` to the error it was made from, and `From<rda::Error> for anyhow::Error` lets helpers returning `anyhow::Result` use `?` on RDA's results, keeping user errors user errors. An `anyhow::Error` converts into `rda::Error` with `?` without this feature. |
| `full` | no | Every stable feature above with the preferred backends: everything except `tls-ring`, `compress-zstd`, `sqlx-09`, `worker-09` (wasm32 only), the `unstable-*` features and `test-util`. Needs a C toolchain and CMake. |
| `test-util` | no | Test helpers such as a controllable clock. Never enable it in production builds. |

Features are additive: enabling one never removes or changes anything
another provides. With `default-features = false`, `rda` still gives you
the data model (`rda::model`), the builders (`rda::builders`) and the
error types.

Lower-level crates have their own features, for example
`json-simd`, `json-sonic` and `retain-unknown` on `rda-model`. See each
crate's documentation.

## Versioning

RDA follows semantic versioning. Before 1.0, a minor release (0.x) may
contain breaking changes, and only the latest release gets fixes; see
[SECURITY.md](../../.github/SECURITY.md). The crates of one release are published
together and pin each other's exact versions, so always upgrade them
together (depending only on `rda` does this for you).

Features whose names start with `unstable-` (on `rda` and the lower-level
crates) are outside this promise: they may change in any release,
including a patch or minor one after 1.0, until they are stabilized under
a name without the prefix. A stable feature of `rda` never exposes an
unstable API in `rda`'s own items, even when it turns an unstable feature
of a lower-level crate on internally.

[Versions and stability](stability.md) has the full promise: what 1.0
covers and what it does not, how Discord's changes and deprecations are
handled, the MSRV policy and which releases receive fixes.

## TLS backends

A backend feature is all that encrypted connections need, in `rda` and in each
lower-level crate: `tls-aws-lc`, the default, or `tls-ring`. The one exception
is Kafka, which also needs `kafka-tls` (`tls` of `rda-kafka`): its client
compiles ring for it even next to aws-lc-rs.

The default backend (aws-lc-rs) compiles a C library, so you need a C
toolchain: `cc` or `clang` on Linux and macOS, the Visual Studio build
tools on Windows. If that is a problem, or you want faster clean builds,
use ring instead: turn off the default features and list them with
`tls-ring` in place of `tls-aws-lc`:

```toml
[dependencies]
rda = { version = "0.1", default-features = false, features = [
    "gateway", "framework", "cache", "compress-zlib", "tls-ring", "telemetry",
] }
```

ring still compiles a little C and assembly, but needs nothing beyond a
basic C compiler. It has no post-quantum key exchange; aws-lc-rs does.

## Current limits

Plan around these limits:

- **Resume across restarts needs the `persist` feature.** While the
  process runs, a dropped gateway connection is resumed without losing
  events. Across a graceful restart, only a bot with
  [zero-downtime deploys](updating.md#zero-downtime-deploys) set up resumes; a
  crash, or a bot without it, starts new sessions, and events sent while
  it was down are not replayed.
- **State is in memory.** `State<T>` values, the cache (unless restored
  by a zero-downtime deploy), cooldowns (unless
  [shared](checks.md#cooldowns)) and
  inline waits (`ctx.modal()`, `wait_for`, `collect`) are lost on a
  restart. Routed components and `#[modal]` handlers keep working because
  their data is in the custom ID; keep anything else that must last in
  your own database.
- **Several processes need Redis or Postgres.** Shards can be split
  across processes with [shard ranges](sharding.md), sharing state
  through a Redis or Postgres store and identify pacing through Redis, and REST rate limits through the
  [REST proxy](rest-proxy.md), or run the shards in
  a [gateway proxy](gateway-proxy.md)
  with workers. The cache of a process holds only the servers of its
  shards or partitions. Without a REST proxy, each process has its own
  rate limiter, so give each a share of the global limit:
  `HttpBuilder::global_limit_split(n)` for `n` processes lets each send
  `1/n` of it (with `global_limit` for a bot Discord gave a higher
  limit), and the client runs with that REST client through
  `Client::run_with_http`. The split is static: an idle process's share
  stays unused, which a REST proxy avoids.
- **A bot over HTTP has no gateway.** With `http-mode` alone there are no
  events, no cache and no waiting for a click or a message (see
  [HTTP interactions](http-interactions.md#what-is-not-available)). Replayed
  requests are refused per process, and per request on Cloudflare Workers,
  until you give the bot
  [a shared store](http-interactions.md#several-replicas) or
  [a D1 replay store](workers-limits.md#refusing-replays-across-requests).
- **Voice plays audio, it does not find it.** The `voice` feature plays
  files, links, radio stations and HLS streams with Discord's end-to-end
  encryption (see [Voice without Lavalink](voice.md#what-works-and-what-does-not)),
  but does not search sites for songs. Music bots that need that use
  [Lavalink](music.md).
