# Run several processes

You need this when one process is not enough, usually from tens of
thousands of servers.

A bot can run as several processes (for redundancy, so that a deploy
never stops it, or because it has more shards than one machine should
run) when they share one store. With the `redis` feature the store lives
on a Redis server (6.2 or later) or Valkey:

```sh
cargo add rda --features redis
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
# let (url, clock): (String, std::sync::Arc<dyn rda::time::Clock>) = any();
use rda::redis::RedisStore;

let redis = RedisStore::builder(&url).prefix("my-bot:").connect().await?;
let store = Store::from_redis(redis, clock.clone());
```

With the `postgres` feature the store lives in a PostgreSQL database
(13 or later) instead:

```sh
cargo add rda --features postgres
```

```rust
let store = Store::postgres("postgres://bot:password@db.internal/bot").await?;
```

The store's tables are created in the schema `rda` when it connects,
and upgraded by later versions of RDA. Add `?sslmode=require` to the URL
to connect with TLS; the server's certificate is checked with the
operating system's verifier. A database or Redis with its own certificate
authority needs `.tls_roots(TrustRoots::from_pem(&pem)?)` (from `rda::tls`) on
the builder below. For another schema or connection count,
connect the `PostgresStore` yourself:

```rust
# let (url, clock): (String, std::sync::Arc<dyn rda::time::Clock>) = any();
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
[jobs in your own transaction](jobs-postgres.md).

With a shared store:

- [jobs](jobs.md) enqueued by one process run in whichever process has a
  free worker; a job whose process dies runs again elsewhere once its
  claim lapses;
- [singleton tasks](cluster-tasks.md#one-process-only-singletons) run in one
  process, and another takes over when it stops;
- [cluster tasks](cluster-tasks.md#once-per-occurrence-cluster-tasks) run once
  per occurrence across all processes;
- [per-guild settings](settings.md) are the same everywhere.

Every operation runs as one script on the server, with the server's
clock, so processes whose clocks disagree still agree on expiry and on
who holds a lease. The store also runs on a Redis Cluster; see
[Redis Cluster](redis-cluster.md).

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

Things to know about Postgres:

- **Use the same schema** in every process of one bot, and a different
  one for each bot or environment that shares the database.
- **Rights.** The account needs `CREATE` on the database the first time
  (to create the schema) and on the schema for upgrades. To run with
  fewer rights, create the tables once with a privileged account and
  connect with `PostgresStoreBuilder::migrate(false)`.
- **Housekeeping.** Expired key-value rows stay until they are
  overwritten or purged. A running client or jobs worker purges them
  every hour; elsewhere (HTTP mode) call `Store::purge_expired` from a
  timer. Completed jobs are deleted at once.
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
