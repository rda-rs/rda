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

```rust,ignore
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
  [durable job](#durable-jobs) or a Cloudflare Queue.
- **Time stands still while your code runs.** On Workers, `Date.now()`
  and `performance.now()` advance only across I/O, not during
  computation. `WasmClock` reports what the platform gives it, so a busy
  loop looks like it took no time. Deadlines, cooldowns and the automatic
  defer span I/O and work as usual; timers (`setTimeout`) fire.
- **Nothing is shared between requests.** `handle` builds the bot for
  every request, so on its own it refuses replays within one request
  only, and each request has its own rate limiter. Add a
  [D1 replay store](#refusing-replays-across-requests) to refuse replays
  across requests and isolates, and
  [shared rate limits](#shared-rate-limits) to share Discord's limits.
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

```rust,ignore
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

```rust,ignore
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

## Durable jobs

`#[job]` functions and `Jobs` work on Workers too: the jobs are saved in
a Durable Object, which wakes itself with its alarm when the next job is
due and runs it there, with the same retries, backoff and dead jobs as
in a gateway bot (see [Jobs](jobs.md)). Interaction handlers enqueue
exactly as on a server.

Bind the object and declare its class in `wrangler.toml`. The queue
lives in the object's SQLite storage, so the migration must name it in
`new_sqlite_classes`:

```toml
[durable_objects]
bindings = [{ name = "JOBS", class_name = "BotJobs" }]

[[migrations]]
tag = "v1"
new_sqlite_classes = ["BotJobs"]
```

Declare the class in your crate (a Durable Object class must be exported
by the Worker itself, with the `worker` crate's attribute) and let
`rda::workers::JobQueue` do the work:

```rust,ignore
use rda::jobs::{Job, JobCtx, Jobs};
use rda::prelude::*;
// `#[durable_object]` expands to code that names `wasm_bindgen`.
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    text: String,
}

/// Sends a reminder.
#[job(max_attempts = 5)]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    reminder.channel.send(ctx.http(), reminder.text).await?;
    Ok(())
}

/// The Worker and the object must register the same job types.
fn register(jobs: Jobs) -> Jobs {
    jobs.register(remind)
}

#[durable_object]
pub struct BotJobs(rda::workers::JobQueue);

impl DurableObject for BotJobs {
    fn new(state: worker::State, env: Env) -> Self {
        Self(rda::workers::JobQueue::new(state, env, |jobs, _env| Ok(register(jobs))))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }

    async fn alarm(&self) -> worker::Result<Response> {
        self.0.alarm().await
    }
}
```

In the Worker, make the `Jobs` from `rda::workers::job_store` and hand
it to the bot as state:

```rust,ignore
rda::workers::handle(request, env, context, |env| {
    let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
    let jobs = register(Jobs::new(rda::workers::job_store(env, "JOBS")?));
    Ok(HttpBot::builder(key).commands(remindme).state(jobs))
})
.await
```

`remindme` takes `State(jobs): State<Jobs>` and calls
`jobs.enqueue(remind, reminder).after(mins(10)).await?`, as in a gateway
bot. `Jobs::list`, `stats`, `cancel`, `dead`, `retry_dead` and the other
management calls work from the Worker as well.

How it runs:

- Every enqueue or management call is one request from the Worker to
  the object (all jobs live in one object). Adding a job moves the
  object's alarm to the earliest due job.
- The alarm runs the due jobs one after the other through `Jobs::drain`:
  at most 50 per alarm and for at most 30 seconds of the platform clock
  (`JobQueue::max_jobs` and `JobQueue::time_budget` change that); when
  more are due, the next alarm is set at once, so each batch gets a fresh
  invocation. Before it starts, the alarm is set a minute ahead, so an
  invocation that is cut off is retried; a job whose run was cut off runs
  again once its claim lapses (its timeout plus 30 seconds). Jobs run at
  least once: make them safe to repeat.
- Jobs reach Discord with a REST client built from the `DISCORD_TOKEN`
  secret (`ctx.http()`); give the object shared values with
  `JobQueue::state`.
- Each job is bounded by its `timeout`. Keep jobs short: they share the
  alarm's invocation, and Workers limit its CPU time.

Differences from a gateway bot: jobs run one at a time, so `JobCtx::pacer`
and `Worker` do not exist here; a job of a type the object does not
register is put back every minute instead of moving to the dead jobs
after a day; `Jobs::shard_affine` and `Jobs::global_limit` have no
effect; the store of `job_store` holds only jobs (its key-value and lease
parts return errors). Recurring work still belongs in
[Cron Triggers](#cron-triggers).

## Shared rate limits

Every request builds its own REST client, and a client limits only its
own requests. A bot that sends many requests from many isolates at once
can then exceed Discord's per-route buckets or its global limit (50
requests per second) together, and collect 429s. A Durable Object can
keep the limits for every isolate instead:

```toml
[durable_objects]
bindings = [
  { name = "JOBS", class_name = "BotJobs" },
  { name = "RDA_RATE_LIMITS", class_name = "BotRateLimits" },
]

[[migrations]]
tag = "v1"
new_sqlite_classes = ["BotJobs", "BotRateLimits"]
```

(Add a new migration with a new tag instead when `v1` is already
deployed.) Declare the class in your crate:

```rust,ignore
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

#[durable_object]
pub struct BotRateLimits(rda::workers::SharedRateLimits);

impl DurableObject for BotRateLimits {
    fn new(state: worker::State, env: Env) -> Self {
        Self(rda::workers::SharedRateLimits::new(state, env))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }
}
```

That is all: when the Worker has a binding named `RDA_RATE_LIMITS`
(`rda::workers::RATE_LIMITS_BINDING`), every REST client the adapter
builds (in `handle`, `scheduled` and the job queue) asks the object
before it sends an ordinary bot request and tells it what Discord
answered. The object follows the same rules as a single RDA client: it
learns each route's bucket from Discord's headers, lets one request at a
time through on a route whose bucket it does not know yet, keeps the
remaining requests of every bucket, closes a bucket or the global limit
on a 429 until its `Retry-After`, and counts the global limit in
one-second windows. A bot with a higher global limit uses
`SharedRateLimits::new(state, env).global_limit(n)`.

Interaction responses and follow-ups never wait for the object: they are
exempt from the global limit, and the three-second deadline matters more.
Webhook-token and OAuth2 requests also go directly.

Each limited request costs two small requests to the object (before and
after), and one object serves the whole bot, so it adds a little latency
to every limited request. If the object cannot be reached, a
request is sent without it and a warning logged; a request that would
wait more than 15 seconds is sent anyway, and Discord's 429 handling of
the client takes over. The object keeps the limits in memory: after the
runtime evicts it, it learns the buckets again from the next responses.
For a REST client you build yourself, pass
`rda::workers::shared_rate_limits(&env, "RDA_RATE_LIMITS")?` to
`HttpBuilder::transport`.

## What builds for wasm32

| Piece | Crate and feature | What it does |
|---|---|---|
| Commands, components, modals, middleware | `rda`, `default-features = false, features = ["http-mode"]` | The whole command framework and `HttpBot::into_handler`, without tokio: locks, timers and tasks come from the JavaScript event loop. |
| Workers adapter | `rda`, feature `worker-09` | `rda::workers::{handle, serve, scheduled, D1ReplayStore, JobQueue, job_store, SharedRateLimits}` on the `worker` 0.9 crate, and `rda::jobs` with `Jobs::drain`. |
| Request verification | `rda-rt`, feature `crypto` | `RequestVerifier` checks Discord's Ed25519 signature and the timestamp window with pure-Rust crates (strict verification), with the same results as on native targets. |
| REST client | `rda-http`, feature `fetch` | `Http` with `FetchTransport`, which sends requests through the runtime's global `fetch`. |
| Clock and tasks | `rda-rt` (always on `wasm32`) | `WasmClock`, `WasmRuntime`, and `TaskTracker` with a cancellation tree. |
| Data model | `rda-model` | Every payload type, IDs, permissions, limits. |

The built-in server (`HttpBot::serve`) needs sockets and exists on native
targets only. Other serverless platforms that run WebAssembly with a
global `fetch` can call `HttpBot::into_handler` and
`InteractionHandler::handle` from their own request handler.

## Not available yet

- `rda commands sync` for Worker projects, which cannot be run as a
  native program to export their commands.
