<p align="center">
  <img src="https://rda.rs/brand/poses/round/coding.svg" alt="The rda axolotl coding on a laptop" width="220">
</p>

# RDA — Rust Discord API

An easy, reliable Discord library for Rust.

**[Website](https://rda.rs)** · **[Guide](https://rda.rs/guide/)** · **[API reference](https://docs.rs/rda)** · **[Examples](https://github.com/rda-rs/rda/tree/v0.1.1/examples/examples)**

RDA aims to pair a developer experience close to discord.js with a core built
for production: correct rate limiting, careful gateway session handling,
restart-safe components and a test kit for bots.

> **Status: 0.1, before 1.0.** The API can still change between 0.x
> releases (0.1 to 0.2); every change is listed in the
> [changelog](https://rda.rs/changelog) with what to write instead. See
> [Stability and support](https://rda.rs/guide/stability.html).

## Goals

- **Easy to start.** Slash commands, buttons, modals and events with little
  boilerplate, and compile-time checks for what Discord would reject.
- **Reliable by default.** Rate limits are respected before requests are sent,
  gateway sessions are protected from reconnect storms, and interactions
  that take long are deferred before Discord gives up on them.
- **Generated from the source.** Types and endpoints are generated from
  Discord's official OpenAPI schema, so they track the API closely.
- **Testable.** Bots can be tested without a real Discord connection.
- **Modular.** Use the full framework, or only the pieces you need (REST
  client, gateway, cache, model).

Bot tokens and OAuth2 bearer tokens only: RDA does not support user-account
automation (self-bots).

## A first bot

```toml
[dependencies]
rda = "0.1"
```

```rust,no_run
use rda::prelude::*;

/// Says hello
#[command]
async fn hello(ctx: Ctx) -> Result {
    ctx.reply(format!("Hello, {}!", ctx.user_id().mention()))
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(hello)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}
```

Run it with the bot token in `RDA_TOKEN` and type `/hello` in a server the
bot is in. The doc comment becomes the command's description, commands are
synced to Discord at startup (only changes are sent), and Ctrl-C shuts the
bot down cleanly. [The guide](https://rda.rs/guide/create-app.html) starts
with creating the application and inviting the bot; `rda new` sets up a
project for you (`cargo install rda-cli`).

## What's included

- **Commands:** slash commands with typed options, choices, autocomplete,
  subcommand groups and context menus; prefix commands from the same
  function (`!roll 20`); checks, cooldowns and a built-in help.
- **Components and modals:** buttons, select menus and forms routed by
  custom ID, Views with typed actions that keep working after a restart,
  Components V2 layouts, pagination and confirmation prompts.
- **Messages and servers:** embeds, files, polls, stickers and voice
  messages; moderation helpers that check permissions and the role
  hierarchy before a request is sent; threads, webhooks, scheduled events,
  auto moderation, onboarding and more.
- **Background work:** recurring tasks (fixed rate, cron with time zones),
  retried background jobs and multi-step flows that survive restarts.
- **Voice:** music through Lavalink, or voice without Lavalink with DAVE
  end-to-end encryption.
- **Production:** a cache with per-resource policies, per-server settings,
  Redis or Postgres stores for several processes, a REST and gateway proxy,
  metrics, zero-downtime deploys and HTTP-mode bots (Cloudflare Workers).
- **Testing:** a test kit that runs bots against a fake Discord, with a
  controllable clock, recording and replay.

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

- [The guide](https://rda.rs/guide/) on rda.rs: getting started, commands, components
  and modals, events, deploying.
- [The API reference](https://docs.rs/rda) on docs.rs: every type and
  method, with examples.
- [Coming from another library](https://rda.rs/guide/coming-from.html): discord.js,
  discord.py, Serenity and Poise concepts mapped to RDA's.
- [Examples](https://github.com/rda-rs/rda/tree/v0.1.1/examples/examples): small bots, one topic each. To run one, get the
  repository of the release (`git clone --branch v0.1.1 https://github.com/rda-rs/rda`),
  set `RDA_TOKEN` and use `cargo run -p rda-examples --example hello`.
- [The `rda` tool](https://rda.rs/guide/cli.html): `rda new` creates a bot project,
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

Commonly used feature flags of the `rda` crate:

| Feature | Default | Enables |
|---|---|---|
| `gateway` | yes | The gateway client, events, prefix commands, tasks and jobs |
| `framework` | yes | Commands, components, modals and middleware (shared with HTTP-mode bots) |
| `cache` | yes | The in-memory cache |
| `compress-zlib` | yes | Gateway traffic compression (pure Rust) |
| `tls-aws-lc` | yes | TLS through aws-lc-rs (needs a C toolchain) |
| `tls-ring` | no | TLS through ring instead (use with `default-features = false`) |
| `http-mode` | no | Receive interactions on an Interactions Endpoint URL |
| `voice` | no | Voice without Lavalink, with DAVE encryption (builds libopus: CMake and a C compiler) |
| `lavalink` | no | Music through Lavalink v4 |
| `cron` | no | Cron schedules with time zones for recurring tasks |
| `flows` | no | Multi-step interactions that survive restarts |
| `redis`, `postgres` | no | Shared stores for bots that run in several processes |
| `i18n` | no | Command and reply translations from Fluent files |
| `telemetry` | no | `rda::telemetry::init()`: one-call log setup (RUST_LOG, text or JSON lines) |
| `otel-033` | no | Metrics and traces to an OpenTelemetry collector over OTLP |
| `full` | no | Every stable feature with the preferred backends |

The full list, including build requirements and the features of the
lower-level crates: [Compatibility](https://rda.rs/guide/compatibility.html).
What the semver promise covers, how Discord's deprecations reach you and
which releases receive fixes: [Stability and support](https://rda.rs/guide/stability.html).

## Security

To report a vulnerability, see [SECURITY.md](https://github.com/rda-rs/rda/blob/main/.github/SECURITY.md). Please don't use
public issues for security problems.

## Contributing

See [CONTRIBUTING.md](https://github.com/rda-rs/rda/blob/main/.github/CONTRIBUTING.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/rda-rs/rda/blob/main/LICENSE-APACHE))
- MIT license ([LICENSE-MIT](https://github.com/rda-rs/rda/blob/main/LICENSE-MIT))

at your option.

The rda axolotl mascot is licensed under CC BY 4.0. The logo and the name
"rda" are not under an open licence; see [assets/brand](https://github.com/rda-rs/rda/tree/main/assets/brand) for
how they may be used.

Parts of the generated code are derived from Discord's OpenAPI specification,
which is MIT-licensed; see [THIRD-PARTY-NOTICES.md](https://github.com/rda-rs/rda/blob/main/THIRD-PARTY-NOTICES.md).

RDA will always be available under an open source license approved by the
Open Source Initiative.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in RDA by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
See [CONTRIBUTING.md](https://github.com/rda-rs/rda/blob/main/.github/CONTRIBUTING.md) for how to contribute. The
project's governance is described in
[GOVERNANCE.md](https://github.com/rda-rs/rda/blob/main/.github/GOVERNANCE.md), the use of the RDA name in
[TRADEMARKS.md](https://github.com/rda-rs/rda/blob/main/.github/TRADEMARKS.md), and the code of conduct in
[CODE_OF_CONDUCT.md](https://github.com/rda-rs/rda/blob/main/.github/CODE_OF_CONDUCT.md).

RDA is not affiliated with or endorsed by Discord Inc.
