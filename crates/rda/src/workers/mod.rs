//! Cloudflare Workers: answer interactions from a Worker's `fetch`
//! handler (feature `worker-09`, wasm32 only).
//!
//! Set the Worker's URL as the app's *Interactions Endpoint URL* and hand
//! each request to [`handle`] with a closure that builds the bot. The
//! commands, components, modals and middleware are the same as in a
//! gateway bot or an [`HttpBot`](crate::http_mode::HttpBot) on a server:
//!
//! ```ignore
//! use rda::http_mode::HttpBot;
//! use rda::prelude::*;
//! use rda::crypto::PublicKey;
//! use worker::{Context, Env, Request, Response, event};
//!
//! /// Answers with pong
//! #[command]
//! async fn ping(ctx: Ctx) -> Result {
//!     ctx.reply("pong").await?;
//!     Ok(())
//! }
//!
//! #[event(fetch)]
//! async fn fetch(request: Request, env: Env, context: Context) -> worker::Result<Response> {
//!     rda::workers::init_logs(&env);
//!     rda::workers::handle(request, env, context, |env| {
//!         let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
//!         Ok(HttpBot::builder(key).commands(ping))
//!     })
//!     .await
//! }
//! ```
//!
//! # What happens to a request
//!
//! 1. The bot is built from the closure, and its REST client from the
//!    bot token in the Worker secret [`TOKEN_SECRET`] (set it with
//!    `wrangler secret put DISCORD_TOKEN`; never put it in
//!    `wrangler.toml`). A setup error is [logged](#logs) and answered
//!    `500`.
//! 2. The request goes through the same pipeline as on a server (see
//!    [`http_mode`](crate::http_mode)): signature and timestamp, `PING`,
//!    replay refusal, routing, and the initial response as the HTTP body,
//!    within the three seconds Discord allows.
//! 3. A handler still running after the response keeps going: the
//!    adapter passes a future to the Worker's `waitUntil` that completes
//!    when every handler has finished. Cloudflare allows about 30 seconds
//!    of such work, so the adapter stops waiting a few seconds after
//!    [`BACKGROUND_LIMIT`] and logs a warning; a handler still running then
//!    stops at its last `await` when the invocation ends. Longer work
//!    belongs in a Cloudflare Queue or a Durable Object.
//!
//! # Logs
//!
//! RDA logs through `tracing`, which writes nothing until a subscriber is
//! installed. [`init_logs`] installs one that writes to the Worker's
//! console, which `wrangler dev`, `wrangler tail` and Workers Logs show.
//! Call it first in each entry point: `fetch`, `scheduled` and the
//! constructor of each Durable Object. Without any subscriber only setup
//! errors are written to the console.
//!
//! # Replays across requests
//!
//! Every request builds the bot anew; a Worker isolate keeps nothing
//! between requests that the adapter could rely on. On its own, a bot
//! therefore refuses a replayed request only within one request, and
//! Discord's signature window is the only limit across requests. Give the
//! bot a [`D1ReplayStore`] to refuse replays across requests and
//! isolates: a Cloudflare D1 database (SQLite) records each interaction
//! ID atomically.
//!
//! ```ignore
//! rda::workers::handle(request, env, context, |env| {
//!     let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
//!     Ok(HttpBot::builder(key)
//!         .commands(ping)
//!         .replay_store(D1ReplayStore::from_env(env, "DB")?))
//! })
//! ```
//!
//! Workers KV is not offered for this: it is eventually consistent and
//! has no atomic insert, so two edge locations could both accept a
//! replay.
//!
//! # Cron Triggers
//!
//! A Worker's `scheduled` handler runs on the schedules listed under
//! `[triggers] crons` in `wrangler.toml`. [`scheduled`] routes each
//! firing to the handlers of a [`CronTriggers`] for that expression, with
//! a REST client built from the same bot token:
//!
//! ```ignore
//! #[event(scheduled)]
//! async fn scheduled(event: ScheduledEvent, env: Env, _: ScheduleContext) {
//!     rda::workers::init_logs(&env);
//!     rda::workers::scheduled(event, env, |_env| {
//!         Ok(CronTriggers::new().on("0 * * * *", |ctx: ScheduledCtx| async move {
//!             // Post the hourly summary with ctx.http().
//!             Ok(())
//!         }))
//!     })
//!     .await;
//! }
//! ```
//!
//! # Durable jobs
//!
//! [`#[job]`](crate::job) functions run in a Durable Object: a
//! [`JobQueue`] keeps the jobs in the object's SQLite storage and runs the
//! due ones from the object's alarm with [`Jobs::drain`](crate::jobs::Jobs::drain),
//! with the retries, backoff and dead set of every RDA job. The Worker
//! enqueues through [`job_store`], one request to the object per call.
//! Declare the object's class in your crate and forward to the queue:
//!
//! ```ignore
//! use rda::jobs::Jobs;
//! use worker::wasm_bindgen; // `#[durable_object]` names it
//! use worker::{DurableObject, Env, Request, Response, durable_object};
//!
//! #[durable_object]
//! pub struct BotJobs(rda::workers::JobQueue);
//!
//! impl DurableObject for BotJobs {
//!     fn new(state: worker::State, env: Env) -> Self {
//!         rda::workers::init_logs(&env);
//!         Self(rda::workers::JobQueue::new(state, env, |jobs, _env| Ok(jobs.register(remind))))
//!     }
//!
//!     async fn fetch(&self, request: Request) -> worker::Result<Response> {
//!         self.0.fetch(request).await
//!     }
//!
//!     async fn alarm(&self) -> worker::Result<Response> {
//!         self.0.alarm().await
//!     }
//! }
//!
//! // In the `fetch` handler's closure: the same job types, as state.
//! let jobs = Jobs::new(rda::workers::job_store(env, "JOBS")?).register(remind);
//! Ok(HttpBot::builder(key).commands(remindme).state(jobs))
//! ```
//!
//! Bind the class in `wrangler.toml` and declare it as a SQLite class
//! (the queue uses the object's SQLite storage; see the `worker` crate's
//! README):
//!
//! ```toml
//! [durable_objects]
//! bindings = [{ name = "JOBS", class_name = "BotJobs" }]
//!
//! [[migrations]]
//! tag = "v1"
//! new_sqlite_classes = ["BotJobs"]
//! ```
//!
//! # Shared rate limits
//!
//! Each request builds its own REST client, and each client limits only
//! its own requests, so busy isolates together can exceed Discord's
//! buckets and global limit. A [`SharedRateLimits`] Durable Object keeps
//! the limits for all of them: bind it as [`RATE_LIMITS_BINDING`] and
//! every client the adapter builds asks it before an ordinary bot request
//! and reports the response afterwards (one request to the object each).
//! Interaction responses and follow-ups, webhook-token and OAuth2 requests
//! are exempt from the global limit and go to Discord directly.
//!
//! ```toml
//! [durable_objects]
//! bindings = [{ name = "RDA_RATE_LIMITS", class_name = "BotRateLimits" }]
//!
//! [[migrations]]
//! tag = "v1" # or the next tag, when `v1` is deployed already
//! new_sqlite_classes = ["BotRateLimits"]
//! ```
//!
//! Declare the class as shown on [`SharedRateLimits`]. For a client you
//! build yourself, pass [`shared_rate_limits`] to
//! [`HttpBuilder::transport`](rda_http::client::HttpBuilder::transport).
//!
//! # Differences from a server
//!
//! - To keep a bot between the requests of one isolate, build it
//!   yourself, store the [`InteractionHandler`] and call [`serve`].
//! - Jobs run one at a time in the [job queue object](#durable-jobs), not
//!   beside the handlers, and there are no tasks; recurring work uses
//!   [Cron Triggers](#cron-triggers).
//! - The clock is the JavaScript clock, which on Workers advances only
//!   across I/O, not while code runs: durations measured around pure
//!   computation read zero. Deadlines and the automatic defer, which span
//!   I/O, are not affected.
//! - What a bot keeps in memory lasts as long as the bot, which [`handle`]
//!   builds for every request: cooldowns and concurrency limits never stop
//!   anyone there, and the clicks on an in-memory
//!   [View](crate::interaction::view) are answered with "This menu
//!   expired.". Limit expensive work with a counter of your own (D1, a
//!   Durable Object, a Workers rate limiting binding), and use
//!   `#[component]` handlers for menus.
//! - There is no gateway: no cache, no events, no collectors, no
//!   `Ctx::modal`; those APIs do not exist in this build.
//! - A panic aborts the Worker invocation (wasm32 has no unwinding); the
//!   user sees Discord's "The application did not respond".

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_http::client::Http;
use rda_model::secret::Token;
use rda_rt::wasm::WasmRuntime;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_model::id::InteractionId;
use rda_store::StoreError;
use worker::wasm_bindgen::JsValue;

use crate::context::timestamp;
use crate::durable::logs::{DEFAULT_FILTER, Filter, Lines};
use crate::error::{Error, Result};

mod jobs;
mod limits;
mod sql;

use crate::http_mode::{
    CronTriggers, HttpBotBuilder, InteractionHandler, InteractionRequest, InteractionResponse,
    ReplayStore, ScheduledCtx, d1,
};
use crate::sync::{Either, SystemClock, first};
pub use jobs::{JobQueue, job_store};
pub use limits::{RATE_LIMITS_BINDING, SharedRateLimits, shared_rate_limits};

/// The Worker secret that holds the bot token: `DISCORD_TOKEN`.
pub const TOKEN_SECRET: &str = "DISCORD_TOKEN";

/// How long handlers may keep running after the response: 25 seconds, inside
/// the roughly 30 seconds Cloudflare keeps an invocation alive through
/// `waitUntil`. The adapter stops waiting a little later, and what still
/// runs then ends with the invocation.
pub const BACKGROUND_LIMIT: Duration = Duration::from_secs(25);

/// How long the adapter still waits for handlers after [`BACKGROUND_LIMIT`].
const STOP_ALLOWANCE: Duration = Duration::from_secs(3);

/// Writes RDA's log, and everything else logged with `tracing`, to the
/// console of the Worker.
///
/// Call it first in each entry point (`fetch`, `scheduled` and the
/// constructor of each Durable Object): each may run in an isolate of its
/// own. Only the first call in an isolate does something, and none does when
/// a subscriber of your own is installed already.
///
/// The Worker's plain variable `RUST_LOG` says what is written, in the
/// common part of its usual syntax: a level (`off`, `error`, `warn`,
/// `info`, `debug` or `trace`) for everything, `target=level` for one crate
/// or module, separated by commas. The default is `warn,rda=info`:
/// warnings and errors, and RDA's own messages. A value that is not
/// understood gives a warning and the default.
///
/// Each event is one line with its level, target, spans, message and
/// fields. It has no time, which the platform adds. Errors and warnings
/// go to `console.error` and `console.warn`, so a log view can filter
/// them.
///
/// # Examples
///
/// ```ignore
/// #[event(fetch)]
/// async fn fetch(request: Request, env: Env, context: Context) -> worker::Result<Response> {
///     rda::workers::init_logs(&env);
///     rda::workers::handle(request, env, context, build).await
/// }
/// ```
pub fn init_logs(env: &worker::Env) {
    if has_subscriber() {
        return;
    }
    let directives = env
        .var("RUST_LOG")
        .map(|value| value.to_string())
        .ok()
        .filter(|value| !value.trim().is_empty());
    let (filter, unknown) = Filter::from_variable(directives.as_deref());
    // Fails only when a subscriber was installed since, which is fine.
    let _ = tracing::subscriber::set_global_default(Lines::new(filter, write_line));
    if let Some(unknown) = unknown {
        tracing::warn!(
            "`{unknown}` in the variable RUST_LOG is no level and no `target=level`; using \
             `{DEFAULT_FILTER}`"
        );
    }
}

/// Writes a log line to the console function for its level.
fn write_line(level: &tracing::Level, line: &str) {
    match *level {
        tracing::Level::ERROR => worker::console_error!("{line}"),
        tracing::Level::WARN => worker::console_warn!("{line}"),
        tracing::Level::INFO => worker::console_log!("{line}"),
        _ => worker::console_debug!("{line}"),
    }
}

/// Whether something receives what is logged.
fn has_subscriber() -> bool {
    tracing::dispatcher::get_default(|dispatch| !dispatch.is::<tracing::subscriber::NoSubscriber>())
}

/// Logs that `what` could not be set up. Written to the console even
/// without a subscriber: a missing secret is the most common mistake in a
/// new Worker, and its user sees only that the bot does not answer.
fn setup_failed(what: &str, error: &Error) {
    if has_subscriber() {
        tracing::error!(%error, "{what} could not be set up");
    } else {
        worker::console_error!("{what} could not be set up: {error}");
    }
}

/// Answers one request of a Worker's `fetch` handler with the bot that
/// `build` sets up.
///
/// `build` gets the Worker's environment, to read variables such as the
/// app's public key, and returns the bot's builder; the adapter adds the
/// REST client built from the bot token in the [`TOKEN_SECRET`] secret.
/// Work still running after the response is kept alive with the Worker's
/// `waitUntil`, for up to [`BACKGROUND_LIMIT`]. See the
/// [module docs](self).
///
/// # Errors
///
/// A [`worker::Error`] when the request body cannot be read or the
/// response cannot be built. A setup problem (the closure's error, a
/// missing or invalid token, an invalid bot) is not an error of the
/// `fetch` handler: it is logged and answered `500`, without details.
pub async fn handle<F>(
    request: worker::Request,
    env: worker::Env,
    context: worker::Context,
    build: F,
) -> worker::Result<worker::Response>
where
    F: FnOnce(&worker::Env) -> Result<HttpBotBuilder>,
{
    let handler = match start(&env, build) {
        Ok(handler) => handler,
        Err(error) => {
            setup_failed("the bot", &error);
            return worker::Response::error("the bot is not set up correctly", 500);
        }
    };
    serve(&handler, request, &context).await
}

/// Builds the bot and its REST client for one request.
fn start<F>(env: &worker::Env, build: F) -> Result<InteractionHandler>
where
    F: FnOnce(&worker::Env) -> Result<HttpBotBuilder>,
{
    let bot = build(env)?.build()?;
    let http = http_client(env, bot.clock())?;
    Ok(bot.into_handler(http))
}

/// The REST client, from the bot token in the [`TOKEN_SECRET`] secret.
fn http_client(env: &worker::Env, clock: Arc<dyn Clock>) -> Result<Http> {
    let token = env.secret(TOKEN_SECRET).map_err(|_| {
        Error::internal(format!(
            "the Worker has no secret `{TOKEN_SECRET}`; add the bot token with \
             `wrangler secret put {TOKEN_SECRET}`"
        ))
    })?;
    let token = Token::new(token.to_string()).map_err(|error| {
        Error::internal(format!(
            "the secret `{TOKEN_SECRET}` is not a bot token: {error}"
        ))
    })?;
    let (http, _limiter) = limits::with_shared_limits(Http::builder(token), env)
        .build(&WasmRuntime, clock)
        .map_err(|error| Error::from(error).context("building the HTTP client"))?;
    Ok(http)
}

/// Answers `request` with a handler you keep yourself, for example one
/// built once per isolate; [`handle`] builds one for every request.
///
/// Work still running after the response is kept alive with `context`'s
/// `waitUntil`, for up to [`BACKGROUND_LIMIT`]; what is left then stops
/// when the invocation ends.
///
/// A request whose `Content-Length` announces more than 1 MiB is refused
/// with `413` before its body is read, and a longer body without one is
/// read only up to that limit; the body of a method other than `POST` is
/// not read at all.
///
/// # Errors
///
/// A [`worker::Error`] when the request body cannot be read or the
/// response cannot be built.
pub async fn serve(
    handler: &InteractionHandler,
    request: worker::Request,
    context: &worker::Context,
) -> worker::Result<worker::Response> {
    let received_at = handler.now();
    let method = request.method();
    if let Some(length) = request.headers().get("content-length")?
        && crate::endpoint::declared_too_large(&length)
    {
        return refuse(413, "the body is too large");
    }
    // Only a POST is answered; the handler refuses the rest unread.
    let body = if method == worker::Method::Post {
        read_body(&request).await?
    } else {
        Vec::new()
    };
    let mut interaction = InteractionRequest::new(method.as_ref(), body, received_at);
    for (name, value) in request.headers().entries() {
        interaction = interaction.header(&name, value);
    }
    // Of its own: a handler kept between requests must not lose the other
    // requests' work, or stay cancelled, because this one ran too long.
    let tracker = handler.tracker().child();
    let response = handler.handle_in(interaction, tracker.clone()).await;
    if !tracker.is_empty() {
        context.wait_until(finish(handler.clock(), tracker));
    }
    into_worker_response(response)
}

/// Reads the body of `request`, but never more than one byte past
/// [`MAX_BODY`](crate::endpoint::MAX_BODY): a longer body (sent without a
/// `Content-Length`, or with a wrong one) is cut off there, and the
/// handler refuses it as too large, instead of being buffered whole.
async fn read_body(request: &worker::Request) -> worker::Result<Vec<u8>> {
    use worker::js_sys::{Reflect, Uint8Array};
    use worker::wasm_bindgen::JsCast;
    use worker::wasm_bindgen_futures::JsFuture;

    let limit = crate::endpoint::MAX_BODY + 1;
    let Some(stream) = request.inner().body() else {
        return Ok(Vec::new());
    };
    let reader: worker::web_sys::ReadableStreamDefaultReader = stream.get_reader().unchecked_into();
    let mut body = Vec::new();
    loop {
        let chunk = JsFuture::from(reader.read()).await?;
        let done = Reflect::get(&chunk, &JsValue::from_str("done"))?;
        if done.as_bool().unwrap_or(true) {
            break;
        }
        let bytes = Uint8Array::new(&Reflect::get(&chunk, &JsValue::from_str("value"))?);
        let room = u32::try_from(limit - body.len()).unwrap_or(u32::MAX);
        body.extend(bytes.subarray(0, bytes.length().min(room)).to_vec());
        if body.len() >= limit {
            // The rest is not wanted; the stream may stay unread.
            drop(reader.cancel());
            break;
        }
    }
    Ok(body)
}

/// A refusal with `status` and a short plain-text `text`.
fn refuse(status: u16, text: &str) -> worker::Result<worker::Response> {
    let headers = worker::Headers::new();
    headers.set("cache-control", "no-store")?;
    headers.set("content-type", "text/plain; charset=utf-8")?;
    Ok(
        worker::Response::from_bytes(format!("{text}\n").into_bytes())?
            .with_status(status)
            .with_headers(headers),
    )
}

/// Waits for a request's background work in `tracker`, and stops waiting
/// a little after [`BACKGROUND_LIMIT`]. Shutting the tracker down asks
/// nothing of a handler that does not watch for it: what is left stops when
/// the invocation ends.
async fn finish(clock: Arc<dyn Clock>, tracker: rda_rt::wasm::TaskTracker) {
    if let Either::Right(()) = first(tracker.wait(), clock.sleep(BACKGROUND_LIMIT)).await
        && tracker.shutdown(&*clock, STOP_ALLOWANCE).await.is_err()
    {
        tracing::warn!(
            "interaction handlers were still running {BACKGROUND_LIMIT:?} after the response; \
             move long work to a Cloudflare Queue or a Durable Object"
        );
    }
}

/// The Workers response for an RDA response.
fn into_worker_response(response: InteractionResponse) -> worker::Result<worker::Response> {
    let headers = worker::Headers::new();
    headers.set("cache-control", "no-store")?;
    if let Some(content_type) = response.content_type() {
        headers.set("content-type", content_type)?;
    }
    let status = response.status();
    let body = response.into_body();
    let response = if body.is_empty() {
        worker::Response::empty()?
    } else {
        worker::Response::from_bytes(body)?
    };
    Ok(response.with_status(status).with_headers(headers))
}

/// Runs the handlers of a Cron Trigger: the Worker's `scheduled` event,
/// routed to the [`CronTriggers`] that `build` sets up, with a REST
/// client built from the bot token in the [`TOKEN_SECRET`] secret. See
/// [Cron Triggers](self#cron-triggers).
///
/// A Worker's `scheduled` handler cannot report an error, so problems are
/// logged (Workers Logs show them): a setup error, a schedule without a
/// handler (add it to the `CronTriggers`, or remove it from
/// `wrangler.toml`) and every handler error.
pub async fn scheduled<F>(event: worker::ScheduledEvent, env: worker::Env, build: F)
where
    F: FnOnce(&worker::Env) -> Result<CronTriggers>,
{
    let cron = event.cron();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let setup = build(&env).and_then(|triggers| Ok((triggers, http_client(&env, clock)?)));
    let (triggers, http) = match setup {
        Ok(setup) => setup,
        Err(error) => {
            setup_failed(&format!("the handlers of the schedule `{cron}`"), &error);
            return;
        }
    };
    // Cloudflare gives the scheduled time in milliseconds since the Unix
    // epoch, as a JavaScript number.
    #[allow(clippy::cast_possible_truncation)]
    let scheduled_at = timestamp(Wall::from_unix_millis(event.schedule() as i64));
    // A handler's failure was logged by `run`.
    let ran = triggers
        .run(ScheduledCtx::new(http, cron.clone(), scheduled_at))
        .await;
    if let Ok(0) = ran {
        tracing::warn!(
            %cron,
            "no handler for this Cron Trigger; add one with `CronTriggers::on` or remove the \
             schedule from wrangler.toml"
        );
    }
}

/// A [`ReplayStore`] on a Cloudflare D1 database: refuses replayed
/// interaction requests across requests and Worker isolates. See
/// [replays across requests](self#replays-across-requests).
///
/// Each interaction ID is a row of the table `rda_interactions`, kept for
/// the replay window; one statement inserts it atomically or reports that
/// it is there. The table is created on first use (or create it with
/// [`SCHEMA`](Self::SCHEMA) in a D1 migration), and about one request in
/// sixteen also deletes up to 100 expired rows, so the table stays small.
///
/// Bind the database in `wrangler.toml`:
///
/// ```toml
/// [[d1_databases]]
/// binding = "DB"
/// database_name = "my-bot"
/// database_id = "<the ID wrangler d1 create printed>"
/// ```
pub struct D1ReplayStore {
    db: worker::D1Database,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for D1ReplayStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D1ReplayStore").finish_non_exhaustive()
    }
}

impl D1ReplayStore {
    /// The SQL that creates the table and its index, for a D1 migration.
    pub const SCHEMA: &str = d1::SCHEMA;

    /// A store on the D1 database `db`.
    pub fn new(db: worker::D1Database) -> Self {
        Self {
            db,
            clock: Arc::new(SystemClock::new()),
        }
    }

    /// A store on the D1 database bound as `binding` in `wrangler.toml`.
    ///
    /// # Errors
    ///
    /// A [`worker::Error`] when the Worker has no D1 binding of that name.
    pub fn from_env(env: &worker::Env, binding: &str) -> worker::Result<Self> {
        Ok(Self::new(env.d1(binding)?))
    }

    /// Runs the record statement; the number of rows it changed.
    async fn record(&self, id: &str, expires: i64, now: i64) -> worker::Result<Option<usize>> {
        #[allow(clippy::cast_precision_loss)]
        let values = [
            JsValue::from_str(id),
            JsValue::from_f64(expires as f64),
            JsValue::from_f64(now as f64),
        ];
        let result = self.db.prepare(d1::RECORD).bind(&values)?.run().await?;
        Ok(result.meta()?.and_then(|meta| meta.changes))
    }
}

impl ReplayStore for D1ReplayStore {
    fn first_time(
        &self,
        id: InteractionId,
        window: Duration,
    ) -> BoxFuture<'_, std::result::Result<bool, StoreError>> {
        Box::pin(async move {
            let now = self.clock.wall();
            let expires = now.saturating_add(window).as_unix_millis();
            let now = now.as_unix_millis();
            // IDs are text: a snowflake does not fit a JavaScript number.
            let key = id.get().to_string();
            let changes = match self.record(&key, expires, now).await {
                Err(error) if d1::is_missing_table(&error.to_string()) => {
                    self.db.exec(d1::SCHEMA).await.map_err(unavailable)?;
                    self.record(&key, expires, now).await
                }
                other => other,
            }
            .map_err(unavailable)?;
            if d1::purges(id.get()) {
                #[allow(clippy::cast_precision_loss)]
                let purge = self
                    .db
                    .prepare(d1::PURGE)
                    .bind(&[JsValue::from_f64(now as f64)]);
                if let Ok(purge) = purge
                    && let Err(error) = purge.run().await
                {
                    tracing::debug!(%error, "could not delete expired interaction IDs");
                }
            }
            d1::is_new(changes)
        })
    }
}

/// A D1 error as a store error.
fn unavailable(error: worker::Error) -> StoreError {
    StoreError::unavailable(format!("D1: {error}"))
}
