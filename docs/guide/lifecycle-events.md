# Lifecycle events

You need this page to do something when the bot starts, stops or loses its
connection. For events of Discord, see [Handle events](events.md).

Some events come from the client itself rather than from Discord, and are
handled like any other. Two are about the whole bot:

```rust
# struct Db;
# impl Db { async fn flush(&self) -> Result { Ok(()) } }
# Client::from_env()?
.on(async |_: Shutdown, State(db): State<Db>| db.flush().await)
.on(async |_: Reload| {
    println!("Settings were reloaded");
    Ok(())
})
```

- `Shutdown` arrives once when a running client begins to stop: on Ctrl-C,
  `SIGTERM` or [another signal](updating.md#graceful-shutdown), after
  `client.shutdown()`, or when a shard stopped for good. The
  REST client still works; the handlers count against the shutdown
  allowance like every other running handler, so keep them short.
- `Reload` arrives on `SIGHUP` under `client.run()` on Unix, and on
  `client.reload()` anywhere. A client that was given a `Config` has
  already read it again when the handlers run
  ([Reloading](configuration.md#reloading)); without one, RDA changes
  nothing by itself.

Plugins listen to them with `app.on(..)`, the same way.

What handlers collected in memory is best saved when the last of them has
ended. `on_stopped` runs then; it has the shared state, but nothing can be
sent to Discord any more. All `on_stopped` handlers together have five
seconds:

```rust
# struct Db;
# impl Db { async fn flush(&self) -> Result { Ok(()) } }
# Client::from_env()?
.on_stopped(async |stopped: rda::client::Stopped| {
    stopped.state::<Db>()?.flush().await
})
```

Events that still wait for their turn when the shutdown begins are left
out, and the log says how many. With
[saved sessions](updating.md#zero-downtime-deploys) the next start gets them again.

## The connection

Each shard (one connection to Discord; a small bot has one) tells how it
is doing. Most bots only need the first of these:

```rust
# Client::from_env()?
.on(async |ready: AllShardsReady| {
    println!("Online with {} shard(s)", ready.shards);
    Ok(())
})
.on(async |lost: ShardDisconnected| {
    println!("Shard {} is offline", lost.shard);
    Ok(())
})
```

- `AllShardsReady`: the bot is fully started, and its servers are in the
  cache. It comes once per start.
- `ShardConnected`: a shard started a new session. Its servers follow.
- `ShardDisconnected`: a shard lost its connection. This is normal, and
  RDA reconnects by itself.
- `ShardResumed`: the shard is back and missed nothing.
- `SessionInvalidated`: the shard cannot continue where it was. Events
  from the time it was offline are lost, and `ShardConnected` follows.

Workers behind the gateway proxy get only `ShardConnected` and
`ShardResumed`, because the proxy holds the connections.
