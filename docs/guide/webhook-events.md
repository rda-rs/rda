# Webhook events

You need this page to hear of installs and purchases without a gateway
connection. For commands over HTTP, see [HTTP
interactions](http-interactions.md).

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

## Webhook events in your own server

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

## Entitlements

To merge entitlement webhook events with other sources and redeem
purchases once, feed an `EntitlementEvents` stream with
`events.entitlement_events(stream)` (see [Purchases](purchases.md)). An
`HttpBot` serving these events gives the stream its own REST client when
it starts serving; a stream behind a standalone `WebhookEvents` server
needs one from `EntitlementEvents::http`. An HTTP bot has no client to
run reconciliation for it: run `stream.run_reconciliation(..)` in a task
of your own.
