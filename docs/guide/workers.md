# Serverless and Cloudflare Workers

A bot that only answers slash commands, buttons and modals does not need a
gateway connection: with an *Interactions Endpoint URL*, Discord sends each
interaction as a signed HTTP request. That makes serverless platforms such
as Cloudflare Workers a good fit. Your `#[command]`, `#[component]` and
`#[modal]` handlers, middleware, checks and cooldowns run there unchanged.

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
4. Register the commands with Discord. HTTP mode does not sync them at
   startup; `HttpBot::commands()` returns their definitions.

A complete example with a button is in `examples/workers` of the RDA
repository.

## The entry point

Enable the `worker-09` feature without the default features (the gateway
does not build for `wasm32`):

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
rda = { version = "0.1", default-features = false, features = ["worker-09"] }
rda-rt = { version = "0.1", features = ["crypto"] }
worker = "0.9"
```

Then hand every request to `rda::workers::handle` with a closure that
builds the bot:

```rust
use rda::http_mode::HttpBot;
use rda::prelude::*;
use rda_rt::crypto::PublicKey;
use worker::{Context, Env, Request, Response, event};

/// Checks that the bot is online
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[event(fetch)]
async fn fetch(request: Request, env: Env, context: Context) -> worker::Result<Response> {
    rda::workers::handle(request, env, context, |env| {
        let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
        Ok(HttpBot::builder(key).commands(ping))
    })
    .await
}
```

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
  Cloudflare keeps an invocation alive for about 30 seconds that way, so
  after 25 seconds (`rda::workers::BACKGROUND_LIMIT`) the handlers are
  cancelled and get a few seconds to stop. Hand longer work to a
  Cloudflare Queue or a Durable Object.
- **Time stands still while your code runs.** On Workers, `Date.now()`
  and `performance.now()` advance only across I/O, not during
  computation. `WasmClock` reports what the platform gives it, so a busy
  loop looks like it took no time. Deadlines, cooldowns and the automatic
  defer span I/O and work as usual; timers (`setTimeout`) fire.
- **Nothing is shared between requests.** `handle` builds the bot for
  every request, so on its own it refuses replays within one request
  only, and each request has its own rate limiter. Add a
  [D1 replay store](#refusing-replays-across-requests) to refuse replays
  across requests and isolates.
- **No gateway.** There is no cache, no gateway events, no collectors and
  no `Ctx::modal`: in this build those APIs do not exist, so using them is
  a compile error. Use routed components and modals instead.
- **Panics abort.** `wasm32` has no unwinding: a panicking handler ends
  the invocation, and the user sees Discord's "The application did not
  respond".
- **Secrets.** Keep the bot token in a Workers secret (and in
  `.dev.vars` for `wrangler dev`), never in `wrangler.toml` or the
  source.

## Refusing replays across requests

Discord's signature covers the timestamp and the body, so a captured
request verifies again while its timestamp is within the signature
window (15 seconds either way). A Cloudflare D1 database lets every
isolate see the interaction IDs the others received:

```toml
# wrangler.toml
[[d1_databases]]
binding = "DB"
database_name = "my-bot"
database_id = "<the ID `wrangler d1 create my-bot` printed>"
```

```rust
use rda::workers::D1ReplayStore;

rda::workers::handle(request, env, context, |env| {
    let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
    Ok(HttpBot::builder(key)
        .commands(ping)
        .replay_store(D1ReplayStore::from_env(env, "DB")?))
})
.await
```

The store creates its table (`rda_interactions`) on first use; to
create it in a migration instead, use `D1ReplayStore::SCHEMA`. Each
interaction costs one small write, and expired IDs are deleted as new
ones arrive. If D1 fails, the request is still handled (and a warning
logged), so an outage of the database does not take the bot down.

Workers KV is not offered for this: it is eventually consistent and has
no atomic insert, so two locations could both accept the same replay.
On a server, any `Store` works the same way
(`.replay_store(store.clone())`); see
[HTTP interactions](http-interactions.md#several-replicas).

## Cron Triggers

A Worker runs on a schedule through Cron Triggers instead of the
gateway client's tasks and job workers. List the schedules in
`wrangler.toml` and route them to handlers with `CronTriggers`:

```toml
[triggers]
crons = ["0 * * * *", "30 4 * * *"]
```

```rust
use rda::http_mode::{CronTriggers, ScheduledCtx};
use worker::{Env, ScheduleContext, ScheduledEvent, event};

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _: ScheduleContext) {
    rda::workers::scheduled(event, env, |_env| {
        Ok(CronTriggers::new()
            .on("0 * * * *", |ctx: ScheduledCtx| async move {
                // Post the hourly summary with ctx.http().
                Ok(())
            })
            .on("30 4 * * *", |ctx: ScheduledCtx| async move {
                // Daily clean-up, for the day before ctx.scheduled_at().
                Ok(())
            }))
    })
    .await;
}
```

Each handler gets a REST client built from the `DISCORD_TOKEN` secret,
the expression that fired and the time the run was due. Several handlers
for one expression run in order; a failing handler, a schedule without a
handler and setup errors are logged, because a Worker's `scheduled`
handler cannot report errors. `triggers.crons()` lists the expressions,
to compare with `wrangler.toml` in a test.

## What builds for wasm32

| Piece | Crate and feature | What it does |
|---|---|---|
| Commands, components, modals, middleware | `rda`, `default-features = false, features = ["http-mode"]` | The whole command framework and `HttpBot::into_handler`, without tokio: locks, timers and tasks come from the JavaScript event loop. |
| Workers adapter | `rda`, feature `worker-09` | `rda::workers::{handle, serve, scheduled, D1ReplayStore}` on the `worker` 0.9 crate. |
| Request verification | `rda-rt`, feature `crypto` | `RequestVerifier` checks Discord's Ed25519 signature and the timestamp window with pure-Rust crates (strict verification), with the same results as on native targets. |
| REST client | `rda-http`, feature `fetch` | `Http` with `FetchTransport`, which sends requests through the runtime's global `fetch`. |
| Clock and tasks | `rda-rt` (always on `wasm32`) | `WasmClock`, `WasmRuntime`, and `TaskTracker` with a cancellation tree. |
| Data model | `rda-model` | Every payload type, IDs, permissions, limits. |

The built-in server (`HttpBot::serve`) needs sockets and exists on native
targets only. Other serverless platforms that run WebAssembly with a
global `fetch` can call `HttpBot::into_handler` and
`InteractionHandler::handle` from their own request handler.

## Not available yet

- durable jobs (`rda::jobs`) on Workers, driven by Durable Object alarms:
  jobs need the gateway client today; use Cron Triggers, Cloudflare Queues
  or Durable Objects directly;
- a rate limiter shared between isolates through a Durable Object;
- `rda commands sync` for Worker projects, which cannot be run as a
  native program to export their commands.
