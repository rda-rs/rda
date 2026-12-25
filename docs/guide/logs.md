# Logs

RDA reports what happens through the [`tracing`](https://docs.rs/tracing)
crate: connections and reconnects, unexpected rate limits, handler errors
(with the reference the user sees), handlers that did not answer or
answered too late, clicks and commands nobody handles, settings that look
wrong at start-up,
and a system clock that is off from Discord's. Your program has to install a subscriber to
see it; without one RDA prints a reminder at the start, and the errors of
commands, buttons and forms. With the `telemetry` feature, one call does it:

```rust
rda::telemetry::init()?; // RUST_LOG filters, RDA_LOG_FORMAT=json for JSON lines
```

`init_with` takes the settings in code instead:

```rust
use rda::telemetry::{self, Telemetry};

telemetry::init_with(Telemetry::json().filter("info,rda=debug"))?;
```

Without a `RUST_LOG`, warnings from everything and RDA's lifecycle
messages at INFO are shown. JSON lines carry the current span (`handler`
with the command name, `event.dispatch` with the event name and shard,
`rest.request` with the route), so a log collector can group them. A
program that configures `tracing` itself (its own layers or exporters)
does not need the feature.

Levels: ERROR for problems that stop the bot or need you now (an invalid
token, a shard that stopped for good), WARN for problems to fix (a failing
handler, a rate limit the client did not predict, an event that did not
parse), INFO for the life of the bot (connected, synced the commands,
shutting down, errors shown to users), DEBUG for detail. Repeated
conditions, such as a connection that keeps dropping, are logged at INFO or
WARN once and at DEBUG afterwards. Message contents and tokens are never
logged; requests are named by their route (`GET /channels/{channel_id}`),
not their path.
