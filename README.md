# RDA — Rust Discord API

An easy, reliable Discord library for Rust.

RDA aims to pair a developer experience close to discord.js with a core built
for production: correct rate limiting, careful gateway session handling,
restart-safe components and a test kit for bots.

> **Status: early development.** RDA has no usable API yet. The workspace and
> crate layout are in place; features land milestone by milestone. Please don't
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
| `rda-test` | Testing toolkit for bots |
| `rda-proxy` | REST and gateway proxy for multi-process bots |
| `rda-cli` | The `rda` command-line tool |

## Requirements

Rust 1.95 or newer (edition 2024).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.

RDA is not affiliated with or endorsed by Discord Inc.
