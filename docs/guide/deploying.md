# Deploying

This chapter covers running a bot outside your editor: configuration,
how commands reach Discord, stopping cleanly, running several processes,
and what this version of RDA does not do yet.

## Configuration

Keep secrets and per-environment settings out of the code. `Config::load`
reads them from three layers, each overriding the one before:

1. `rda.toml` in the current directory (with the `config-file` feature),
2. environment variables,
3. command-line arguments.

```rust
use rda::config::Config;
use rda::prelude::*;

#[rda::main]
async fn main() -> rda::Result {
    let config = Config::load()?;
    Client::builder(config.token()?)
        .config(config)
        .commands(ping)
        .run()
        .await
}
```

| Setting | `rda.toml` | Environment | Argument |
|---|---|---|---|
| Bot token | `token_file` | `RDA_TOKEN`, `RDA_TOKEN_FILE`, `DISCORD_TOKEN` | `--token-file` |
| Test server for command sync in debug builds | `dev_guild` | `RDA_DEV_GUILD` | `--dev-guild` |
| Shards (`0..4/4`) | `shards` | `RDA_SHARDS` | `--shards` |
| Log filter | `log_filter` | `RUST_LOG` | `--log-filter` |
| Log format (`text`, `pretty`, `json`) | `log_format` | `RDA_LOG_FORMAT` | `--log-format` |
| Another configuration file | | `RDA_CONFIG` | `--config` |

Arguments take the form `--dev-guild 123` or `--dev-guild=123`; other
arguments belong to your program and are left alone. `Token::from_env`
still works on its own and reads the same three variables in the same
order; its errors name the variable, never the value.

Configuration that is wrong or ambiguous stops the bot before it
connects, with a message that says where the problem is:

```text
rda.toml:3:13: `dev_guild`: expected a guild ID (a positive number), found "general"
environment variable RDA_DEV_GIULD: unknown RDA setting; did you mean RDA_DEV_GUILD? ...
```

That covers any `RDA_*` variable RDA does not know, an unknown top-level
key in `rda.toml`, and an invalid value or log format.

### Secrets

The token is never read from a plain key in `rda.toml` or from the
command line, where it is easily leaked. Put it in `RDA_TOKEN`, or better,
in a file named by `RDA_TOKEN_FILE` or `token_file`: a Docker or
Kubernetes secret, or a systemd credential. Surrounding whitespace is
trimmed. An environment variable can be read by anyone who can inspect
the process; a file can be locked down.

Your own secrets follow the same rule. In a section of `rda.toml`, a key
ending in `_file` is replaced by the key without the suffix, holding the
trimmed contents of that file (relative paths are relative to
`rda.toml`):

```toml
dev_guild = 81384788765712384

[database]
url_file = "/run/secrets/database-url"

[music]
volume = 80
```

### Your own settings

Tables in `rda.toml` are your bot's sections. Read one into any
`serde::Deserialize` type; a missing section reads as an empty table, so
fields with `#[serde(default)]` get their defaults. A value of the wrong
type is reported with its line and column.

```rust
#[derive(serde::Deserialize)]
struct Database {
    url: rda::model::secret::Secret<String>,
}

let database: Database = config.section("database")?;
```

Sections come only from the file; environment variables and arguments
set RDA's own settings.

### Reloading

On `SIGHUP` (Linux and macOS) or `client.reload()`, a client given a
configuration reads the file and the environment again, then runs the
`Reload` handlers, which already see the new values:

```rust
.on(async |_: Reload, State(config): State<ConfigWatch>| {
    let music: Music = config.section("music")?;
    tracing::info!(volume = music.volume, "music settings reloaded");
    Ok(())
})
```

`ConfigWatch::watch_section::<T>("music")` follows one section and wakes
only when it changed. A file that no longer parses is logged and the
previous configuration stays in use. The token, the shards, the dev guild
and the log settings do not change while the bot runs: a reload that
changes them logs a warning, and they apply at the next start.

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

## Zero-downtime deploys

By default a restarted bot starts new gateway sessions: events sent while
it was down are lost, and every server arrives again as on a first start.
With the `persist` feature and a store on disk, a bot that is stopped for
a deploy and started again within two minutes **resumes** its sessions
instead: Discord replays every event it missed, and the cache is back at
once.

```toml
rda = { version = "0.1", features = ["persist"] }
rda-store = { version = "0.1", features = ["local"] }
```

```rust
use rda::persist::Persistence;
use rda::store::Store;

let backend = rda_store::LocalStore::open("data/bot.redb", clock.clone(), runtime)?;
let client = Client::builder(token)
    .store(Store::new(backend, clock))
    .persist_sessions(Persistence::new())
    // ...
    .build()?;
```

What happens on a graceful shutdown (Ctrl-C, `SIGTERM`,
`client.shutdown()`):

1. Each shard closes its connection in a way that keeps the session
   valid on Discord's side.
2. Running handlers get up to ten seconds to finish. Events that were
   received but not handled yet are left unfinished on purpose.
3. For each shard the client saves the session and its *watermark*, the
   last event up to which everything was handled, plus a snapshot of
   that shard's part of the cache.

At the next start, each shard checks the saved session (same token,
intents and shard count, saved at most two minutes ago) and resumes from
the watermark. Discord then sends everything after it: the events that
arrived while the bot was down **and** the ones that were still unhandled
at shutdown, so nothing is lost. An event that was already applied to the
cache before the shutdown is not applied twice, but a handler that had not
finished it receives it again, so make handlers that change things safe to
run twice for the same event (check before you create, use IDs you can
recognize).

Things to know:

- **Stop the old process before starting the new one.** A `LocalStore`
  file can be open in one process only, and each shard's session can be
  used by one process only. Use a restart or a "recreate" deployment
  strategy, not a rolling one. Leave the old process enough time to
  stop: ten seconds of drain plus a moment for the snapshot (give
  containers a stop timeout of 30 seconds or more).
- **Crashes are not covered.** Only a graceful shutdown saves the
  sessions; after a crash the next start identifies as before.
- **Late restarts identify.** A session older than
  `Persistence::max_session_age` (two minutes by default), or one Discord
  no longer knows, starts a new session as before. Changing the token,
  the intents or the shard count also starts new sessions.
- **What is written to disk.** The session IDs, sequence numbers, a
  fingerprint of the token (not the token) and the cache snapshot:
  servers, channels, roles, threads, cached members and voice states.
  Presences and message contents are never written. Snapshots are
  deleted once read and expire after ten minutes in any case
  (`Persistence::max_snapshot_age`). Keep the store file private, like
  your token.

## Several processes

A bot can run as several processes (for redundancy, or so that a deploy
never stops it) when they share one store. The `rda-redis` crate stores
everything on a Redis server (6.2 or later) or Valkey:

```rust
use rda::store::Store;
use rda_redis::RedisStore;

let redis = RedisStore::builder("redis://redis.internal:6379")
    .prefix("my-bot:")
    .connect()
    .await?;
let store = Store::new(redis, clock.clone());
let client = Client::builder(token).store(store.clone()) /* ... */;
```

With a shared store:

- [jobs](jobs.md) enqueued by one process run in whichever process has a
  free worker; a job whose process dies runs again elsewhere once its
  claim lapses;
- [singleton tasks](tasks.md#one-process-only-singletons) run in one
  process, and another takes over when it stops;
- [cluster tasks](tasks.md#once-per-occurrence-cluster-tasks) run once
  per occurrence across all processes;
- [per-guild settings](settings.md) are the same everywhere.

Every operation runs as one script on the server, with the server's
clock, so processes whose clocks disagree still agree on expiry and on
who holds a lease. The keys of one queue share a hash tag, so it works
on Redis Cluster too.

Things to know:

- **Use the same prefix** in every process of one bot, and a different
  one for each bot or environment that shares the server.
- **Restrict the account.** The store needs `EVALSHA`, `EVAL`, `TIME`
  and the string, hash, list and sorted set commands on its prefix; an
  ACL user limited to `~my-bot:*` and those commands is enough.
- **Persistence and failover.** Jobs are only as durable as the server:
  turn on AOF (`appendonly yes`) if losing the last second of jobs
  matters. After a failover to a replica that missed the last writes, a
  lease can briefly have two holders; the fence of singleton tasks
  protects writes that check it.
- **Each process still runs its own shards.** Splitting the shards of
  one bot across processes is not supported by the client yet.
  `rda_redis::RedisIdentifyQueue` already paces IDENTIFY across
  processes for code that starts shards itself.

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

- **Resume across restarts needs the `persist` feature.** While the
  process runs, a dropped gateway connection is resumed without losing
  events. Across a graceful restart, only a bot with
  [zero-downtime deploys](#zero-downtime-deploys) set up resumes; a
  crash, or a bot without it, starts new sessions, and events sent while
  it was down are not replayed.
- **State is in memory.** `State<T>` values, the cache (unless restored
  by a zero-downtime deploy), cooldowns and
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
- **No voice** in the core client (music goes through
  [Lavalink](music.md)).

These are planned for later versions; the API is designed so they can be
added without breaking your code.
