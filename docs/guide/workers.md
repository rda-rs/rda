# Serverless and Cloudflare Workers

A bot that only answers slash commands, buttons and modals does not need a
gateway connection: with an *Interactions Endpoint URL*, Discord sends each
interaction as a signed HTTP request. That makes serverless platforms such
as Cloudflare Workers a good fit. Your `#[command]`, `#[component]` and
`#[modal]` handlers, middleware and checks run there unchanged; for what
does not, see [What is different](#what-is-different-from-a-server).

## Start a project

```sh
rda new my-bot --template http-worker
```

creates a Worker crate with a `/ping` command, a `wrangler.toml`, a
`.gitignore` and a CI workflow that builds for `wasm32-unknown-unknown`.
Its README lists the deploy steps; in short:

1. Put the app's public key (Developer Portal, *General Information*) into
   `DISCORD_PUBLIC_KEY` in `wrangler.toml`. It is not a secret.
2. Add the bot token as a Worker secret, never in a file:
   `npx wrangler secret put DISCORD_TOKEN`.
3. `npx wrangler deploy`, then set the Worker's URL as the
   *Interactions Endpoint URL*. Discord checks it with a signed `PING`.
4. Put the token into `.dev.vars` (never commit it) and register the
   commands with Discord: `rda commands sync --global --apply`. Do that again
   when they change. HTTP mode does not sync them at startup.

A complete example with a button is in `examples/workers` of the RDA
repository.

## The entry point

Enable the `worker-09` feature without the default features (the gateway
does not build for `wasm32`):

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[target.'cfg(target_arch = "wasm32")'.dependencies]
rda = { version = "0.1", default-features = false, features = ["worker-09"] }
worker = "0.9"

# To register the commands from your computer, see below.
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
rda = { version = "0.1", default-features = false, features = ["http-mode", "tls-ring"] }
```

Then hand every request to `rda::workers::handle` with a closure that
builds the bot:

```rust,ignore
use rda::http_mode::HttpBot;
use rda::prelude::*;
use rda::crypto::PublicKey;
use worker::{Context, Env, Request, Response, event};

/// Checks that the bot is online
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[event(fetch)]
async fn fetch(request: Request, env: Env, context: Context) -> worker::Result<Response> {
    rda::workers::init_logs(&env);
    rda::workers::handle(request, env, context, |env| {
        let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
        Ok(HttpBot::builder(key).commands(ping))
    })
    .await
}
```

`init_logs` writes RDA's log to the console of the Worker; see
[Reading the log](#reading-the-log).

## Registering commands

`rda commands` builds the bot and runs it to learn its commands. A Worker
does not run on your computer, so the project has a small program for it,
`src/bin/commands.rs`:

```rust,ignore
fn main() -> rda::Result {
    #[cfg(not(target_arch = "wasm32"))]
    rda::http_mode::export_commands(my_bot::commands())?;
    Ok(())
}
```

`commands()` is a public function in `src/lib.rs` that both sides use, and the
Worker's entry point is compiled for `wasm32` only:

```rust,ignore
pub fn commands() -> impl rda::http_mode::IntoCommands {
    (ping, info)
}
```

A bot with [translations](translations.md) calls
`export_commands_with(my_bot::commands(), &locales)` there (feature `i18n`);
otherwise the commands are registered in one language only.

Then [`rda commands`](cli.md) works as for any bot: `diff` shows what would
change, `sync --apply` changes it, and `check` compares with
`commands.lock` in CI.

## Reading the log

RDA logs with the `tracing` crate, which shows nothing until a program says
where the lines go. `rda::workers::init_logs(&env)` sends them to the
console: you see them with `npx wrangler tail`, in `wrangler dev` and in
Workers Logs. Call it first in every entry point: `fetch`, `scheduled` and
the `new` of each Durable Object. Calling it again does nothing.

It shows warnings, errors and RDA's own messages. For more, set the plain
variable `RUST_LOG`, for example to `info` or `warn,rda=debug`. A refused
signature is only logged at the level `debug`, since anyone can send one.

If you leave `init_logs` out, only failures of the setup are written, such
as a missing token or public key. `rda::telemetry` is meant for servers; on
Workers use `init_logs`, or a `tracing` subscriber of your own.

## How a request runs

The closure gets the Worker's `Env` and returns the `HttpBotBuilder`; the
adapter builds the REST client from the `DISCORD_TOKEN` secret. If the
closure fails, the token is missing or the bot is set up wrongly, the
error is logged and the request is answered `500` without details.

Each request then runs through the same pipeline as on a server (see
[HTTP interactions and webhook events](http-interactions.md)): the
signature and its time window, `PING`, refusing replays, routing, and the
first answer as the HTTP response within Discord's three seconds. Later
answers (follow-ups, edits) go over REST through `fetch`.

To keep one bot for all requests of an isolate, build it yourself, keep
the `InteractionHandler` from `HttpBot::into_handler` (for example in a
`thread_local!`) and call `rda::workers::serve(&handler, request,
&context)`.

## What is different from a server

- **Work after the response is limited.** A handler that is still running
  after the first answer keeps going: the adapter passes a future to the
  Worker's `waitUntil` that completes when every handler has finished.
  Cloudflare keeps an invocation alive for about 30 seconds that way. RDA
  waits 25 seconds (`rda::workers::BACKGROUND_LIMIT`) and a few more, logs
  a warning, and lets the invocation end; a handler still running then
  stops at its last `await` without a word. Hand longer work to a
  [durable job](workers-jobs.md#durable-jobs) or a Cloudflare Queue.
- **Time stands still while your code runs.** On Workers, `Date.now()`
  and `performance.now()` advance only across I/O, not during
  computation. `WasmClock` reports what the platform gives it, so a busy
  loop looks like it took no time. Deadlines and the automatic defer
  span I/O and work as usual; timers (`setTimeout`) fire.
- **Nothing is shared between requests.** `handle` builds the bot for
  every request, so on its own it refuses replays within one request
  only, and each request has its own rate limiter. Add a
  [D1 replay store](workers-limits.md#refusing-replays-across-requests) to refuse replays
  across requests and isolates, and
  [shared rate limits](workers-limits.md#shared-rate-limits) to share Discord's limits.
- **Cooldowns, concurrency limits and Views do not work.** They live in the
  bot's memory, which ends with the request: a `cooldown = ...` stops
  nobody, and the first click on a [View](views.md) gets "This menu
  expired.". Count the uses of something expensive yourself (in D1 or a
  Durable Object), and use `#[component]` handlers for buttons.
- **No gateway.** There is no cache, no gateway events, no collectors and
  no `Ctx::modal`: in this build those APIs do not exist, so using them is
  a compile error. Use routed components and modals instead.
- **Panics abort.** `wasm32` has no unwinding: a panicking handler ends
  the invocation, and the user sees Discord's "The application did not
  respond".
- **Secrets.** Keep the bot token in a Workers secret (and in
  `.dev.vars` for `wrangler dev`), never in `wrangler.toml` or the
  source.

## What builds for wasm32

| Piece | Crate and feature | What it does |
|---|---|---|
| Commands, components, modals, middleware | `rda`, `default-features = false, features = ["http-mode"]` | The whole command framework and `HttpBot::into_handler`, without tokio: locks, timers and tasks come from the JavaScript event loop. |
| Workers adapter | `rda`, feature `worker-09` | `rda::workers::{handle, serve, init_logs, scheduled, D1ReplayStore, JobQueue, job_store, SharedRateLimits}` on the `worker` 0.9 crate, and `rda::jobs` with `Jobs::drain`. |
| Request verification | `rda-rt`, feature `crypto` | `RequestVerifier` checks Discord's Ed25519 signature and the timestamp window with pure-Rust crates (strict verification), with the same results as on native targets. |
| REST client | `rda-http`, feature `fetch` | `Http` with `FetchTransport`, which sends requests through the runtime's global `fetch`. |
| Clock and tasks | `rda-rt` (always on `wasm32`) | `WasmClock`, `WasmRuntime`, and `TaskTracker` with a cancellation tree. |
| Data model | `rda-model` | Every payload type, IDs, permissions, limits. |

The built-in server (`HttpBot::serve`) needs sockets and exists on native
targets only. Other serverless platforms that run WebAssembly with a
global `fetch` can call `HttpBot::into_handler` and
`InteractionHandler::handle` from their own request handler.
