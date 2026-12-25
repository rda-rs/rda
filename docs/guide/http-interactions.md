# HTTP interactions and webhook events

Discord can deliver two kinds of traffic to a public HTTPS URL instead of
over the gateway:

- **Interactions** (slash commands, buttons, modals, autocomplete), when an
  *Interactions Endpoint URL* is set on the app's *General Information*
  page. Once it is set, interactions **no longer arrive over the
  gateway**: run either a gateway bot or an HTTP bot for them, not both.
- **Webhook events** (app authorized or deauthorized, entitlements
  created, updated or deleted, lobby and game messages), when a *Webhook
  Events URL* is set on the app's **Webhooks** page and events are
  enabled there.

RDA serves both with a small built-in HTTP/1.1 server. Put it behind your
HTTPS reverse proxy or load balancer; Discord only calls `https://` URLs.

### Why the reverse proxy matters

The built-in server speaks plain HTTP and serves at most 256 connections
at once; further connections are closed right away. That bound protects
memory, but it is shared by everyone who can reach the port: a client
that opens many connections and sends nothing holds each slot for up to
5 seconds, and by reopening them can keep all slots busy. Discord's own
requests are then refused: interactions fail for their users, and Discord
stops sending webhook events to an endpoint that fails to respond too
often.

So, in production:

- terminate TLS in the proxy (nginx, Caddy, HAProxy or a cloud load
  balancer) and forward to RDA over a private network or loopback;
- limit connections and requests per client address, and time out
  clients that send their request slowly;
- let the proxy keep a few connections to RDA open and reuse them, each
  for at most two minutes without a request: RDA closes a connection that
  answered a signed request after 130 seconds without another one, and a
  request sent at that moment is lost;
- do not expose RDA's port to anyone but the proxy.

## Interactions over HTTP

Enable the `http-mode` feature:

```sh
cargo add rda --features http-mode
```

The default features still include the gateway. A bot that only receives
interactions over HTTP can leave it out, which compiles less and drops
the WebSocket stack:

```toml
[dependencies]
rda = { version = "0.1", default-features = false, features = ["http-mode", "tls-aws-lc"] }
```

A native build needs a TLS backend for its REST calls and signature
checks: `tls-aws-lc` (the default one) or `tls-ring`. On wasm32 neither is
needed.

[Plugins](plugins.md) work in both kinds of bot:
`HttpBot::builder(key).plugin(Moderation)` takes a plugin's commands, forms and
middleware. Its event handlers and tasks never run there, and plugins need the
`gateway` feature. Jobs that a plugin's commands enqueue are saved in the
`Store` given with `.state(store)`; a process with a gateway on the same store
runs them.

Without the gateway, what needs gateway events does not exist: event
handlers, prefix commands, tasks, jobs, the cache, and waiting for a click
or a modal (`ctx.modal::<T>()`, `wait_for_component`, collectors). Use
routed components and `#[modal]` handlers instead.

The commands, components and modals are the same ones a gateway bot uses:

(Run `cargo add tokio --features macros,rt-multi-thread` first.)

```rust
use rda::http_mode::HttpBot;
use rda::prelude::*;

/// Answers with pong
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("pong").await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result {
    let key = std::env::var("DISCORD_PUBLIC_KEY")?.parse()?;
    HttpBot::builder(key)
        .commands(ping)
        .path("/interactions")
        .build()?
        .serve(Token::from_env()?, ([0, 0, 0, 0], 8080), rda::shutdown_signal())
        .await
}
```

`rda::shutdown_signal()` completes on Ctrl-C and on `SIGTERM`, which
`docker stop`, Kubernetes and systemd send. The bot then stops taking
requests, answers those it has and gives running handlers up to ten
seconds. Give it more time than that before it is killed: Docker waits ten
seconds, and `docker stop --time 20` waits longer.

`DISCORD_PUBLIC_KEY` is the *Public Key* shown on the app's *General
Information* page. Start the server, then save
`https://your.domain/interactions` as the Interactions Endpoint URL:
Discord sends a `PING` to check it, and RDA answers it.

What RDA does with every request:

1. Only `POST` to the configured path is accepted. The body needs a
   `Content-Length` and may be at most 1 MiB; the head must arrive within
   5 seconds and the body within 10.
2. The signature (`X-Signature-Ed25519` over `X-Signature-Timestamp` and
   the raw body) is checked with the public key, and the timestamp must
   be within 15 seconds of your clock. Anything else gets `401` without
   the body being parsed. Discord sends deliberately broken signatures to
   check this. Keep the host's clock synchronised (NTP): RDA logs a warning
   when it refuses a signed request for its time, and when no signature
   ever fits the public key.
3. The interaction goes through the same router as on the gateway:
   middleware, checks, cooldowns, error handlers.

### Responding

Over HTTP the first answer to an interaction is the HTTP response itself.
RDA handles this for you: the first `ctx.reply`, `ctx.defer`, update or
modal becomes the response body, and every later answer goes to Discord's
REST API with the interaction token. `serve` takes the bot token for
that (`Token::from_env()` reads `RDA_TOKEN`). Your handler code does not change.

Slow handlers are deferred automatically after 2.5 seconds, as on the
gateway: the "thinking..." response is sent, and your later `reply` fills
it in. If you turned the automatic defer off, RDA still defers at 2.8
seconds, because Discord drops interactions not answered within three.
Two things to keep in mind:

- A modal can only be the first answer, so open it right away.
- Discord returns no message for the HTTP response, so the `ReplyHandle`
  of the first `ctx.reply` does not know the message yet:
  `handle.edit(..)` and `handle.delete()` work as usual, and
  `handle.message()` fetches it with one extra request.

### Health checks

A load balancer or a Kubernetes probe asks a server whether it is there.
Choose a path for that:

```rust
# use rda::http_mode::HttpBot;
# let key: rda_rt::crypto::PublicKey = any();
let bot = HttpBot::builder(key).health_path("/healthz").build()?;
```

`GET /healthz` then answers `200`. Without `health_path` every `GET` is
refused, and such a check takes a working bot for a dead one.
`WebhookEvents::health_path` does the same for a server of its own.

### Dry runs

`RDA_MODE=dry-run`, which `rda dev --dry-run` sets, makes an HTTP bot a
[dry run](debugging.md#dry-runs) too: requests that change something on
Discord are logged and fail instead of being sent. Answers to interactions
still go out. With a REST client of your own (`serve_listener`), build it
with `HttpBuilder::dry_run`; the bot refuses to start while the two
disagree.

### Your own HTTP server

`serve` runs RDA's small built-in server. To answer interactions from a
server you already have (a web framework, a serverless platform's
request handler), turn the bot into a handler instead and route the
interactions path to it:

```rust
# let (bot, http): (rda::http_mode::HttpBot, Http) = any();
# let (method, raw_body, signature, timestamp): (&str, Vec<u8>, String, String) = any();
use rda::http_mode::{HttpBot, InteractionHandler, InteractionRequest};

let handler: InteractionHandler = bot.into_handler(http);

// For every request to the interactions path:
let request = InteractionRequest::new(method, raw_body, handler.now())
    .header("X-Signature-Ed25519", signature)
    .header("X-Signature-Timestamp", timestamp);
let response = handler.handle(request).await;
// Write response.status(), response.content_type() and response.body()
// back to the client.

// Before the process exits:
handler.shutdown().await;
```

Pass the body exactly as received: the signature covers the raw bytes.
The handler does everything `serve` does for interactions (method and
size checks, the signature, `PING`, replays, the answer in the body); it
does not serve webhook events, which have
[a handler of their own](#webhook-events-in-your-own-server). Put the same
limits in front of it as in front of the built-in server.

### What is not available

There is no gateway connection in HTTP mode, so there is no cache, no
gateway events and no inline waiting (`ctx.modal()`, `wait_for`,
`collect`): use routed `#[component]` and `#[modal]` handlers. `ctx.resolve()`
(feature `cache`) looks guild data up in the store given with
`.external_store(..)`, such as a gateway proxy's Redis projection, and
then at Discord. Commands are
not synced at start-up; run `rda commands sync` when you deploy.

### Several replicas

Each bot refuses a replayed request it received before. With several
replicas behind a load balancer, a replay could reach another one within
the signature window; give every replica the same store (here with
the `redis` feature) to refuse it there too:

```rust
# use rda::http_mode::HttpBot;
# let key: rda_rt::crypto::PublicKey = any();
# /// Answers with pong
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
let store = Store::redis("redis://cache.internal").await?;
let bot = HttpBot::builder(key).commands(ping).replay_store(store.clone());
```

Any `Store` works (Redis, Postgres, a local file); each interaction ID is
recorded with a compare-and-set write that expires after the replay
window. If the store fails, the interaction is handled after the local
check and a warning is logged. On Cloudflare Workers, use
[`D1ReplayStore`](workers-limits.md#refusing-replays-across-requests).

## Webhook events

Enable the `webhook-events` feature and register handlers for the events
you want. A handler takes a typed event (`ApplicationAuthorized`,
`ApplicationDeauthorized`, `EntitlementCreate`, `EntitlementUpdate`,
`EntitlementDelete`, and for games with the Social SDK
`LobbyMessageCreate`, `GameDirectMessageCreate` and their `Update` and
`Delete`) or `WebhookEvent` for every event, including types without a
typed form:

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
# let key: rda_rt::crypto::PublicKey = any();
use rda::webhook_events::{ApplicationDeauthorized, EntitlementCreate, WebhookEvents};

let events = WebhookEvents::new(key)
    .path("/events")
    .on(|event: EntitlementCreate| async move {
        tracing::info!(sku = event.entitlement.sku_id.get(), "granted");
        Ok(())
    })
    .on(|event: ApplicationDeauthorized| async move {
        // Delete what you store about event.user.id.
        Ok(())
    });

// On its own port...
events.serve(([0, 0, 0, 0], 8081), rda::shutdown_signal()).await?;
// ...or next to interactions (with `http-mode`):
// HttpBot::builder(key).commands(ping).webhook_events(events)
```

`event.time()` gives when it happened as a `Timestamp`. A message of a game
also has `sent_at`, `edited_at`, `kind` and `recipient_id`, where Discord
names them.

Once the endpoint runs, set its URL and turn the events on, in the
Developer Portal or with
`rda webhooks enable --url https://bot.example.com/events --events ENTITLEMENT_CREATE,APPLICATION_DEAUTHORIZED`
(see [the CLI](cli.md#rda-webhooks-webhook-events)). Discord saves the
URL only after the endpoint answered its signed `PING`.

Requests are verified like interactions. RDA answers `204` at once and runs
your handlers in the background, so a slow handler never makes Discord
think delivery failed. Discord retries events it thinks were not
delivered for up to 10 minutes; RDA recognizes such repeats for 15 minutes
and skips them. This memory is per process, and a handler that is still
running when the process stops does not finish, so write handlers that
can safely run twice.

`APPLICATION_DEAUTHORIZED` is the place to delete a user's data when they
remove your app.

### Webhook events in your own server

`WebhookEvents::into_handler` gives you a handler to call from the server
you have. It checks the signature, answers `PING`, skips repeats and starts
your handlers; you send back the status code it returns, with an empty body:

```rust
# let events: rda::webhook_events::WebhookEvents = any();
# let (raw_body, signature, timestamp): (Vec<u8>, String, String) = any();
let handler = events.into_handler();

// For every POST to the webhook events path, with the values of the headers
// `X-Signature-Ed25519` and `X-Signature-Timestamp`:
let status: u16 = handler.handle(&signature, &timestamp, &raw_body);

// Before the process exits:
handler.shutdown().await;
```

### Entitlements

To merge entitlement webhook events with other sources and redeem
purchases once, feed an `EntitlementEvents` stream with
`events.entitlement_events(stream)` (see [Purchases](purchases.md)). An
`HttpBot` serving these events gives the stream its own REST client when
it starts serving; a stream behind a standalone `WebhookEvents` server
needs one from `EntitlementEvents::http`. An HTTP bot has no client to
run reconciliation for it: run `stream.run_reconciliation(..)` in a task
of your own.
