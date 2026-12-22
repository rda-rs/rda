# Split the shards yourself

You need this when you run several processes without the gateway proxy.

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
  [`persist_sessions`](updating.md#zero-downtime-deploys) on the shared store, each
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
  [session starts](session-starts.md).
- **Large bot sharding.** Once Discord moves a bot to large bot
  sharding, the total number of shards must be a multiple of the number
  Discord assigned (it is in the message about the move); otherwise
  every connection closes with code 4010. Declare it with
  `.shard_multiple(16)` and `build()` refuses a range whose total does
  not fit.
