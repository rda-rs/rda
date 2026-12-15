# Serverless and Cloudflare Workers

A bot that only answers slash commands, buttons and modals does not need a
gateway connection: with an *Interactions Endpoint URL*, Discord sends each
interaction as a signed HTTP request. That makes serverless platforms such
as Cloudflare Workers a good fit. This chapter explains what RDA supports
there today and what is still missing.

> **Status.** The pieces below build for `wasm32-unknown-unknown` today. The
> Workers adapter that runs your `#[command]` handlers unchanged on Workers
> (`rda::workers`, feature `worker-09`) is not available yet; until then,
> run [HTTP mode](http-interactions.md) on a server, or use the low-level
> pieces as shown below.

## What builds for wasm32

| Piece | Crate and feature | What it does |
|---|---|---|
| Request verification | `rda-rt`, feature `crypto` | `RequestVerifier` checks Discord's Ed25519 signature and the timestamp window. On `wasm32` it uses pure-Rust crates (strict Ed25519 verification), with the same results as on native targets. |
| REST client | `rda-http`, feature `fetch` | `Http` with `FetchTransport`, which sends requests through the runtime's global `fetch`. It is the default transport on `wasm32` when the feature is on. |
| Clock and tasks | `rda-rt` (always on `wasm32`) | `WasmClock` (`performance.now()`, `Date.now()`, `setTimeout`) and `WasmRuntime` (spawns on the JavaScript event loop). |
| Data model | `rda-model` | Every payload type, IDs, permissions, limits. |
| The `rda` crate | `default-features = false, features = ["http-mode"]` | Builds without tokio and pulls in the pieces above. The command framework itself is not compiled for `wasm32` yet. |

```toml
[dependencies]
rda = { version = "0.1", default-features = false, features = ["http-mode"] }
```

## HTTP mode without the gateway

On a server, the same feature set gives you a full HTTP-mode bot without
the gateway stack, with the commands, components and modals of a gateway
bot. `HttpBot::serve` runs a small built-in server;
`HttpBot::into_handler` returns an `InteractionHandler` that answers
requests from any HTTP server or request handler. See
[HTTP interactions and webhook events](http-interactions.md).

## Verifying requests on wasm32

Until the adapter exists, a Worker written with the platform's own Rust
bindings can still use RDA to check requests before parsing them. Add the
runtime crate with its `crypto` feature:

```toml
[dependencies]
rda-rt = { version = "0.1", features = ["crypto"] }
```

```rust
use std::sync::Arc;

use rda_rt::crypto::{PublicKey, RequestVerifier, SIGNATURE_HEADER, TIMESTAMP_HEADER};
use rda_rt::wasm::WasmClock;

fn verifier(public_key_hex: &str) -> Result<RequestVerifier, rda_rt::crypto::PublicKeyError> {
    let key: PublicKey = public_key_hex.parse()?;
    Ok(RequestVerifier::new(key, Arc::new(WasmClock::new())))
}

// In the request handler, with the raw body bytes and the two headers:
// verifier.verify(signature, timestamp, &body) must succeed; otherwise
// answer 401 without parsing the body.
```

Answer a `PING` (`{"type":1}`) with `{"type":1}`, and answer other
interactions with an interaction response as the HTTP body. Follow-ups
go through `rda_http::client::Http`, built with `WasmRuntime` and
`WasmClock`.

## Things to know about Workers

- **Time stands still while your code runs.** On Workers, `Date.now()`
  and `performance.now()` advance only after I/O, not during computation.
  `WasmClock` measures what the platform reports, so a busy loop looks
  like it took no time. Timers (`setTimeout`) work.
- **Work after the response is limited.** The platform keeps a request
  alive for about 30 seconds after the response with `waitUntil`; tasks
  spawned on the event loop stop when the request ends. Hand longer work
  to a queue or a Durable Object.
- **No shared memory between isolates.** Each isolate has its own rate
  limiter and its own memory of seen interaction IDs. A replay that
  reaches another isolate within the signature window is not recognised;
  the signature window limits this.
- **Secrets.** Keep the bot token in a Workers secret, never in
  `wrangler.toml` or the source. The application's public key is not a
  secret.

## Planned

The Workers adapter will add:

- `rda::workers::handle(request, env, ctx, || HttpBot::builder(..))`
  behind the `worker-09` feature: your `#[command]`, `#[component]` and
  `#[modal]` handlers run unchanged, the first answer is the HTTP
  response, and later work runs under `waitUntil`;
- scheduled jobs driven by Cron Triggers or Durable Object alarms;
- a store on Workers KV or D1 to refuse replays across isolates;
- an `http-worker` template for `rda new` with a `wrangler.toml`.
