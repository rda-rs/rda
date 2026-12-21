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
# /// Replies with Pong!
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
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
# let config: rda::config::Config = any();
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
# use rda::config::ConfigWatch;
# #[derive(serde::Deserialize)]
# struct Music { volume: u8 }
# Client::from_env()?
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

- **Debug builds with a dev guild** sync to that one server, where
  changes show at once. The dev guild comes from `.dev_guild(..)` in
  code, from `RDA_DEV_GUILD` read by `Client::from_env`, or from a
  configuration (`dev_guild` in `rda.toml`, `RDA_DEV_GUILD`,
  `--dev-guild`). `Client::builder` alone never reads the environment. Use a private test server. A server shows both its own and the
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
# let (http, application_id, test_guild): (Http, rda::model::id::ApplicationId, GuildId) = any();
http.clear_commands(application_id, Some(test_guild)).await?;
```

Run only **one process per bot token**, unless the processes split the
shards between them ([shard ranges](#shard-ranges)). Two processes that
run the same shards both receive the same interactions and events, and
both try to answer them.

## Graceful shutdown

`run()` runs until Ctrl-C or, on Linux and macOS, `SIGTERM`, which is
how service managers and container runtimes (systemd, Docker,
Kubernetes) stop a process. On shutdown the client stops taking new
work, closes its gateway connections and gives running handlers up to
ten seconds to finish before it returns.

To stop on something else, pass your own future to `run_until`:

```rust
# let client: Client = any();
# let stop_requested = std::future::pending::<()>();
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
rda = { version = "0.1", features = ["persist", "local-store"] }
```

```rust
use rda::persist::Persistence;
use rda::store::Store;

let client = Client::from_env()?
    .store(Store::local("data/bot.redb")?)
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
- **A shard never runs twice.** Each shard's session is guarded by a
  lease in the store, renewed while the shard runs. If the lease is lost
  (the store reports it taken over, or it could not be renewed for three
  fifths of `Persistence::lease_ttl`, as in a store outage), the shard
  stops at once and ends its session, while the other shards go on. It
  starts again with a new session as soon as it gets the lease back.
  Each loss is logged as an error and counted in
  `rda_gateway_session_lease_lost_total{shard,reason}`.
- **What is written to disk.** The session IDs, sequence numbers, a
  fingerprint of the token (not the token) and the cache snapshot:
  servers, channels, roles, threads, cached members and voice states.
  Presences and message contents are never written. Snapshots are
  deleted once read and expire after ten minutes in any case
  (`Persistence::max_snapshot_age`). Keep the store file private, like
  your token.

## Resharding

When a bot grows into more guilds than its shard count allows, Discord
closes a shard with close code 4011 (sharding required). With automatic
sharding (no shard range), the client reshards on its own, without
downtime:

1. It reads the shard count Discord now recommends (`GET /gateway/bot`;
   at least one more than before, and a multiple of `shard_multiple`
   when set) and starts a new generation of shards with it, next to the
   running ones.
2. While both generations run, every event reaches the bot twice. Each
   dispatch is handled once, from whichever generation delivered it
   first (recognized by its event name and payload). The guilds of the
   closed shard receive nothing until the new generation is connected.
3. Once every new shard received `READY`, the client cuts over:
   commands, voice, health and shard-affine jobs move to the new shards,
   and the old shards close. What they had already received is still
   handled.
4. For 30 seconds after the cut-over, late copies from the new
   generation of events the old one delivered are dropped.

Around the cut-over, events of one guild may arrive from both
generations, so one can overtake an earlier one by the lag between the
connections. The new shards identify at the pace of the identify queue,
so a large bot takes a while to cut over; the log shows the start
(`Discord requires more shards`) and the cut-over. Every new shard uses a
daily session start (see [session starts](#session-starts)): if the new
generation would leave less than the reserve, the client stops with an
error instead of starting it.

### Resharding across processes

When the shards are split across processes (each runs a shard range)
and the processes share a store (Redis or PostgreSQL), they reshard
together. They agree on a *shard generation* through one entry in the
store (`rda:shard-generation`): generation 0 is the configured shard
count, and every reshard adds one.

1. The process whose shard got 4011 reads the recommended count and
   asks for the next generation in the store. If several processes ask
   at once, one request wins and the others join it. The closed shard
   stays stopped: its guilds receive nothing until the cut-over.
2. Every process sees the request within a second and starts its part
   of the new generation: its shard range scaled to the new count (a
   process running `0..8/16` runs `0..16/32` after a reshard to 32), so
   the processes split the new shards between them without further
   setup. The new shards identify through the shared identify queue and
   fill the cache, but their events reach no handler yet, and their
   interactions are left to the old shards: the old generation keeps
   serving.
3. Once all of its new shards received `READY`, a process reports them
   ready in the store. The report that completes the new generation
   cuts over.
4. Every process sees the cut-over within a second, hands its events to
   the new shards, moves commands, health and jobs to them, and keeps
   its old shards running for 5 more seconds before closing them, so
   that no event falls between two processes switching at slightly
   different moments.

Within one process, an event both generations deliver is handled once,
as above. Across processes it may be handled twice during those
5 seconds: a guild's old shard can run in one process and its new shard
in another. Keep handlers idempotent where that matters (most Discord
actions are). A new generation that is not ready in time (twice what
the identify pacing needs, at least two minutes; for example because a
process crashed) is given up, and the process with the closed shard
asks again. If the new shards of this process would leave less than the
session start reserve, it stops with an error instead of asking.

A process that restarts later reads the current generation and scales
its configured range the same way, so the configuration does not change
after a reshard. All processes of a bot must run a version that knows
shard generations. `rda_gateway_shard_generation` shows the generation a
process serves, and `rda_gateway_reshards_total{outcome}` counts
`requested`, `cut_over` and `aborted`.

To grow ahead of Discord's 4011 (before a launch that will add many
guilds, say), ask for the next generation by hand with
[`rda reshard`](cli.md#rda-reshard-shard-generations):
`rda reshard request --shards 32` writes the request the processes then
follow as above, and `rda reshard status` shows the generation they run
and how far a prepared one is. The request by hand allows the longest
preparation (one identify at a time). It checks the bot's shared
session start count first and is refused when the remaining starts do
not cover the new shards plus the reserve, or when no running process
has recorded Discord's count since it reset; `--force` requests anyway.

With [persisted sessions](#zero-downtime-deploys), every generation
keeps its own session records and leases (shard 0 of the old and of the
new generation never share one). A process takes the leases of its new
shards before starting them; at shutdown it saves the sessions of both
its serving and its prepared shards, and a restart resumes the sessions
of the generation the bot runs. A deploy during a reshard therefore
resumes the serving shards (the prepared ones connect anew), and a
deploy after it resumes the new shards. After the cut-over the old
shards close with code 1000, which ends their sessions, and release
their leases.

With a shard range and no shared store, or with persisted sessions and
automatic sharding (no shard range), 4011 stays fatal: `run` returns an
error, and the processes must be restarted with the new shard count.
`ClientBuilder::auto_reshard(false)` makes it fatal always.

The [gateway proxy](#several-processes-the-gateway-proxy-and-workers)
takes part in the same protocol through its Redis (it always has a
shared store): each `rda-proxy gateway` scales its `--shards` range,
takes the leases of its new shards in the new generation, connects them
with their events neither published nor applied to its cache, reports
them ready, and at the cut-over publishes from the new shards, announces
the new shard count to the workers (which route their commands by it)
and closes the old shards with code 1000 after 5 seconds. An event both
generations of one proxy deliver is published once; across proxies it
may be published twice in those 5 seconds. Each generation's shards
have their own session epochs, so the sequence positions workers see
never repeat across a reshard. Proxies and clients running shard ranges
on the same store reshard together. With `--gateway-url` (no
`GET /gateway/bot`) the proxy cannot read the new count, and 4011 stays
fatal there. The broker partitions do not depend on the shard count, so
workers keep their partitions through a reshard.

## Choosing a store

The store holds what must outlive a handler call: [jobs](jobs.md), task
leases, [per-guild settings](settings.md), persistent Views and Flows,
and the sessions of zero-downtime deploys. Pick it by how many processes
the bot runs and what you already operate:

| Store | Processes | Survives a restart | Use it when |
|---|---|---|---|
| `Store::in_memory` (`Store::memory(clock)` in tests) | one | no | tests, and bots whose jobs and settings may be lost |
| `Store::local` (feature `local-store`) | one, on one machine | yes | a single process with a disk; no server to run |
| `Store::redis` (feature `redis`) | several | as durable as the Redis server | you run Redis already |
| `Store::postgres` (feature `postgres`) | several | yes | you run PostgreSQL already, or want jobs added in the same transaction as your own data |

All of them pass the same conformance tests, so a bot can move from one
to another without code changes beyond building the store; the data is
not migrated between them.

## Several processes

A bot can run as several processes (for redundancy, so that a deploy
never stops it, or because it has more shards than one machine should
run) when they share one store. With the `redis` feature the store lives
on a Redis server (6.2 or later) or Valkey:

```toml
rda = { version = "0.1", features = ["redis"] }
```

```rust
use rda::store::Store;

let store = Store::redis("redis://redis.internal:6379").await?;
let client = Client::from_env()?.store(store.clone()) /* ... */;
```

`rediss://` URLs connect with TLS (rustls, checked against the system's
root certificates). Put a password in the URL
(`redis://user:password@host:6379/0`) and read it from a secret file,
not from source code; error messages never show the URL. For another
key prefix, connect the `RedisStore` yourself:

```rust
# let (url, clock): (String, std::sync::Arc<dyn rda_base::time::Clock>) = any();
use rda::redis::RedisStore;

let redis = RedisStore::builder(&url).prefix("my-bot:").connect().await?;
let store = Store::from_redis(redis, clock.clone());
```

With the `postgres` feature the store lives in a PostgreSQL database
(13 or later) instead:

```toml
rda = { version = "0.1", features = ["postgres"] }
```

```rust
let store = Store::postgres("postgres://bot:password@db.internal/bot").await?;
```

The store's tables are created in the schema `rda` when it connects,
and upgraded by later versions of RDA. Add `?sslmode=require` to the URL
to connect with TLS; the server's certificate is checked with the
operating system's verifier. For another schema or connection count,
connect the `PostgresStore` yourself:

```rust
# let (url, clock): (String, std::sync::Arc<dyn rda_base::time::Clock>) = any();
use rda::postgres::PostgresStore;

let postgres = PostgresStore::builder(&url)
    .schema("my_bot")
    .connections(8)
    .connect()
    .await?;
let store = Store::from_postgres(postgres.clone(), clock.clone());
```

A job can be added in the same transaction as your own writes, so it
exists exactly when they do; see
[jobs in your own transaction](jobs.md#jobs-in-your-own-postgres-transaction).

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
who holds a lease. The store also runs on a Redis Cluster; see
[Redis Cluster](#redis-cluster).

Things to know about Redis:

- **Use the same prefix** in every process of one bot, and a different
  one for each bot or environment that shares the server.
- **Restrict the account.** The store needs `EVALSHA`, `EVAL`, `TIME`,
  `PUBLISH`, `SUBSCRIBE` and the string, hash, list and sorted set
  commands on its prefix; an ACL user limited to `~my-bot:*`, the channel
  `&my-bot:queues` and those commands is enough.
- **New jobs wake the workers.** Adding a job publishes the queue's name
  on `<prefix>queues`, and every process with a job worker subscribes on
  one extra connection, so jobs run at once wherever they were enqueued.
  While that connection is down the workers poll (every 30 seconds by
  default) and it reconnects by itself.
- **Persistence and failover.** Jobs are only as durable as the server:
  turn on AOF (`appendonly yes`) if losing the last second of jobs
  matters. After a failover to a replica that missed the last writes, a
  lease can briefly have two holders; the fence of singleton tasks
  protects writes that check it.

### Redis Cluster

With the `redis-cluster` feature the store, the shared rate limits, the
cache projection and the event broker run on a Redis Cluster. Name a
few of its nodes, separated by commas, in a `redis+cluster://` URL
(`rediss+cluster://` for TLS); the store learns the rest of the cluster
from them and follows it when slots move or a replica takes over:

```toml
rda = { version = "0.1", features = ["redis-cluster"] }
```

```rust
let store = Store::redis("redis+cluster://10.0.0.1:6379,10.0.0.2:6379,10.0.0.3:6379").await?;
// or: RedisStore::cluster(["redis://10.0.0.1:6379", "redis://10.0.0.2:6379"])
```

The user, password and query of the URL apply to every node. A cluster
has only database 0, so a path such as `/15` is refused. `rda-proxy`
accepts the same URLs in `--redis` and its other Redis options. A plain
`redis://` URL that points at a cluster node fails at start-up with an
error that says to use `redis+cluster://`, instead of failing call by
call with redirections later.

How it fits a cluster:

- **Hash tags.** Each atomic script touches the keys of one hash tag,
  so it runs on one node: `{kv}` holds every key-value entry (and so the
  session records, the shard generation record, the session start
  ledger and fatal markers), and each lease (`{lease:<key>}`), queue
  (`{q:<queue>}`), identify bucket, guild of the cache projection
  (`{g<guild>}`) and broker partition (`{broker:<partition>}`) has its
  own, so those spread over the nodes. The keys are the same on one
  server and on a cluster: move data between them by copying the keys.
- **Batches.** Writes that are batched across slots (publishing events
  to several partitions, acknowledging them, the projection's channel
  index) are sent as one batch per slot, at the same time. They were
  never atomic, so nothing changes for the bot.
- **Pub/sub.** The job wake-ups use classic pub/sub, which a cluster
  passes to every node. The store subscribes on one of the nodes in the
  URL and moves to the next if it fails; meanwhile workers poll as
  usual. Every wake-up crosses the cluster bus, which is cheap at the
  rate jobs are added.
- **Broker reads.** No single blocking read may name streams in
  different slots, so a worker that holds several partitions reads each
  with its own non-blocking read, all at once, and waits between empty
  rounds: 10 ms at first, doubling up to 250 ms. After a quiet spell an
  event can therefore reach a worker up to a quarter of a second later
  than on one server; under load there is no wait. The proxy's shard
  command streams share one hash tag and are read with a blocking read
  as before.

Limits:

- All key-value entries live in the slot of `{kv}`, on one primary.
  Spreading them would give up their shared, atomic version counter.
  Size that node for your session records, settings and flow state.
- Scripts read the time of the node they run on: keep the nodes'
  clocks in sync (NTP), as you would for one server and its replicas.
- After a failover a lease can briefly have two holders, as with one
  server.

Things to know about Postgres:

- **Use the same schema** in every process of one bot, and a different
  one for each bot or environment that shares the database.
- **Rights.** The account needs `CREATE` on the database the first time
  (to create the schema) and on the schema for upgrades. To run with
  fewer rights, create the tables once with a privileged account and
  connect with `PostgresStoreBuilder::migrate(false)`.
- **Housekeeping.** Expired key-value rows stay until they are
  overwritten or purged; the jobs worker purges them now and then
  (`Store::purge_expired`), and completed jobs are deleted at once.
- **New jobs wake the workers.** Each store keeps one extra connection
  that `LISTEN`s on the channel `rda_queues`; a job added by any process
  (also in your own transaction, when it commits) wakes the workers at
  once. That connection needs a *session*: a pooler in transaction mode
  (PgBouncer's default) drops `LISTEN`, so point the store at the server
  or at a session-mode pool. While it is down the workers poll (every
  30 seconds by default) and it reconnects by itself.
- **IDENTIFY pacing is shared.** `Store::postgres` and
  `Store::from_postgres` pace IDENTIFY through the database (a row per
  identify bucket, timed by the server's clock), like Redis.
- **Failover.** After a failover to a replica that missed the last
  commits (asynchronous replication), a lease can briefly have two
  holders, as with Redis.

### Shard ranges

A bot with many shards can split them: each process runs a *shard range*
and the processes together run all shards. Give every process the same
total and its own part:

```rust
# let (url, ordinal): (String, u32) = any();
use rda::config::ShardRange;

// 64 shards, 16 per process; `ordinal` is 0..4 (a StatefulSet pod's
// number, for example).
let client = Client::from_env()?
    .store(Store::redis(&url).await?)
    .shards(ShardRange::from_ordinal(ordinal, 16, 64)?)
    // ...
    .build()?;
```

`ShardRange::new(16, 32, 64)` names a range directly, and
`RDA_SHARDS=16..32/64` (or `shards = "16..32/64"` in `rda.toml`, read by
`Config::load`) sets it without code changes.

- **Identify pacing is shared.** Discord lets a bot start one session
  per *identify bucket* every five seconds; a shard's bucket is its
  number modulo the bot's `max_concurrency` (1 for most bots, more for
  large bots). With a Redis or Postgres store the processes take turns
  through the store, so starting them all at once never exceeds the
  limit. Without one, pass a shared queue with `ClientBuilder::identify_queue`, or start
  the processes at least five seconds apart per bucket.
- **Ranges must own whole buckets.** A range starts at a multiple of
  `max_concurrency` and ends at one (or at the total); choose shards per
  process as a multiple of it. The client checks this at start-up, once
  it has read `max_concurrency` from Discord, and stops with an error
  otherwise.
- **One process per shard.** With
  [`persist_sessions`](#zero-downtime-deploys) on the shared store, each
  shard's session lease keeps a second process with an overlapping range
  waiting until the first one stops, and a rolling restart resumes the
  sessions instead of starting new ones. Without it, make sure the
  ranges never overlap.
- **Shard 0 is special.** Events without a server, such as direct
  messages and entitlements, arrive on shard 0 only, so only the process
  that runs shard 0 receives them.
- **Only one process needs to sync the commands.** By default each
  process syncs them at start-up; the sync only writes what changed, so
  this is harmless, but it repeats the same requests. With
  `.command_sync(CommandSyncPolicy::leader(store.lease("command-sync")))`
  only the process that takes the lease syncs, and the others skip the
  sync and read the command IDs the leader saved in the store. The lease
  belongs to one set of commands, so a deploy that changes them syncs at
  once; it is held for 10 minutes (`LeaderLease::ttl`). Deploy the same
  commands everywhere.
- **Session starts are counted per process.** Each process counts the
  starts its own shards use and sees the others' only when it reads
  `GET /gateway/bot` again (when the limit resets, every ten minutes and
  after a shard stopped for good). The reserve below is sized on the
  bot's whole shard count, which is what keeps the processes apart
  between those reads; start the processes one after another rather
  than all at the same moment when the limit is low. See
  [session starts](#session-starts).
- **Large bot sharding.** Once Discord moves a bot to large bot
  sharding, the total number of shards must be a multiple of the number
  Discord assigned (it is in the message about the move); otherwise
  every connection closes with code 4010. Declare it with
  `.shard_multiple(16)` and `build()` refuses a range whose total does
  not fit.
## Several processes: the REST proxy

Discord's rate limits are per bot and per IP address, not per process:
the global limit (50 requests per second unless Discord raised it) and
the buckets belong to the bot token, and the limit of 10,000 invalid
requests (401, 403, 429) per ten minutes belongs to the IP address. Two
processes with their own rate limiters each think they have the whole
allowance. `rda-proxy rest` owns these limits for every process: the bot
processes send their REST requests to it, and it forwards them to
Discord in order.

Start it next to the bots:

```sh
RDA_TOKEN_FILE=/run/secrets/bot-token rda-proxy rest
```

It listens on `127.0.0.1:8080` and serves `/healthz`, `/readyz` and
`/metrics` (Prometheus text) on `127.0.0.1:9090`; the data port has no
management endpoints. `rda-proxy rest --help` lists every option; each
can also be set with its `RDA_PROXY_*` variable:

| Option | Variable | Default |
|---|---|---|
| `--listen` | `RDA_PROXY_LISTEN` | `127.0.0.1:8080` |
| `--metrics-listen` | `RDA_PROXY_METRICS_LISTEN` | `127.0.0.1:9090` |
| `--secret-file` | `RDA_PROXY_SECRET_FILE` | none |
| `--tls-cert-file` | `RDA_PROXY_TLS_CERT_FILE` | none: the data port speaks plain HTTP |
| `--tls-key-file` | `RDA_PROXY_TLS_KEY_FILE` | none (the private key of `--tls-cert-file`) |
| `--tls-client-ca-file` | `RDA_PROXY_TLS_CLIENT_CA_FILE` | none: no client certificates are asked for |
| `--tokens-file` | `RDA_PROXY_TOKENS_FILE` | the token from `RDA_TOKEN`, `RDA_TOKEN_FILE` or `DISCORD_TOKEN` |
| `--global-limit` | `RDA_PROXY_GLOBAL_LIMIT` | 50 requests per second per bot |
| `--invalid-request-limit` | `RDA_PROXY_INVALID_REQUEST_LIMIT` | 10,000 per ten minutes |
| `--max-body-mib` | `RDA_PROXY_MAX_BODY_MIB` | 100 |
| `--shutdown-grace` | `RDA_PROXY_SHUTDOWN_GRACE` | 30 seconds |
| `--redis` | `RDA_PROXY_REDIS_URL` | none: the invalid request count is not shared |
| `--redis-file` | `RDA_PROXY_REDIS_URL_FILE` | none (a file with the Redis URL, for one with a password) |
| `--redis-counter` | `RDA_PROXY_REDIS_COUNTER` | `default` |
| `--redis-prefix` | `RDA_PROXY_REDIS_PREFIX` | `rda:` |
| `--cluster-size` | `RDA_PROXY_CLUSTER_SIZE` | none: buckets and the global limit stay in this proxy |
| `--redis-unavailable` | `RDA_PROXY_REDIS_UNAVAILABLE` | `local` (only with `--cluster-size`) |

Security rules, all on by default:

- **Only the bot tokens it is given.** The proxy forwards requests that
  carry one of its configured bot tokens (`--tokens-file` holds one per
  line, at most 64; lines starting with `#` are comments). A request
  without a token, with another token or with an OAuth2 bearer token is
  refused; the proxy never adds a token on its own.
- **A proxy secret or client certificates off loopback.** To listen on
  any other address, give it a secret with `--secret-file` (clients send
  it as `Proxy-Authorization: Bearer <secret>`), require client
  certificates with `--tls-client-ca-file` (see below), or both. With
  neither the proxy refuses to start (exit code 78). The secret is
  separate from the bot token, so leaking one does not leak the other.
- **Only Discord API routes.** Paths must start with `/api/v10` and match
  a route of Discord's API; anything else, including `..` segments and
  encoded slashes, is refused without reaching Discord.
- **Nothing secret in logs.** Logs name requests by their route template
  and bots by a short hash of the token (`bot=1a2b3c4d`).

Point each bot's `Http` client at the proxy and run the client with it:

```rust
# let (token, client): (Token, Client) = any();
# let (runtime, clock): (rda_rt::tokio::TokioRuntime, std::sync::Arc<dyn rda_base::time::Clock>) = any();
# let shutdown_signal = std::future::pending::<()>();
use rda_http::client::Http;
use rda_http::proxy::{ProxySecret, RestProxy};

let secret = ProxySecret::new(std::fs::read_to_string("/run/secrets/rda-proxy")?)?;
let (http, _limiter) = Http::builder(token.clone())
    .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10").secret(secret))
    .build(&runtime, clock)?;
client.run_with_http(http, shutdown_signal).await?;
```

The client then sends every request made with the bot token to the
proxy and does not rate limit them itself. Interaction responses
(callbacks and follow-ups) still go straight to Discord: they are exempt
from the global limit, and replies keep working while the proxy is down.
Requests with webhook or OAuth2 tokens go straight to Discord too.

When the proxy answers itself instead of Discord, its answer is marked
with an `X-Rda-Proxy` header and the client turns it into an error:
`HttpError::Proxy` for a refused secret or token (status 407, which,
unlike a 401 from Discord, never makes the client doubt the bot token),
an unknown route (404) or a proxy that is shutting down (503);
`HttpError::RateLimited` when the request would have waited longer than
its priority allows; `HttpError::InvalidRequestBrake` when the IP address
is close to the invalid request limit. When the proxy could not reach
Discord (502 or 504), the client retries idempotent requests as after a
network error. The proxy never retries on its own, so retries are not
multiplied.

On `SIGTERM` or Ctrl-C the proxy stops taking new requests (`/readyz`
turns 503), lets requests in flight finish for up to the shutdown grace
period, and exits.

Things to know:

- **Share the invalid request count per IP address.** The invalid
  request limit is per address. Proxies behind one address (for example
  several proxies behind one NAT gateway) add up their counts in Redis
  with `--redis` and the same `--redis-counter` name; proxies behind
  different addresses use different names. Each proxy brakes on the
  larger of its own and the shared count and re-reads the shared count
  every five seconds. If Redis cannot be reached at start-up the proxy
  exits with code 1; if it fails later, the proxy logs a warning and
  goes on with its own count. Without Redis, give each proxy a share of
  the limit with `--invalid-request-limit`.
- **Several proxies side by side.** One proxy is a single point of
  failure, and above some traffic one is not enough. For high
  availability run at least two proxies, all active; there is no
  active/standby mode, because a standby would have to relearn every
  bucket when it takes over, while active proxies already share them. A
  single proxy needs no Redis. Run several with
  `--redis` and `--cluster-size <N>` (the number of proxies) and put them
  behind one service: they then share each bot's buckets and global
  limit in Redis, so together they stay within what Discord allows one
  bot. Every request asks Redis once before it goes out and reports its
  response once (two small atomic Lua scripts, timed by the Redis
  server's clock): a route's bucket is learned from Discord's
  `X-RateLimit-Bucket` header by one request across all proxies, a
  bucket's remaining requests are taken atomically, and a 429 one proxy
  gets (a bucket's or the global one) holds the others' requests too.
  The invalid request count is shared as described above. All proxies
  must use the same Redis database, the same tokens and the same
  `--global-limit`. All keys of one bot share a hash tag, so Redis
  Cluster works.
- **When Redis fails in a cluster.** Asking an unreachable Redis can
  take seconds, so after a failed call a proxy stops asking for one
  second and uses its fallback, then tries again. With
  `--redis-unavailable local` (the default) each proxy goes on with
  `1/N` of the global limit and its own view of the buckets: all of
  them together still stay within the global limit, but a bucket may be
  overrun up to `N` times until Discord's 429s (which every proxy
  learns from) close it. With `refuse` the proxies answer `503` with
  `X-Rda-Proxy: unavailable` until Redis answers again. The metrics
  `rda_proxy_shared_limits_up`, `rda_proxy_shared_limit_waits_total` and
  `rda_proxy_shared_limit_errors_total` show the state; alert on the
  first being 0.
- **Plain HTTP carries the token.** Clients send the bot token to the
  proxy in each request; over plain `http://` it crosses that network
  unencrypted. Keep the proxy on loopback, or serve TLS (next section);
  the client warns about plain `http://` off loopback.
- **Container image.** `crates/rda-proxy/Dockerfile` builds a small
  image that runs as a non-root user; build it from the repository root
  with `docker build -f crates/rda-proxy/Dockerfile .` and start it with
  `--listen 0.0.0.0:8080` and a secret file.

### TLS and client certificates

`--tls-cert-file` and `--tls-key-file` (PEM: the certificate followed by
any intermediates, and its private key in PKCS#8, PKCS#1 or SEC1 form)
make the data port speak HTTPS; the management port stays plain HTTP on
loopback. `--tls-client-ca-file` (PEM, one or more CA certificates) adds
mutual TLS: every client must present a certificate one of those CAs
issued, or the handshake fails and the request never reaches the proxy.
Client certificates can replace the proxy secret, or be added to it.
Certificates usually come from a private CA (cert-manager, Vault, a
service mesh); the files are read once at start-up, so restart the proxy
to load renewed ones.

The client needs `https://` and the matching settings:

```rust
# let token: Token = any();
# let (runtime, clock): (rda_rt::tokio::TokioRuntime, std::sync::Arc<dyn rda_base::time::Clock>) = any();
use rda_http::proxy::{Identity, ProxyTls, RestProxy, TrustRoots};

let tls = ProxyTls::new()
    .trust(TrustRoots::from_pem(&std::fs::read("/run/certs/ca.pem")?)?)
    .identity(Identity::from_pem(
        &std::fs::read("/run/certs/bot.pem")?,
        &std::fs::read("/run/certs/bot-key.pem")?,
    )?);
let (http, _limiter) = Http::builder(token.clone())
    .rest_proxy(RestProxy::new("https://rest-proxy:8443/api/v10").tls(tls))
    .build(&runtime, clock)?;
```

`trust` replaces the operating system's certificate store for the proxy
only; requests that go straight to Discord (interaction responses) keep
it, and never present the client certificate. Building the client fails
when TLS settings come with an `http://` proxy URL.

## Several processes: the gateway proxy and workers

For large bots, the shards and the handlers can run in different
processes. `rda-proxy gateway` holds the gateway sessions and publishes
every event to Redis Streams; any number of *workers* run the bot's
handlers on those events. Workers can be restarted, scaled and deployed
without touching a gateway session, and a worker that crashes loses no
events.

```sh
RDA_TOKEN_FILE=/run/secrets/bot-token rda-proxy gateway \
    --redis redis://redis:6379 --intents 37377 --shards 0..16/16
```

A worker is an ordinary client with an event source instead of shards
(feature `broker` of `rda` for Redis, `nats` for NATS JetStream, `kafka`
for Kafka). The worker API (`rda::broker`, `ClientBuilder::source`) follows
the semver promise, and what workers and the gateway proxy write to the
broker and the store is covered like other stored data, so workers and
proxies of different 1.x releases work together during a rolling
upgrade.

```rust,ignore
use rda::broker::Broker;

Client::from_env()?
    .source(Broker::redis("redis://redis:6379").group("bot"))
    .on(on_message)
    .run()
    .await
```

How it works:

- **Partitions.** Events are split into partitions (256 by default) by
  guild, or by channel for DMs, or by shard for events of neither, such
  as `READY`. Each partition is one Redis stream. The workers of one
  consumer group split the partitions between them, so the events of a
  guild go to one worker at a time, in order. When a worker joins or
  leaves, partitions move after the current owner finishes what it was
  handling. A second consumer group receives every event again, for a
  separate application on the same events.
- **Delivery.** A worker acknowledges an event only after every handler
  is done with it. When a worker crashes, its partitions move to the
  others after the lease TTL (15 s), and the events it had not finished
  are delivered again; an event that failed three times goes to the
  partition's quarantine stream instead. An event whose acknowledgement
  could not be written (Redis was briefly unreachable) is read again
  from the worker's own pending list once Redis answers. A worker that
  cannot renew a partition's lease within 60% of its TTL stops reading
  that partition, so two workers never read it at once even while Redis
  is slow. Delivery is at least once:
  workers remember handled events for 15 minutes and skip copies, so a
  handler normally runs once per event, but make handlers that must
  never repeat idempotent.
- **No lost events.** The proxy completes an event only once Redis has
  stored it. On a graceful stop it saves its sessions with that point,
  and the next start resumes them: Discord replays what was not yet
  published. After a crash the proxy starts new sessions. Two proxies
  cannot run the same shard: each shard is leased in Redis.
- **Settings must match.** The proxy and every worker use the same
  Redis database and prefix (`--redis-prefix`, `RedisSource::prefix`),
  partition count (`--partitions`, `RedisSource::partitions`) and, when
  envelopes are signed, the same keys (`--mac-key-file`,
  `RedisSource::keys`). Signing (HMAC-SHA256) keeps a process that can
  write to Redis but does not know the key from injecting events.
- **Streams are bounded.** Each partition keeps about 10,000 events
  (`--stream-max-len`); an event older than that is dropped even if no
  worker read it, so keep workers running.

- **Gateway commands from workers.** `Client::set_presence`,
  `Client::request_members` and voice joins work on a worker: the
  command goes to the shard's command stream in Redis, and the proxy
  sends it on the shard within the connection's limit of 120 commands
  per minute. The call returns once Redis stored the command. The
  answer comes back as events: the chunks of a member request go to the
  worker that asked, even when another worker holds the guild; voice
  events go to the worker that holds the guild. Member requests and
  voice states that waited more than a minute (a proxy that was down)
  are dropped. The last presence is kept in Redis, so a shard that has
  to identify again shows it. Commands are signed with the envelope
  keys, and the proxy sends only presence updates, voice states and
  member requests. The commands fail as "shard not running" for the
  first moments after a worker starts, until it read the shard count
  the proxy publishes.
- **Warm caches.** The proxy keeps a minimal cache of what it
  published: each guild's structure (metadata, roles, channels,
  threads, emojis, stickers, stage instances, scheduled events) and the
  bot's own member, nothing personal beyond that. A worker that takes a
  partition over (at start, or when workers come and go) first loads
  the partition's guilds from every proxy's `GET /snapshot/{partition}`
  and only then reads the partition, so it knows guilds whose
  `GUILD_CREATE` another worker handled. Each cached guild carries the
  stream position of the last event applied to it, in the proxy and in
  the worker alike; events the snapshot already reflects are not
  applied to the worker's cache again, newer ones are, and handlers see
  every event once either way. Members beyond the bot refill from events
  and member requests. Give the worker every proxy's management address
  and the snapshot secret:

  ```rust,ignore
  Broker::redis("redis://redis:6379")
      .snapshots("http://gateway-0.gateway:9091")
      .snapshots("http://gateway-1.gateway:9091")
      .snapshot_secret(ProxySecret::new(std::fs::read_to_string(path)?)?)
  ```

  The snapshot holds every guild of the partition, so off loopback the
  proxy serves it only with `--snapshot-secret-file`
  (`RDA_PROXY_SNAPSHOT_SECRET_FILE`), checked against
  `Proxy-Authorization: Bearer <secret>`, or with client certificates
  (below); without either it answers `404` there and logs a warning at
  start. `--tls-cert-file`, `--tls-key-file` and `--tls-client-ca-file`
  work as for the REST proxy, but on the management port, and a client
  certificate is required for `/snapshot/{partition}` only: health
  checks and metric scrapes still connect without one (over HTTPS).
  With both a secret and a client CA, a snapshot needs both. Give the
  workers `https://` snapshot URLs and the CA and certificate with
  `.snapshot_tls(ProxyTls::new().trust(ca).identity(certificate))`
  (`rda_http::proxy::ProxyTls`, as for the REST proxy). A proxy that cannot be
  reached is asked three times over about two seconds, then the worker
  reads the partition without that proxy's guilds. A partition a worker
  gives up is dropped from its cache. On a graceful stop the proxy
  saves a snapshot of each shard's guilds with the session and resumes
  a session only together with it, since a resumed session gets no
  `GUILD_CREATE`.
- **Guilds removed while a shard was away.** `READY` goes to one
  partition, but it ends guilds in every partition (for example after
  the bot was removed while the shard was disconnected). Right after
  each `READY`, the proxy publishes the shard's guild list of every
  partition to that partition; workers apply it to their caches and
  drop the guilds it no longer names. Handlers never see these lists.
- **Cache projection.** With `--project-cache on` the proxy also writes
  every guild's metadata, guild channels, threads, roles, custom emojis
  and stickers to Redis after each event, with `--project-members <N>`
  up to `N` members per guild (including chunks workers requested), and
  with `--project-voice-states on` the voice states of users in voice
  channels. Workers whose partitions do not
  hold a guild, HTTP-mode replicas and services in other languages read
  it there instead of asking Discord, with
  `rda_redis::RedisCacheProjection` (or its keys directly: Discord's
  JSON in `<prefix>proj:{g<guild>}:meta` (field `guild`), `:channels`,
  `:threads`, `:roles`, `:emojis`, `:stickers`, `:members` and `:voice`,
  and channel-to-guild and thread-to-guild indexes in
  `<prefix>proj:channels` and `<prefix>proj:threads`). It is read-only for readers and lags the
  proxy by a round trip. Each guild stores the stream position of its
  last event and older writes are ignored; a guild whose write failed
  is deleted once Redis answers again (readers then fall back to REST);
  guilds expire `--projection-ttl` seconds (default a day) after their
  last event. Threads follow the local cache's rules: `THREAD_LIST_SYNC`
  replaces the active threads of the channels it names, archived threads
  stay until deleted, and the bot's own thread member is left out.
  Presences are not projected. Failed
  writes are counted in `rda_proxy_gateway_projection_failures_total`.
  Give the projection to a worker's client, and `ctx.resolve()` in its
  handlers looks values up along the chain local cache, projection,
  REST:

  ```rust,ignore
  use rda::redis::{RedisCacheProjection, RedisStore};

  let redis = RedisStore::builder(&url).prefix("rda:").connect().await?;
  let client = Client::from_env()?
      .source(broker)
      .external_store(RedisCacheProjection::new(redis))
      .commands(info)
      .build()?;

  // In a handler:
  let channel = ctx.resolve().channel(channel_id).await?;
  ```
- **Session starts.** The proxy counts the daily
  [session starts](#session-starts) of its shards like a bot does and
  exits with code 75 instead of digging into the reserve with many
  identifies at once (`--allow-mass-identify on` allows it). Resumed
  sessions take no start.
- **Interactions no worker read in time** (opt-in, Redis broker only).
  A worker that is down, restarting or far behind reads an interaction
  too late to answer it within Discord's 3 seconds, and the user sees
  "The application did not respond". With `--auto-defer-after 2s` (or
  `RDA_PROXY_AUTO_DEFER_AFTER`; 500ms to 2500ms, off by default) the
  proxy defers an interaction that no worker has read that long after
  it was published. It sends what the worker's own automatic defer
  would: a "thinking..." placeholder (type 5, ephemeral for
  `ephemeral` commands) for a command, a silent acknowledgement (type
  6) for a component or a modal submitted from one, and the worker
  fills it in once it gets there (its `reply` edits the placeholder,
  its `update` edits the message). The callback carries the
  interaction token only, never the bot token.
  - *Who answers.* Before any initial response, the proxy and the
    worker take the interaction's claim in Redis (`SET NX`, kept 15
    minutes). Whoever is first answers; the other side knows from the
    claim what was sent, so the two never both answer. Workers on
    `Broker::redis` do this on their own. A worker that lost its claim
    counts it in `rda_interaction_claims_lost_total`.
  - *When the defer fails.* The proxy's claim says "being sent" until
    its defer completes. Once Discord accepted the defer, the proxy
    confirms the claim; when Discord refused it (for example because
    the interaction expired) or the request did not get through, the
    proxy releases the claim again, deleting it only if it still holds
    the proxy's own value. A worker that gets there in time then sends
    the initial response itself, as if the proxy had never been
    involved. A worker that finds the claim still being sent waits for
    it to be confirmed or released (at most 3 seconds) and goes on
    accordingly.
  - *What is never deferred.* The workers publish which commands,
    components and modals the proxy may defer, from their `defer` and
    `ephemeral` settings. Commands and components with `defer = off`
    (use it for handlers that open a modal), groups whose subcommands
    set their own settings, autocomplete (it cannot be deferred), in-memory
    Views, collectors' custom IDs and handlers that are not a router are
    never deferred by the proxy. Without a registry (no worker ran
    for five minutes) nothing is deferred.
  - *Read means delivered.* An interaction counts as read once a
    worker's consumer took its stream entry, whether or not the handler
    has started; from then on the worker's own automatic defer applies.
    NATS and Kafka do not tell the proxy that cheaply, so the flag is
    refused with them.
  - *Metrics.* `rda_proxy_gateway_auto_defer_total{outcome}` counts
    `sent`, `failed` (the claim was released for the workers), `read`
    (a worker read it in time), `answered` (a
    worker answered first), `late` (no decision in time, or Redis
    failed), `skipped` (not in the registry, or `defer = off`) and
    `dropped` (more than 4096 waiting).
  - *Limits.* If Redis fails after the proxy claimed an interaction,
    so that the claim can be neither confirmed nor released, a worker
    that finds it waits 3 seconds and then takes the interaction as
    deferred; if the defer had in fact failed, the worker's first
    answer fails like any answer to an expired interaction. A defer
    whose request failed in transit may still have reached Discord; a
    worker that then answers is told the interaction was already
    acknowledged. If Redis does not answer a worker's claim within half
    a second, the worker answers without it.
- **Health and metrics.** The proxy serves `/healthz`, `/readyz` and
  `/metrics` on `--metrics-listen` (default `127.0.0.1:9091`).
  `/healthz` answers as long as the process runs; `/readyz` once every
  shard of its range has a session, and no longer while it shuts down.
  Use `/healthz` as the liveness probe, so a Discord outage does not get
  the proxy restarted.

What workers cannot do: their cache holds only what their partitions
carry. Voice events go to the worker that holds the guild, so drive
voice from that worker (it is the one that receives the guild's
interactions and commands anyway). Interactions work as usual; REST goes to
Discord or the [REST proxy](#several-processes-the-rest-proxy). Redis
Cluster is not supported by the broker yet. `rda-proxy gateway --help`
lists every option; each has an `RDA_PROXY_*` variable. It exits with 0
after a clean shutdown, 1 when it failed, 2 for a wrong command line, 75
when the session start limit does not allow its shards to start before
it resets, and 78 for a wrong setting.

### Choosing a broker

The events can travel over Redis Streams (the default), NATS JetStream
or Apache Kafka (or Redpanda). All three behave the same towards
handlers: partitions, order per
guild, at-least-once delivery, redelivery after a crash, quarantine
after three failed deliveries, signed envelopes and gateway commands.

| | Redis Streams | NATS JetStream | Kafka |
|---|---|---|---|
| Worker | `Broker::redis(url)` (feature `broker`) | `Broker::nats(url, &store)` (feature `nats`) | `Broker::kafka(brokers, &store)` (feature `kafka`) |
| Proxy | `--redis` only | `--broker nats://...` (or `--broker-file`), plus `--redis` | `--broker kafka://host:9092,...` (or `--broker-file`), plus `--redis` |
| Events stored in | one Redis stream per partition | three JetStream streams (`RDA_EVENTS`, `RDA_QUARANTINE`, `RDA_COMMANDS`) | three topics (`rda.events`, `rda.quarantine`, `rda.commands`) |
| Republished events | dropped by the workers' dedup records | dropped by JetStream (`Nats-Msg-Id`, 2-minute window) | stored twice, dropped by the workers' recent-event window |
| Progress kept in | the consumer group's pending lists | the store, per group and partition | the store, per group and partition |
| Good for | bots that already run Redis | high event rates, clustered and replicated storage | teams that already run Kafka |

The NATS and Kafka brokers still need a shared store for coordination: partition
leases, each group's progress, the member list, the shard count and the
last presence of each shard. The proxy keeps them in its Redis (with its
sessions and identify queue); give workers a `Store` on the same Redis
and prefix:

```rust,ignore
use rda::broker::Broker;
use rda::store::Store;

let store = Store::redis("redis://redis:6379").await?;
Client::from_env()?
    .store(store.clone())
    .source(Broker::nats("nats://nats:4222", &store).group("bot"))
    .run()
    .await
```

```sh
rda-proxy gateway --redis redis://redis:6379 \
    --broker nats://nats:4222 --intents 37377 --shards 0..16/16
```

The streams are created on first connect (file storage, one replica;
create them yourself with more replicas, or use
`Broker::nats_with(NatsLog::builder(url).replicas(3), &store)` from the
first process that starts). `--nats-stream`/`--nats-subject` (and
`NatsLog::builder(..).stream(..).subject(..)`) change the names, so
several bots share a NATS account; `--nats-creds-file` authenticates
with a `.creds` file. Each partition keeps `--stream-max-len` events.
Workers read each partition with an ordered consumer from the group's
committed offset; nothing is acknowledged to JetStream, so the streams
need no durable consumers. Restrict the NATS accounts as for Redis: the
proxy publishes to `rda.events.>` and reads `rda.commands.>`, workers
read `rda.events.>` and publish to `rda.commands.>` and
`rda.quarantine.>`.

**Kafka** works the same way, through a pure-Rust client (no
librdkafka):

```rust,ignore
Client::from_env()?
    .store(store.clone())
    .source(Broker::kafka(["kafka-0:9092", "kafka-1:9092"], &store).group("bot"))
    .run()
    .await
```

```sh
rda-proxy gateway --redis redis://redis:6379 \
    --broker kafka://kafka-0:9092,kafka-1:9092 --intents 37377 --shards 0..16/16
```

The topics are created on first connect, the events and quarantine
topics with `--partitions` Kafka partitions (one per broker partition)
and the commands topic with 16, using the server's default replication
factor of one and its default retention; create them yourself with
more replicas, or set `retention.ms`/`retention.bytes` on them, for how
far workers may fall behind (`--stream-max-len` does not apply).
`--kafka-prefix` changes the topic names. Authentication is SASL
SCRAM (or `PLAIN` with `--kafka-sasl plain`) with the user in the URL,
`kafka://user:password@host:9092` (put it in `--broker-file`). TLS is
not available yet: keep Kafka on a private network. Consumer groups
and offsets of Kafka itself are not used; workers keep their progress
in the store like the NATS broker.

The NATS and Kafka conformance tests run against a server when
`RDA_TEST_NATS_URL` or `RDA_TEST_KAFKA_BROKERS` is set; without one they
are skipped.

## Session starts

Every IDENTIFY (a new session; resuming one is free) uses one of the
bot's daily session starts: 1,000 a day for most bots, more for large
bots. When they run out, Discord ends every session of the bot and
resets its token. The client therefore counts them:

- It reads `session_start_limit` from `GET /gateway/bot` at start-up,
  counts every IDENTIFY its shards send (at start-up, after Discord
  invalidated a session, and for a new generation of shards when it
  [reshards](#resharding)), and reads the limit again when it resets,
  every ten minutes, and after a shard stopped for good. All shards of a
  process share one count and one read at a time.
- It keeps a reserve of `max(5, 2% of the shard count)` starts for
  single shards that must start a new session
  (`ClientBuilder::session_start_reserve(n)` sets another size).
  Several shards starting sessions at once (start-up, a new generation,
  or every shard after an outage) may not dig into it: the client checks
  start-up and a new generation before any shard connects, and a shard
  that would take a start below the reserve while others identify stops
  the client. `run` then returns an error that says when the limit
  resets, and `rda_fatal_state{reason="session_starts_exhausted"}` is
  set.
- A single shard with no start left at all waits, offline, until the
  limit resets, and then identifies.

`ClientBuilder::allow_mass_identify()` lets a deployment use the reserve
anyway, down to the last start; use it only when you know the limit
will last, for example right after it reset. `rda_gateway_session_starts_remaining`
shows the count; alert well before it reaches the reserve.

With a store that several processes share (Redis or PostgreSQL), the
processes of one bot share one count too. Each process writes every
answer of `GET /gateway/bot` it reads into the store, reads the shared
count before one of its shards takes a start and before it checks a
start-up or a new generation, and takes every start of its own from the
shared count as well. A process therefore sees the starts of the other
processes at once, not only when it next reads the limit. The shared
count is one entry (`rda:session-starts`) that expires a day after the
limit resets. When the store cannot be reached, each process goes on
with its own count and logs a warning; the store never keeps a shard
from identifying. Two processes may still read the same count a moment
before both take a start from it, which the reserve covers.

Without a shared store, raise the reserve with
`ClientBuilder::session_start_reserve(n)` when several processes run
shard ranges of one bot and may start at the same moment: each counts
only its own starts until it reads the limit again, so they can see the
full count at once. A reserve of 0 lets every start be used, like
`allow_mass_identify()`. The size stays when the client
[reshards](#resharding).

A bot whose `#[rda::main]` returns this error exits with code 75
(`EX_TEMPFAIL`), not 78: the setup is fine and a start after the reset
works. An orchestrator that restarts at once only meets the same error
again; let it back off, or alert on the exit code.

`rda-proxy gateway` counts the starts of its shards the same way (from
its own `GET /gateway/bot`; not with `--gateway-url`, which skips that
request), shares the count with the bot's other processes through its
Redis store like a client with a shared store, refuses to start a shard
range whose identifies would use the reserve, and stops when a shard
does. It then exits with code 75. Its
`--allow-mass-identify on` (`RDA_PROXY_ALLOW_MASS_IDENTIFY`) and
`--session-start-reserve <N>` (`RDA_PROXY_SESSION_START_RESERVE`) do what
the two builder methods do, and its `/metrics` shows
`rda_gateway_session_starts_remaining`.

## Errors at start-up

`run` returns an error, instead of retrying forever, when:

- the token is rejected (reset it in the Developer Portal),
- a privileged intent the bot asks for is not enabled in the Developer
  Portal (the message names it),
- command sync fails, for example because of the removal guard above,
- a gateway connection stops for good, for example after the token was
  reset while the bot was running,
- starting the shards would use the reserve of the daily
  [session starts](#session-starts) (the message says when they reset).

### Restart loops

An orchestrator restarts a bot that exits, and a bot with a revoked token
would then reconnect again and again. With a durable store
(`ClientBuilder::store`, for example on Redis), the client remembers
such errors: when a run stops with a configuration error (a rejected
token, privileged intents the application may not use (found before
connecting, or by a gateway close with 4014), a gateway connection closed
for good with code 4004 or 4010 to 4013 for a bad token or shard setting,
a refused proxy secret),
the next start with the same token, intents and
shard range waits before it contacts Discord. The wait is 1 minute,
doubles with each such error in a row up to 30 minutes, and counts from
the failure in the store's time, so a restart does not shorten it.
While it waits, the bot's `/healthz` passes (restarting would only start
the wait over) and `/readyz` fails with the state `fatal` and the last
reason. Changing the intents or the shard range, or using another token,
starts at once; the record is deleted once a run is fully ready and
expires after a day. Once you fixed the cause, `rda fatal clear` (see
[the CLI](cli.md#rda-fatal-the-crash-loop-marker)) deletes it by hand so
the next start connects at once; `rda fatal status` shows it. Exceeding
the session start reserve is not such an error: it exits with code 75
and is not delayed.

`rda-proxy gateway` keeps the same record in its Redis, under the same
key, so a proxy and the bot's workers or clients with the same token and
key prefix see each other's. A proxy that exits with code 78 (a rejected
token, including a 401 from `GET /gateway/bot`, a gateway close with
4004, 4010, 4012, 4013 or 4014, or 4011 when it cannot
[reshard](#resharding-across-processes), for example with
`--gateway-url`) writes it; the next start with the same token,
`--intents` and `--shards` waits before it contacts Discord, logs what
went wrong and what to fix, and answers `/healthz` with
`fatal: <reason>` (status 200) while `/readyz` fails. In coordinated
mode a 4011 starts a reshard instead and writes nothing. The record is
deleted once every shard of a run has a session. After fixing the cause,
run `rda-proxy fatal clear` with the proxy's options or `RDA_PROXY_*`
variables (for example `kubectl exec` into the pod) to delete it so the
next start connects at once; `rda-proxy fatal status` shows it. Both
contact only Redis.

Temporary problems (network errors, Discord restarting a gateway
connection, rate limits) are handled inside the client: it reconnects and
resumes the session, and it waits out rate limits before sending.

A shard whose connection keeps failing the same way (five times in ten
minutes, or three times for a close code RDA does not know) does not
stop the bot either. It uses its *reconnect budget* up: it logs an error
naming the last failure, counts
`rda_gateway_reconnect_budget_exhausted_total{shard}`, reports the shard
as `backing_off` with the degraded mode `reconnect_budget_exhausted` in
the [health](#the-bots-metrics-endpoint), stays offline for 30 minutes,
and then starts over with a new session. Every new session still waits
for the identify queue and the [session starts](#session-starts), so
the loop never spends them quickly. Look at the network between the bot
and Discord (proxies, firewalls, DNS) and at Discord's status page.

### REST outages and circuit breakers

When part of Discord's API has an outage, requests fail slowly: each
waits for a timeout or a server error, and reads are tried up to three
times. Retries are capped for the whole client: within ten seconds at
most a tenth of the requests sent, and at least five per second, so
they never multiply the load on a struggling API. To keep a bot
responsive, the REST client has circuit breakers
for five groups of routes (`messages`, `members`, `guild-admin`,
`webhooks`, `other`) and for the host it sends to (`discord.com`, or
`proxy` with a [REST proxy](#several-processes-the-rest-proxy)):

- When at least 20 requests of a group were sent in the last 30 seconds
  and half of them failed on Discord's side (a `5xx` status, a timeout or
  a connection error), its breaker opens. Requests of the group then fail
  at once with `HttpError::CircuitOpen` (with a `retry_after`) instead of
  being sent, and failed requests are no longer retried.
- After 15 seconds, one request goes out as a probe. If Discord answers
  it, the breaker closes; if it fails, the breaker stays open twice as
  long, up to five minutes.
- Rate limits (`429`) and client errors (`4xx`) never open a breaker.
  Interaction responses never pass one: they are always attempted.
- When the host's breaker or all five groups' breakers are open, the
  bot's health reports the `gateway_only` degraded mode (also in
  `rda_degraded_mode{mode="gateway_only"}`): events still arrive, but
  REST calls fail. The bot stays ready, since restarting it would not
  help.
- While the bot is gateway-only, its replies are held back instead of
  failing at once: sending a message (`POST
  /channels/{channel_id}/messages`), editing one (`PATCH
  /channels/{channel_id}/messages/{message_id}`) and adding or removing
  its own reaction (`PUT`/`DELETE
  .../reactions/{emoji_name}/@me`) wait for the breakers to close. Each
  waits at most its `max_wait` (10 seconds for a handler's request by
  default) and never more than 30 seconds, and at most 1,000 requests
  wait at a time; past either limit the request fails with
  `HttpError::CircuitOpen`. As soon as a probe succeeds, the waiting
  requests go out. Webhook messages, every other route and requests
  whose own group alone is open still fail at once. The waiting requests
  are the `rda_rest_gateway_only_queued` gauge; those given up count in
  `rda_rest_gateway_only_dropped_total{reason}` (`expired`,
  `queue_full`). If drops keep rising during an outage, the bot is
  answering more than it can hold; the users see no reply.
- Downloads from Discord's CDN (`Http::download`, attachment helpers)
  have a breaker of their own, `cdn`, under the same rules. A CDN outage
  never stops API requests, and an API outage never stops downloads or
  counts toward `gateway_only`.
- The state of every breaker is the `rda_rest_circuit_state{class}`
  metric (0 closed, 1 half-open, 2 open) and `Http::circuit_state`.

A second breaker protects the invalid request limit (Discord bans the
IP address after 10,000 responses of 401, 403 or 429 in ten minutes): a
guild that answers `403 Forbidden` ten times within a minute, usually
because the bot lost a permission there, gets no requests but
interaction responses for five minutes. They fail with
`HttpError::GuildForbidden` instead.

Breakers are on by default; `HttpBuilder::circuit_breakers(false)` turns
both kinds off.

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

## Traces and OpenTelemetry

Every event dispatch and interaction handler runs in a trace. The
`event.dispatch` and `handler` spans record its ID as `trace_id`, so
every log line of one piece of work, including those of your own code
and of the REST requests it makes, carries the same ID. The error
reference a user sees ("Something went wrong (ref `4bf92f`).") is
the first six hex digits of that trace ID: search the logs for
`trace_id=4bf92f` to find what happened.

The trace crosses processes in a split deployment, as a W3C
`traceparent`:

- `rda-proxy gateway` starts a trace for every event it receives (its
  `gateway.receive` span) and puts it in the event's envelope. The NATS
  and Kafka brokers also carry it as a `traceparent` message header, and
  the Redis broker as a `traceparent` field of the stream entry, for
  tools that read the stream; workers take it from there and fall back
  to the envelope's copy.
- A worker continues that trace: its `event.dispatch` or `handler` span
  is a child of the proxy's.
- A REST request a handler makes through `rda-proxy rest` sends the
  trace in a `traceparent` header, and the proxy logs it as `trace_id` on
  its `proxy.request` span. The header is never forwarded to Discord.

This works without any OpenTelemetry dependency. With the `otel-033`
feature, `Telemetry::otlp` also exports metrics, spans and logs to an
OpenTelemetry collector over OTLP/HTTP (protobuf), through RDA's own HTTP
client and TLS settings:

```rust
use rda::telemetry::{self, Telemetry};

telemetry::init_with(
    Telemetry::json()
        .otlp("http://otel-collector:4318")
        .service_name("music-bot")
        .resource_attribute("deployment.environment", "production"),
)?;
// ... build and run the client ...
telemetry::shutdown(); // send what is left before the process exits
```

`telemetry::init()` does the same from the standard
`OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME`, `OTEL_TRACES_SAMPLER`,
`OTEL_TRACES_SAMPLER_ARG`, `OTEL_TRACES_EXPORTER`,
`OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` and
`OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` variables. The three exporter
variables accept `otlp` (the default) or `none`, which turns that
signal's export off; any other value (`console`, `zipkin`,
`prometheus`, ...) makes `init` fail with an error naming the variable.

- Metrics: the `rda_*` catalog, every 60 seconds, to
  `{endpoint}/v1/metrics`. A client built after `init_with` sends them on
  its own (besides serving `/metrics`); `.otlp_metrics(false)` or
  `OTEL_METRICS_EXPORTER=none` turns this off when Prometheus scrapes the
  bot instead.
- Spans: to `{endpoint}/v1/traces`, the spans `DEFAULT_TRACE_FILTER`
  passes (event dispatch, handlers, REST requests and your own INFO
  spans). Change it with `.trace_filter("warn,rda=debug,my_bot=info")`,
  independently of the log filter, or turn span export off with
  `.otlp_traces(false)` or `OTEL_TRACES_EXPORTER=none`. The exported trace IDs are the ones the log
  lines and error references show.
- Logs: to `{endpoint}/v1/logs` (or the full URL in
  `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` / `.otlp_logs_endpoint(...)`), every
  event the log filter passes, as an OTLP log record with its message,
  level, target and fields. An event inside an exported span carries the
  span's trace and span ID, so the backend (Loki, Elasticsearch, ...)
  links it to the trace. Records go out in batches (the standard
  `OTEL_BLRP_SCHEDULE_DELAY`, `OTEL_BLRP_MAX_QUEUE_SIZE`,
  `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` and `OTEL_BLRP_EXPORT_TIMEOUT`
  variables tune them) and on `telemetry::shutdown()`. Turn log export
  off with `.otlp_logs(false)` or `OTEL_LOGS_EXPORTER=none` when a log
  shipper already collects standard error; the log lines are written
  either way.

### Sampling

By default every trace is exported. To export a share of the traffic,
choose a sampler:

```rust
use rda::telemetry::{self, Sampler, Telemetry};

telemetry::init_with(
    Telemetry::json()
        .otlp("http://otel-collector:4318")
        .sampler(Sampler::parent_based_ratio(0.1)),
)?;
```

or set the standard variables, `OTEL_TRACES_SAMPLER=parentbased_traceidratio`
and `OTEL_TRACES_SAMPLER_ARG=0.1`. The supported values are `always_on`,
`always_off`, `traceidratio`, `parentbased_always_on` (the default),
`parentbased_always_off` and `parentbased_traceidratio`; the ratio is a
number from 0 to 1 (1 when unset). Any other value, including the remote
samplers `jaeger_remote` and `xray`, is refused at start-up rather than
silently replaced by the default.

A parent-based sampler decides only for traces that start in its own
process and follows the sampled flag of a `traceparent` it continues. In
a split deployment, set the ratio on `rda-proxy gateway`, where every
event's trace starts, and keep the workers on the default: they then
export exactly the traces the proxy sampled, with no partial traces. A
bot in one process samples its own events. A trace that is not sampled
keeps its IDs in log lines and error references; only its spans are not
exported.

### Export from the proxies

`rda-proxy rest` and `rda-proxy gateway` export their spans, metrics and
logs too, with `--otlp-endpoint` or the same `OTEL_EXPORTER_OTLP_ENDPOINT`
variable; the one endpoint turns on all three signals:

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://otel-collector:4318 \
OTEL_TRACES_SAMPLER=parentbased_traceidratio OTEL_TRACES_SAMPLER_ARG=0.1 \
  rda-proxy gateway --redis redis://redis:6379
```

- `rda-proxy gateway` exports one `gateway.receive` span per event it
  publishes, with the shard, event name and sequence number. Its IDs are
  the envelope's `traceparent`, so a worker's `event.dispatch` and
  `handler` spans appear below it in the tracing backend.
- `rda-proxy rest` exports a `proxy.request` span per forwarded request,
  below the `rest.request` span of the client that sent it.
- `OTEL_SERVICE_NAME` names the service (default `rda-proxy-gateway` and
  `rda-proxy-rest`); `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG`
  choose the sampler as above.
- Metrics: everything the proxy serves on its metrics port's `/metrics`
  (the shard metrics and the `rda_proxy_*` series of the gateway proxy,
  the REST and `rda_proxy_*` series of the REST proxy), under the same
  names and labels, every 60 seconds to `{endpoint}/v1/metrics`
  (`OTEL_METRIC_EXPORT_INTERVAL`, in milliseconds, changes the interval).
  `/metrics` keeps serving them; scrape one or the other, not both into
  the same Prometheus, or each value is stored twice.
- Logs: the log lines (the same `RUST_LOG` filter) as OTLP log records
  to `{endpoint}/v1/logs`, each written inside a `gateway.receive` or
  `proxy.request` span carrying that span's trace and span ID.
  `OTEL_LOGS_EXPORTER=none` turns log export off (when a log shipper
  already collects standard error), and `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`
  sends the records to another full URL.
- `OTEL_TRACES_EXPORTER=none` and `OTEL_METRICS_EXPORTER=none` turn span
  and metric export off the same way, for example metrics when
  Prometheus scrapes `/metrics` instead; the endpoint then serves the
  remaining signals.
- A wrong endpoint, sampler or `OTEL_TRACES_EXPORTER`,
  `OTEL_METRICS_EXPORTER` or `OTEL_LOGS_EXPORTER` value stops the
  proxy at start-up with exit code 78. The spans, metric values and log
  records left are sent when the proxy shuts down.
- The OpenTelemetry support is the binary's default `otel-033` feature;
  a proxy built without it refuses `--otlp-endpoint`.

### Process-wide setup

OTLP export is process-wide like the log subscriber: `init_with`
installs the OpenTelemetry global meter and tracer providers and the
W3C trace context propagator, and nothing else in RDA installs global
state. A client flushes the export when it shuts down.

`deploy/otel/collector.yaml` is a starting point for a collector that
serves the metrics to Prometheus, sends the spans to Tempo or Jaeger and
the log records to Loki.

## Metrics and dashboards

RDA names what it measures with stable metric names, listed in
`rda_base::metrics` (`CATALOG` holds all of them with their type and
labels): `rda_gateway_shard_status{shard,state}`,
`rda_rest_requests_total{route,method,status}`, `rda_jobs_dead{queue}`
and so on. Renaming one is a breaking change, so dashboards and alerts
built on them keep working across minor versions. Labels are kept to low
cardinality: shard numbers and route templates, never guild or user IDs.

### The bot's `/metrics` endpoint

Every client records its metrics as it runs, in a registry it owns
(`client.metrics()`), and the health server
(`ClientBuilder::health_server`, which also answers the `/healthz` and
`/readyz` probes) serves them in the Prometheus text format on
`/metrics`:

```rust
let client = Client::from_env()?
    .health_server(([127, 0, 0, 1], 9100))
    .build()?;
```

On a loopback address `/metrics` is always served. On any other address
it is not (the server answers `404` and logs a warning at start-up),
because the metrics describe the bot's traffic in detail; allow it with
`.metrics_public()` when Prometheus reaches the bot over a private
network only, such as a pod IP in Kubernetes:

```rust
let client = Client::from_env()?
    .health_server(([0, 0, 0, 0], 9100))
    .metrics_public()
    .build()?;
```

Keep that port unreachable from the internet. `client.metrics_text()`
returns the same text, for serving it from your own HTTP server instead.

What the bot exports, and where each value comes from:

| Area | Metrics | Recorded |
|---|---|---|
| Shards | `rda_gateway_shard_status{shard,state}` | from the client's health on each scrape |
| | `rda_gateway_latency_seconds{shard}` | on each acknowledged heartbeat |
| | `rda_gateway_reconnects_total{shard,code,kind}`, `rda_gateway_zombie_total{shard}`, `rda_gateway_reconnect_budget_exhausted_total{shard}` | when a connection ends |
| | `rda_gateway_session_lease_lost_total{shard,reason}` | when a shard with a persisted session loses its lease and stops |
| | `rda_gateway_events_total{event}` | per dispatch Discord sends |
| | `rda_gateway_oversized_total{event}` | per gateway message dropped for being larger than the message limit (`event` is `unknown` for compressed messages, whose contents are not kept); the event is lost |
| | `rda_gateway_guild_oversized_repeated_total{shard}` | once each time a guild's `GUILD_CREATE` is lost (too large, or did not parse) for the third time in a row; the count is per guild across all the process's shards and survives a reshard, and `shard` is the shard of the third loss. The guild is fetched over REST each time and stays `Partial` |
| | `rda_gateway_session_starts_remaining` | from `GET /gateway/bot`, then on every IDENTIFY and refresh |
| | `rda_gateway_shard_generation` | the shard generation the process serves, when it reshards together with other processes; set at start-up (generation above 0) and at every cut-over |
| | `rda_gateway_reshards_total{outcome}` | resharding across processes: `requested` (this process asked for a new generation), `cut_over`, `aborted` (a generation it prepared was given up) |
| Process | `rda_build_info{version,features}`, `rda_fatal_state{reason}`, `rda_degraded_mode{mode}`, `rda_clock_skew_seconds` | at start-up, on a fatal stop, on each scrape |
| REST | `rda_rest_requests_total{route,method,status}`, `rda_rest_request_duration_seconds{route}`, `rda_rest_ratelimit_wait_seconds{priority}`, `rda_rest_429_total{scope}`, `rda_cloudflare_ban_total`, `rda_rest_retries_total`, `rda_rest_timeouts_total` | per request |
| | `rda_rest_invalid_requests_window` | on each scrape |
| | `rda_rest_coalesced_total{route}` | per `GET` that joined an identical one already in flight instead of being sent |
| | `rda_rest_circuit_state{class}` | when a [circuit breaker](#rest-outages-and-circuit-breakers) changes state |
| | `rda_rest_gateway_only_queued`, `rda_rest_gateway_only_dropped_total{reason}` | when a message send, edit or reaction starts or stops [waiting for the breakers](#rest-outages-and-circuit-breakers) while the bot is gateway-only, and per one given up (`expired`, `queue_full`) |
| Executor | `rda_executor_active_keys` | on each scrape |
| | `rda_executor_key_queue_depth` | per event queued: how many events its key (channel, guild, member) then has waiting, the new one included |
| | `rda_executor_key_stuck_total` | per event handler that held its key longer than 3 seconds, so the key's later events waited; move slow work into a task of its own |
| | `rda_rest_dry_run_blocked_total{method}` | per request a [dry run](debugging.md#dry-runs) refused |
| Tooling | `rda_dry_run`, `rda_recording_active`, `rda_recording_dropped_total` | at start-up and on each scrape |
| Handlers | `rda_handler_duration_seconds{handler}`, `rda_handler_errors_total{handler,kind}`, `rda_handler_panics_total{handler}`, `rda_events_unknown_total`, `rda_events_parse_failed_total{event}` | per handler run or event |
| | `rda_handler_circuit_open{handler}` | `1` when an interaction handler's panic breaker opens (20 panics within a minute), `0` once its cooldown is over; read again on each scrape. Only handlers whose breaker opened have a series |
| Payload drift | `rda_model_missing_field_total{type,field}` | per field a received message, guild, channel, member, user, role, emoji or sticker lacked although RDA expects it; the object was kept with the field at its default (empty, zero, `false`) |
| | `rda_model_elements_degraded_total{type,reason}` | per list element that did not parse and was left out, keeping the rest of the payload (`dropped`), per enum value this version does not know (`unknown_value`) and per object shape it does not know (`unknown_variant`). Counted for every gateway event and REST response the bot parses; `type` is the model type's Rust name. Rising counts mean Discord changed something: update RDA |
| Interactions | `rda_interaction_ack_latency_seconds{kind}`, `rda_interactions_expired_total`, `rda_interaction_callback_failures_total`, `rda_interactions_autodeferred_total`, `rda_interaction_claims_lost_total` | per interaction |
| Jobs | `rda_jobs_enqueued_total{kind}` | per enqueue that saved a job |
| | `rda_jobs_claimed_total{queue}`, `rda_jobs_finished_total{kind,outcome}`, `rda_job_lease_lost_total{kind}` | as workers run jobs |
| | `rda_job_schedule_lag_seconds{queue}` | per claimed job: how long after it became due it was picked up, on the store's clock |
| | `rda_job_duration_seconds{kind}`, `rda_job_attempts{kind}` | per run that ended, and once per job when it completes or moves to the dead set: how many attempts it used |
| | `rda_jobs_due{queue}`, `rda_jobs_running{queue}`, `rda_jobs_dead{queue}` | from the store on each scrape |
| | `rda_jobs_catch_up{queue}` | `1` while a worker of the queue is behind and catching up at a paced rate, `0` once it has caught up |
| Tasks | `rda_task_runs_total{task,outcome}`, `rda_task_overruns_total{task}` | per run or tick |
| Voice | `rda_voice_dave_transitions_total`, `rda_voice_dave_failures_total{kind}`, `rda_voice_dave_required_total` | per DAVE transition executed; per failure (`encrypt`, `decrypt`, `commit`, `transition`, `recovery`); per connection refused with close code 4017 |
| Cache | `rda_cache_entities{resource}`; with the `memstats` feature `rda_cache_bytes_estimate{resource}` | on each scrape |
| | `rda_cache_guilds{state}` | on each scrape: the cached guilds in each [state](events.md#cache-states-and-repairs) (`loading`, `ready`, `stale`, `suspect`, `unavailable`, `partial`) |
| | `rda_cache_evictions_total{resource}` | brought up to date on each scrape: entities the cache's sweepers removed and messages its byte budget or per-channel limit pushed out; removals that follow a Discord event are not counted |
| | `rda_cache_refresh_total{outcome}` | per REST refresh of a [suspect guild](events.md#cache-states-and-repairs) (`fetched`, `failed`, or `gone` when the bot is no longer in the guild and it was removed) |

The `handler` label is the command name, or the registered custom ID
prefix of a component or modal handler (never the whole custom ID), or
the event name for event handlers. Durations are histograms with fixed
buckets from 5 ms to 5 minutes. A metric keeps at most 1,000 series;
past that, new label values are counted in one series labelled `other`.

A REST client you pass to `run_with_http` reports to the bot's registry
too, unless you built it with a sink of its own
(`HttpBuilder::metrics`).

To send the metrics to another metrics system as well, give the client
a second sink with `ClientBuilder::metrics_sink`: the registry passes
every value it keeps on to it (the scraped values every 15 seconds).
`rda::metrics::MetricsFacade` (feature `metrics-025`) forwards to the
recorder installed for the `metrics` 0.25 crate, and
`rda::metrics::OtelMeterSink` (feature `otel-033`) to an OpenTelemetry
`Meter`; [OTLP export](#traces-and-opentelemetry) sets the latter up on
its own.

### The REST proxy

`rda-proxy` serves `rda_rest_requests_total`, `rda_rest_429_total`,
`rda_rest_invalid_requests_window`, `rda_proxy_refusals_total` and
`rda_proxy_upstream_errors_total` on its metrics port (`/metrics`).
Behind a proxy, a request is counted by the bot and by the proxy; give
the two scrape jobs different `job` names and filter by one of them.

`rda-proxy gateway` serves the shard metrics of a bot
(`rda_gateway_reconnects_total`, `rda_gateway_latency_seconds`,
`rda_gateway_events_total`, `rda_gateway_zombie_total`,
`rda_gateway_guild_oversized_repeated_total{shard}`, counted like in a
bot across all the proxy's shards) and its own:
`rda_proxy_gateway_published_total`,
`rda_proxy_gateway_publish_failures_total`,
`rda_proxy_gateway_commands_total{outcome}` (worker commands sent,
failed, stale or rejected), `rda_proxy_gateway_shards` and
`rda_proxy_gateway_shards_connected`.

The proxies' own metrics are in `rda_base::metrics::CATALOG` too
(`PROXY_REFUSALS_TOTAL`, `PROXY_GATEWAY_PUBLISHED_TOTAL`, ...), with the
same stability promise as the bot's. With `--otlp-endpoint` a proxy
also [exports them over OTLP](#export-from-the-proxies).

### Dashboards and alerts

The repository has a starting point under `deploy/`, built on the names
above (a workspace test keeps them to names RDA reports):

- `deploy/grafana/`: three Grafana dashboards. Import them in Grafana and
  pick the Prometheus data source.
  - **RDA / Fleet**: shards by state and shards not ready (needs the
    bot's `/metrics`), session starts left, reconnects by kind, heartbeat
    latency, fatal and degraded states, versions.
  - **RDA / REST**: requests by status and route, 429s by scope, the
    invalid request window and Cloudflare bans (from the bot or the
    proxy), proxy refusals and upstream errors (proxy only), and the state
    of the [circuit breakers](#rest-outages-and-circuit-breakers).
  - **RDA / Interactions and jobs**: acknowledgement latency, expired
    interactions, handler errors and panics (needs the bot's `/metrics`),
    and jobs due, running and dead, finished by outcome and lost claims
    (needs a bot that runs `Jobs`).
- `deploy/prometheus/rda-rules.yaml`: basic alerts as a
  `PrometheusRule` (session starts running low, a shard not ready for
  five minutes, half of the invalid request limit used, Cloudflare bans,
  slow interaction acknowledgements, a shard that used its reconnect
  budget up, a fatal state, new dead jobs).

### Container image

`deploy/docker/bot.Dockerfile` builds a bot into a small image: a release
build on a distroless base, running as a non-root user. Copy it into the
bot's repository as `Dockerfile` and build it with the binary's name:

```sh
docker build --build-arg BOT=my-bot -t my-bot .
docker run --ulimit core=0 -v /srv/secrets:/run/secrets:ro \
  -e RDA_TOKEN_FILE=/run/secrets/bot-token my-bot
```

Give the token as a file (`RDA_TOKEN_FILE`), not as an environment
value, and keep core dumps off (`--ulimit core=0`) so a crash cannot
write the token to disk. The container stops with SIGTERM, which the
client handles with a [graceful shutdown](#graceful-shutdown). The REST
proxy has its own image (`crates/rda-proxy/Dockerfile`).

### Kubernetes with Helm

`deploy/helm/rda` is a Helm chart for either layout: a sharded bot, or
the gateway proxy with workers, each optionally with the REST proxy.
Create a Secret with the files first; the chart creates none, so the
token never lands in a values file:

```sh
kubectl create secret generic rda-secrets \
  --from-file=token=./bot-token \
  --from-file=proxy-secret=./proxy-secret \
  --from-file=snapshot-secret=./snapshot-secret
helm install my-bot deploy/helm/rda -f my-values.yaml
```

Every setting is described in `values.yaml`. What the chart does:

- **Sharded bot.** A StatefulSet whose pod *k* runs shards
  `k × perPod` up to `perPod` more of `shards.total`; it starts as many
  pods as that needs. The pod gets its index from the
  `apps.kubernetes.io/pod-index` label (Kubernetes 1.28 or later) as
  `BOT_POD_ORDINAL`, and the chart's other settings as `BOT_*`
  environment values your `main` reads:

  ```rust,ignore
  let number = |name: &str| -> u32 { std::env::var(name).unwrap().parse().unwrap() };
  let shards = ShardRange::from_ordinal(
      number("BOT_POD_ORDINAL"),
      number("BOT_SHARDS_PER_POD"),
      number("BOT_SHARD_TOTAL"),
  )?;
  let listen: std::net::SocketAddr = std::env::var("BOT_HEALTH_LISTEN")?.parse()?;
  Client::from_env()? // the token from RDA_TOKEN_FILE
      .shards(shards)
      .health_server(listen)
      .metrics_public()
      // BOT_REDIS_URL or BOT_REDIS_URL_FILE: the store; BOT_REST_PROXY_URL
      // and BOT_REST_PROXY_SECRET_FILE: the REST proxy, when enabled
  ```

  The startup probe allows 15 minutes for identify pacing, the liveness
  probe (`/healthz`) stays green through a Discord outage, and the
  readiness probe is `/readyz`. Pods get 45 seconds after `SIGTERM` for
  the [graceful shutdown](#graceful-shutdown), and a
  PodDisruptionBudget lets one pod go at a time. Pods start in order
  (`OrderedReady`); with identify pacing shared through Redis,
  `Parallel` is fine too.
- **Gateway proxy and workers.** `gatewayProxy.enabled` runs the proxies
  as a StatefulSet, ranged by pod index the same way (`--ordinal`,
  `--shards-per-proxy`), with the snapshot endpoint on its management
  port behind the snapshot secret. `workers.enabled` runs the workers as
  a Deployment (optionally autoscaled on CPU); they get
  `BOT_SNAPSHOT_URLS`, a comma-separated list of every proxy's address
  for `RedisSource::snapshots`, and `BOT_SNAPSHOT_SECRET_FILE`, next to
  `BOT_REDIS_URL`, `BOT_REDIS_PREFIX` and `BOT_PARTITIONS`. Both need
  `redis.url` (or `redis.urlFromSecret` for a URL with a password).
- **REST proxy.** One pod by default, replaced with `Recreate` so two
  rate limiters never run at once. With `restProxy.cluster.enabled` (and
  Redis) `restProxy.replicas` pods share each bot's limits in Redis
  (`--cluster-size` is the replica count) and are replaced one at a
  time without surge, so the fallback share of `1/replicas` per pod
  still adds up to the global limit; `restProxy.cluster.redisUnavailable`
  picks `local` or `refuse`. Bot and worker pods get its address as
  `BOT_REST_PROXY_URL`.
- **Cache projection.** `gatewayProxy.projection.enabled` turns on
  `--project-cache` with `membersPerGuild`, `voiceStates` and
  `ttlSeconds`.
- **Session starts.** `gatewayProxy.allowMassIdentify` and
  `gatewayProxy.sessionStartReserve` set `--allow-mass-identify` and
  `--session-start-reserve`. A proxy refused by the session start limit
  exits with code 75 and Kubernetes restarts it with its usual backoff,
  which keeps trying until the limit resets.
- **Locked down.** Containers run as the distroless `nonroot` user with
  a read-only root file system and no capabilities; secrets are files
  under `/run/secrets/rda`, never environment values.
  `networkPolicy.enabled` keeps the health, metrics and snapshot ports
  inside the release, and `serviceMonitor.enabled` adds Prometheus
  Operator ServiceMonitors.
- **OpenTelemetry.** Each component's `env` has commented examples of
  `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_SERVICE_NAME` and
  `OTEL_TRACES_SAMPLER` (a 10% ratio on the gateway proxy, parent-based
  everywhere else), for a collector such as `deploy/otel/collector.yaml`,
  and when to add `OTEL_LOGS_EXPORTER=none` or
  `OTEL_METRICS_EXPORTER=none`;
  see [Traces and OpenTelemetry](#traces-and-opentelemetry).

## Current limits

Plan around these limits:

- **Resume across restarts needs the `persist` feature.** While the
  process runs, a dropped gateway connection is resumed without losing
  events. Across a graceful restart, only a bot with
  [zero-downtime deploys](#zero-downtime-deploys) set up resumes; a
  crash, or a bot without it, starts new sessions, and events sent while
  it was down are not replayed.
- **State is in memory.** `State<T>` values, the cache (unless restored
  by a zero-downtime deploy), cooldowns (unless
  [shared](commands.md#checks-and-cooldowns)) and
  inline waits (`ctx.modal()`, `wait_for`, `collect`) are lost on a
  restart. Routed components and `#[modal]` handlers keep working because
  their data is in the custom ID; keep anything else that must last in
  your own database.
- **Several processes need Redis or Postgres.** Shards can be split
  across processes with [shard ranges](#shard-ranges), sharing state
  through a Redis or Postgres store and identify pacing through Redis, and REST rate limits through the
  [REST proxy](#several-processes-the-rest-proxy), or run the shards in
  a [gateway proxy](#several-processes-the-gateway-proxy-and-workers)
  with workers. The cache of a process holds only the servers of its
  shards or partitions. Without a REST proxy, each process has its own
  rate limiter, so give each a share of the global limit:
  `HttpBuilder::global_limit_split(n)` for `n` processes lets each send
  `1/n` of it (with `global_limit` for a bot Discord gave a higher
  limit), and the client runs with that REST client through
  `Client::run_with_http`. The split is static: an idle process's share
  stays unused, which a REST proxy avoids.
- **Interactions over HTTP are basic.** The `http-mode` feature receives
  interactions on an Interactions Endpoint URL (see
  [HTTP interactions and webhook events](http-interactions.md)), but
  replay protection is per process (per request on Cloudflare Workers;
  see [Serverless and Cloudflare Workers](workers.md)).
- **Voice is a separate crate with gaps.** The `rda` crate itself sends
  no audio. The `rda-voice` crate joins voice channels and plays Opus,
  Ogg Opus, WAV and PCM audio with Discord's end-to-end encryption, but
  does not decode MP3, AAC or FLAC yet and is not on crates.io yet (see
  [Voice without Lavalink](voice.md#what-works-and-what-does-not)).
  Music bots that need decoding or search use [Lavalink](music.md).

These are planned for later versions; the API is designed so they can be
added without breaking your code.
