# Update without downtime

How a bot stops cleanly, and how a restart can continue where the old
process stopped, without losing events.

What to watch for in the code you deploy is on
[Changing a bot that is running](changing-a-running-bot.md).

## Graceful shutdown

`run()` runs until the program is asked to stop:

- everywhere by Ctrl-C;
- on Linux and macOS also by `SIGTERM`, which is how service managers and
  container runtimes (systemd, Docker, Kubernetes) stop a process;
- on Windows also by Ctrl-Break, by closing the console window and, for a
  service, by the shutdown of the system. After a closed window Windows
  waits only a few seconds, so stop a bot with slow handlers with Ctrl-C.
  A second Ctrl-C ends the process at once.

On shutdown the client stops taking new
work, closes its gateway connections and gives running handlers up to
ten seconds to finish before it returns. It waits longer when a job worker
or the tasks have a longer `shutdown_grace`; `.shutdown_grace(secs(30))` on
the client sets the time yourself. Tell the service manager to wait longer
than that before it kills the bot (`docker stop -t 45`).

A second Ctrl-C (or `SIGTERM`) during the shutdown of `run()` ends the
process at once: handlers are cut off and sessions are not saved. On Linux
and macOS it counts from half a second after the first.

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

```sh
cargo add rda --features persist,local-store
```

```rust
use rda::persist::Persistence;
use rda::store::Store;

let client = Client::from_env()?
    .store(Store::local("data/bot.redb")?)
    .persist_sessions(Persistence::new())
    // ...
    .build()?;
client.run().await?;
```

What happens on a [graceful shutdown](#graceful-shutdown):

1. Each shard closes its connection in a way that keeps the session
   valid on Discord's side.
2. Running handlers get their time to finish (ten seconds by default). Events that were
   received but not handled yet are left unfinished on purpose.
3. For each shard the client saves the session and its *watermark*, the
   last event up to which everything was handled, plus a snapshot of
   that shard's part of the cache.

At the next start, each shard checks the saved session (same token,
intents and shard count, saved at most two minutes ago) and resumes from
the watermark. Discord then sends everything after it: the events that
arrived while the bot was down **and** the ones that were still unhandled
at shutdown, so nothing is lost. An event that was already applied to the
cache before the shutdown is not applied twice, but handlers receive it
again, also some they had finished: see
[Do things once](#do-things-once).

### Do things once

A handler that gives out points or sends a message should not do it again
for a repeated event. Wrap that part in `ctx.once`, with a name for it:

```rust
# async fn add_points(_: UserId, _: u32) -> Result { Ok(()) }
# Client::from_env()?
.on(async |message: MessageCreate, ctx: EventCtx| {
    let author = message.author.id;
    ctx.once("points", async || add_points(author, 5).await).await?;
    Ok(())
})
```

The bot's store remembers for a day what was done. If the work fails, it is
not remembered. Each use asks the store, so keep it for things that must
not happen twice.

- `ctx.is_replay()` is `true` when the event may have been handled before.
  Use it to skip what is only useful at once, like answering `!ping`.
- `ctx.dedup_key()` is a text that is the same each time the event comes.
  Save it in your own database, in the same transaction as the change, when
  not even a crash may repeat it.

### Things to know

- **Stop the old process before starting the new one.** A `LocalStore`
  file can be open in one process only, and each shard's session can be
  used by one process only. Use a restart or a "recreate" deployment
  strategy, not a rolling one. Leave the old process enough time to
  stop: ten seconds of drain, a moment for the snapshot and up to five
  seconds for `on_stopped` handlers (give
  containers a stop timeout of 30 seconds or more).
- **Crashes are not covered.** Only a graceful shutdown saves the
  sessions; after a crash the next start identifies as before.
- **Late restarts identify.** A session older than
  `Persistence::max_session_age` (two minutes by default), or one Discord
  no longer knows, starts a new session as before. Changing the token,
  the intents or the shard count also starts new sessions. When Discord
  wants more shards while the bot runs, it still
  [reshards](resharding.md) by itself, and the next deploy resumes the
  new shards.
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
  (`Persistence::max_snapshot_age`), or later if you let sessions be
  resumed for longer. Keep the store file private, like your token.
