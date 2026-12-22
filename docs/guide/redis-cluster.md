# Redis Cluster

You need this only when your Redis runs as a cluster.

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
