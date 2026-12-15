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
//! use rda_rt::crypto::PublicKey;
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
//!    `wrangler.toml`). A setup error is logged and answered `500`.
//! 2. The request goes through the same pipeline as on a server (see
//!    [`http_mode`](crate::http_mode)): signature and timestamp, `PING`,
//!    replay refusal, routing, and the initial response as the HTTP body,
//!    within the three seconds Discord allows.
//! 3. A handler still running after the response keeps going: the
//!    adapter passes a future to the Worker's `waitUntil` that completes
//!    when every handler has finished. Cloudflare allows about 30 seconds
//!    of such work, so after [`BACKGROUND_LIMIT`] the handlers are
//!    cancelled and get a few seconds to stop. Longer work belongs in a
//!    Cloudflare Queue or a Durable Object.
//!
//! # Differences from a server
//!
//! - Every request builds the bot anew; a Worker isolate keeps nothing
//!   between requests that the adapter could rely on. Replays are
//!   therefore refused within one request only: Discord's signature
//!   window limits them, but a replay is not caught across requests. To
//!   keep a bot between the requests of one isolate, build it yourself,
//!   store the [`InteractionHandler`] and call [`serve`].
//! - The clock is the JavaScript clock, which on Workers advances only
//!   across I/O, not while code runs: durations measured around pure
//!   computation read zero. Cooldowns, deadlines and the automatic defer,
//!   which span I/O, are not affected.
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

use crate::error::{Error, Result};
use crate::http_mode::{
    HttpBotBuilder, InteractionHandler, InteractionRequest, InteractionResponse,
};
use crate::sync::{Either, first};

/// The Worker secret that holds the bot token: `DISCORD_TOKEN`.
pub const TOKEN_SECRET: &str = "DISCORD_TOKEN";

/// How long handlers may keep running after the response before they are
/// cancelled: 25 seconds, inside the roughly 30 seconds Cloudflare keeps
/// an invocation alive through `waitUntil`.
pub const BACKGROUND_LIMIT: Duration = Duration::from_secs(25);

/// How long cancelled handlers get to stop after [`BACKGROUND_LIMIT`].
const STOP_ALLOWANCE: Duration = Duration::from_secs(3);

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
            tracing::error!(%error, "the bot could not be set up for this request");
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
    let (http, _limiter) = Http::builder(token)
        .build(&WasmRuntime, bot.clock())
        .map_err(|error| Error::from(error).context("building the HTTP client"))?;
    Ok(bot.into_handler(http))
}

/// Answers `request` with a handler you keep yourself, for example one
/// built once per isolate; [`handle`] builds one for every request.
///
/// Work still running after the response is kept alive with `context`'s
/// `waitUntil`, for up to [`BACKGROUND_LIMIT`], then cancelled.
///
/// # Errors
///
/// A [`worker::Error`] when the request body cannot be read or the
/// response cannot be built.
pub async fn serve(
    handler: &InteractionHandler,
    mut request: worker::Request,
    context: &worker::Context,
) -> worker::Result<worker::Response> {
    let received_at = handler.now();
    let method = request.method();
    let body = request.bytes().await?;
    let mut interaction = InteractionRequest::new(method.as_ref(), body, received_at);
    for (name, value) in request.headers().entries() {
        interaction = interaction.header(&name, value);
    }
    let response = handler.handle(interaction).await;
    if handler.running() > 0 {
        context.wait_until(finish(handler.clone()));
    }
    into_worker_response(response)
}

/// Waits for the handler's background work, then cancels what is left
/// after [`BACKGROUND_LIMIT`].
async fn finish(handler: InteractionHandler) {
    let clock: Arc<dyn Clock> = handler.clock();
    let idle = handler.tracker().wait();
    if let Either::Right(()) = first(idle, clock.sleep(BACKGROUND_LIMIT)).await
        && handler
            .tracker()
            .shutdown(&*clock, STOP_ALLOWANCE)
            .await
            .is_err()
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
