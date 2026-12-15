# Compatibility

What RDA supports, and what it needs. RDA has not been released yet; this
page describes the `main` branch.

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
| macOS | Supported, tested in CI |
| `wasm32-unknown-unknown` | `rda` with `default-features = false` and `http-mode` (commands, components, modals, middleware, `HttpBot::into_handler`) or `worker-09` (Cloudflare Workers), without tokio; the low-level crates `rda-base`, `rda-rt`, `rda-model`, `rda-cache`, `rda-store` and `rda-http` (feature `fetch`). The gateway client is native-only. See [Serverless and Cloudflare Workers](workers.md). |

Building needs a C toolchain for the default TLS backend (aws-lc-rs): `cc`
or `clang` on Linux and macOS, the Visual Studio build tools on Windows.
Certificates are checked with the operating system's verifier.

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
| `gateway` | yes | The gateway `Client`, event handlers, prefix commands, tasks and jobs (native targets). Implies `framework`. |
| `framework` | yes | Commands, components, modals, middleware and the prelude: the part gateway bots and HTTP-mode bots share. |
| `cache` | yes | The in-memory cache (`rda::cache`, `Arc<Cache>` parameters, old values on update events). |
| `compress-zlib` | yes | zlib-stream compression of gateway traffic (pure Rust). |
| `compress-zstd` | no | zstd-stream compression of gateway traffic; compiles the C zstd library. |
| `i18n` | no | Translations from Fluent files: command names, descriptions and choices for every Discord locale, and `Ctx::t` for replies in the user's language. |
| `telemetry` | no | `rda::telemetry::init()` and `init_with(Telemetry::json())`: installs a log subscriber writing text or JSON lines to standard error, filtered by `RUST_LOG`. |
| `http-mode` | no | `rda::http_mode::HttpBot`: receive interactions on an Interactions Endpoint URL with the same commands, components and modals. Implies `framework`, not `gateway`: an HTTP-only bot builds without the gateway stack; enable both for a bot that runs either way. |
| `worker-09` | no | `rda::workers`: answer interactions from a Cloudflare Worker's `fetch` handler, on the `worker` 0.9 crate (`wasm32` only; adds nothing elsewhere). Implies `http-mode`. See [Serverless and Cloudflare Workers](workers.md). |
| `webhook-events` | no | `rda::webhook_events`: receive webhook events (app authorizations, entitlements and more) over HTTP. |
| `lavalink` | no | `rda::lavalink` and `ClientBuilder::lavalink`: play music through Lavalink v4 servers (implies `gateway`). See [Music with Lavalink](music.md). |
| `record` | no | `rda::record` and `ClientBuilder::record`: write a redacted recording of the bot's gateway dispatches and REST calls, for replay with the `replay` feature of `rda-test`. See [Recording, replay and dry runs](debugging.md). |
| `unstable-event-source` | no | `ClientBuilder::source`: events from an external source instead of the client's own shards (workers of a split deployment). Unstable: may change in a minor release. |
| `unstable-broker`, `unstable-nats`, `unstable-kafka` | no | `rda::broker`: workers fed by the Redis, NATS JetStream or Kafka broker of `rda-proxy gateway`. Unstable like `unstable-event-source`. See [Deploying](deploying.md#several-processes-the-gateway-proxy-and-workers). |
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
crates), and the `rda-nats` and `rda-kafka` crates, are outside this
promise: they may change in any release, including a patch or minor one
after 1.0, until they are stabilized under a name without the prefix. A
stable feature never exposes an unstable API.

[Stability and support](stability.md) has the full promise: what 1.0
covers and what it does not, how Discord's changes and deprecations are
handled, the MSRV policy and which releases receive fixes.
