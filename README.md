# RDA — Rust Discord API

An easy, reliable Discord library for Rust.

RDA aims to pair a developer experience close to discord.js with a core built
for production: correct rate limiting, careful gateway session handling,
restart-safe components and a test kit for bots.

> **Status: early development.** RDA has not been released yet and its API
> is still changing. Features land milestone by milestone. Please don't
> depend on it yet.

## Goals

- **Easy to start.** Slash commands, buttons, modals and events with little
  boilerplate, and compile-time checks for what Discord would reject.
- **Reliable by default.** Rate limits are respected before requests are sent,
  gateway sessions are protected from reconnect storms, and interactions are
  always acknowledged in time.
- **Generated from the source.** Types and endpoints are generated from
  Discord's official OpenAPI schema, so they track the API closely.
- **Testable.** Bots can be tested without a real Discord connection.
- **Modular.** Use the full framework, or only the pieces you need (REST
  client, gateway, cache, model).

Bot tokens and OAuth2 bearer tokens only: RDA does not support user-account
automation (self-bots).

## Crates

| Crate | Purpose |
|---|---|
| `rda` | Main crate: client, commands, components, events |
| `rda-model` | Discord data model, generated from the OpenAPI schema |
| `rda-http` | REST client with rate limiting |
| `rda-gateway` | Gateway client: shards, sessions, event pipeline |
| `rda-cache` | In-memory cache with per-resource policies |
| `rda-store` | Storage traits with an in-memory backend |
| `rda-macros` | Procedural macros (used through `rda`) |
| `rda-base` | Runtime-free core traits: clock, runtime, metrics |
| `rda-rt` | Runtime implementations (tokio, wasm), TLS, crypto |
| `rda-voice` | Voice: transport, encryption, DAVE, playback |
| `rda-lavalink` | Lavalink v4 client |
| `rda-redis` | Redis backends and event broker |
| `rda-postgres` | Postgres backends |
| `rda-nats` | NATS JetStream event broker |
| `rda-kafka` | Apache Kafka event broker |
| `rda-test` | Testing toolkit for bots |
| `rda-proxy` | REST and gateway proxy for multi-process bots |
| `rda-cli` | The `rda` command-line tool |

## Documentation

- [The guide](docs/guide/README.md): getting started, commands, components
  and modals, events, deploying.
- [Coming from another library](docs/guide/coming-from.md): discord.js,
  discord.py, Serenity and Poise concepts mapped to RDA's.
- [Examples](examples/examples): small bots, one topic each. Run one with
  `RDA_TOKEN=... cargo run -p rda-examples --example hello`.
- [The `rda` tool](docs/guide/cli.md): `rda new` creates a bot project,
  `rda dev` rebuilds and restarts the bot on every change (resuming its
  gateway sessions), `rda commands diff|sync` previews and applies
  command changes, and `rda invite --from-commands` prints a
  least-privilege invite link.

## Compatibility

| | |
|---|---|
| Rust | 1.95 or newer (MSRV), edition 2024 |
| Platforms | Linux, macOS, Windows; `wasm32-unknown-unknown` for HTTP-mode bots (Cloudflare Workers) and the low-level crates |
| Discord API | v10 (REST and gateway) |
| Runtime | Tokio |

Feature flags of the `rda` crate:

| Feature | Default | Enables |
|---|---|---|
| `gateway` | yes | The gateway client, events, commands, components and modals |
| `cache` | yes | The in-memory cache |
| `compress-zlib` | yes | Gateway traffic compression (pure Rust) |
| `compress-zstd` | no | zstd gateway compression (compiles C) |
| `i18n` | no | Command and reply translations from Fluent files |
| `telemetry` | no | `rda::telemetry::init()`: one-call log setup (RUST_LOG, text or JSON lines) |
| `test-util` | no | Test helpers (never in production builds) |

Details, including build requirements and the features of the lower-level
crates: [docs/guide/compatibility.md](docs/guide/compatibility.md). What the
semver promise covers, how Discord's deprecations reach you and which
releases receive fixes: [docs/guide/stability.md](docs/guide/stability.md).

## Security

To report a vulnerability, see [SECURITY.md](.github/SECURITY.md). Please don't use
public issues for security problems.

## Contributing

See [CONTRIBUTING.md](.github/CONTRIBUTING.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Parts of the generated code are derived from Discord's OpenAPI specification,
which is MIT-licensed; see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

RDA will always be available under an open source license approved by the
Open Source Initiative.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in RDA by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
See [CONTRIBUTING.md](.github/CONTRIBUTING.md) for how to contribute. The
project's governance is described in
[GOVERNANCE.md](.github/GOVERNANCE.md), the use of the RDA name in
[TRADEMARKS.md](.github/TRADEMARKS.md), and the code of conduct in
[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md).

RDA is not affiliated with or endorsed by Discord Inc.
