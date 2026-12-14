# Deploying

This chapter covers running a bot outside your editor: configuration,
how commands reach Discord, stopping cleanly, and what this version of RDA
does not do yet.

## Configuration

Keep secrets and per-environment settings out of the code and read them
from the environment.

| Variable | Read by | Meaning |
|---|---|---|
| `RDA_TOKEN` | `Token::from_env` | The bot token. |
| `RDA_TOKEN_FILE` | `Token::from_env` | A file holding the token, for container and orchestrator secrets (Docker, Kubernetes, systemd credentials). Surrounding whitespace is trimmed. |
| `DISCORD_TOKEN` | `Token::from_env` | Fallback name for the token. |
| `RDA_DEV_GUILD` | your code (the examples) | A test server to sync commands to in debug builds. |

`Token::from_env` checks them in that order and uses the first one set.
Its errors name the variable, never the value.

Build for production in release mode:

```sh
cargo build --release
```

The default TLS backend compiles a small C library at build time. TLS
certificates are checked with the operating system's verifier, so a
minimal container image needs the system CA certificates installed.

## Command sync

Every time the bot starts, the client compares your registered commands
with what Discord has and changes only what differs: one request to read
them, and one to overwrite them if anything changed. Unchanged commands
cost nothing, and commands that stay keep their IDs.

- **Debug builds with `dev_guild(..)`** (or the `RDA_DEV_GUILD`
  environment variable) sync to that one server, where changes show at
  once. Use a private test server. A server shows both its own and the
  global commands, so if the bot also has global commands they appear
  twice there: RDA warns about it, and `.dev_mode(DevMode::ClearGlobal)`
  removes the global ones (only for a development application nobody
  else uses).
- **Release builds** (and debug builds without `dev_guild`) sync
  globally, to every server and DM where the bot is available.

Two guards protect a running bot from a bad deploy:

- An empty command list is never synced over registered commands, so a
  build that forgot `.commands(..)` cannot wipe them.
- A sync that would remove more than 20% of the registered commands (and
  more than three) is refused, and the bot does not start. For the
  deployment that removes them on purpose, call
  `.allow_command_mass_delete()` on the builder.

Commands synced to the test server while developing stay there. Once the
same commands are also registered globally, that server shows both
copies. Remove them once with `Http::clear_commands`:

```rust
http.clear_commands(application_id, Some(test_guild)).await?;
```

Run only **one process per bot token**. Two processes with the same token
can both receive the same interactions and events, and both try to
answer them.

## Graceful shutdown

`run()` runs until Ctrl-C or, on Linux and macOS, `SIGTERM`, which is
how service managers and container runtimes (systemd, Docker,
Kubernetes) stop a process. On shutdown the client stops taking new
work, closes its gateway connections and gives running handlers up to
ten seconds to finish before it returns.

To stop on something else, pass your own future to `run_until`:

```rust
client.run_until(async { stop_requested.await }).await?;
```

From other code,
`client.shutdown()` stops a running client the same way (share the client
with an `Arc`).

`build()` checks the whole setup before connecting (command definitions
Discord would reject, duplicate names, component templates that overlap)
and lists every problem at once, so you can call it in a test.

## Errors at start-up

`run` returns an error, instead of retrying forever, when:

- the token is rejected (reset it in the Developer Portal),
- a privileged intent the bot asks for is not enabled in the Developer
  Portal (the message names it),
- command sync fails, for example because of the removal guard above,
- a gateway connection stops for good, for example after the token was
  reset while the bot was running.

Temporary problems (network errors, Discord restarting a gateway
connection, rate limits) are handled inside the client: it reconnects and
resumes the session, and it waits out rate limits before sending.

## Logs

RDA reports what happens through the [`tracing`](https://docs.rs/tracing)
crate: connections and reconnects, unexpected rate limits, handler errors
(with the reference the user sees), settings that look wrong at start-up,
and a system clock that is off from Discord's. Nothing is printed until
your program installs a subscriber. With the `telemetry` feature, one
call does it:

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

## Not supported in v0.1

This first version is a reliable **single-process** core. Plan around
these limits:

- **No resume across restarts.** While the process runs, a dropped
  gateway connection is resumed without losing events. A restart (a
  deploy, a crash) starts a new session: events sent while the bot was
  down are not replayed, and the bot receives every server again as on a
  first start.
- **State is in memory.** `State<T>` values, the cache, cooldowns and
  inline waits (`ctx.modal()`, `wait_for`, `collect`) are lost on a
  restart. Routed components and `#[modal]` handlers keep working because
  their data is in the custom ID; keep anything else that must last in
  your own database.
- **One process.** All shards run in one process; splitting shards across
  processes or machines is not supported yet.
- **Interactions over HTTP are basic.** The `http-mode` feature receives
  interactions on an Interactions Endpoint URL (see
  [HTTP interactions and webhook events](http-interactions.md)), but
  replay protection is per process and there is no serverless adapter
  yet.
- **No voice**, no scheduled or durable background jobs, and no
  storage backends besides memory.

These are planned for later versions; the API is designed so they can be
added without breaking your code.
