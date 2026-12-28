# Choose an event broker

The gateway proxy hands events to the workers through a broker. Redis
Streams is the default; NATS and Kafka are the alternatives.

All three (Kafka includes Redpanda) behave the same towards handlers: partitions, order per
guild, at-least-once delivery, redelivery after a crash, quarantine
after three failed deliveries, signed envelopes and gateway commands.

| | Redis Streams | NATS JetStream | Kafka |
|---|---|---|---|
| Worker | `Broker::redis(url)` (feature `redis-broker`) | `Broker::nats(url, &store)` (feature `nats`) | `Broker::kafka(brokers, &store)` (feature `kafka`) |
| Proxy | `--redis` only | `--broker nats://...` (or `--broker-file`), plus `--redis` | `--broker kafka://host:9092,...` (or `--broker-file`), plus `--redis` |
| Events stored in | one Redis stream per partition | three JetStream streams (`RDA_EVENTS`, `RDA_QUARANTINE`, `RDA_COMMANDS`) | three topics (`rda.events`, `rda.quarantine`, `rda.commands`) |
| Republished events | dropped by the workers' dedup records | dropped by JetStream (`Nats-Msg-Id`, 2-minute window) | stored twice, dropped by the workers' recent-event window |
| Progress kept in | the consumer group's pending lists | the store, per group and partition | the store, per group and partition |
| Good for | bots that already run Redis | high event rates, clustered and replicated storage | teams that already run Kafka |

**Partitions.** The proxy and every worker need the same partition count: 256,
or the number given to `--partitions` and to `.partitions(..)` of the worker's
source. The proxy records its number in the broker, and a worker or a second
proxy with another one stops with an error that names both. To change the
number, stop all proxies of the bot, wait a minute, and start everything with
the new one.

**Errors.** While a broker cannot be reached, workers and proxy try again. An
error that trying again cannot heal, such as a wrong password, ends the
worker's `run` with that error.

The NATS and Kafka brokers still need a shared store for coordination: partition
leases, each group's progress, the member list, the shard count and the
last presence of each shard. The proxy keeps them in its Redis (with its
sessions and identify queue); give workers a `Store` on the same Redis
and prefix (feature `redis`):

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

(`--intents` is [the sum of the bot's intents](gateway-proxy.md).)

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
topics with `--partitions` Kafka partitions (one per broker partition; topics
that exist keep the number they have)
and the commands topic with 16, using the server's default replication
factor of one and its default retention; create them yourself with
more replicas, or set `retention.ms`/`retention.bytes` on them, for how
far workers may fall behind (`--stream-max-len` does not apply).
`--kafka-prefix` changes the topic names. Authentication is SASL
SCRAM (or `PLAIN` with `--kafka-sasl plain`) with the user in the URL,
`kafka://user:password@host:9092` (put it in `--broker-file`).
Consumer groups and offsets of Kafka itself are not used; workers keep
their progress in the store like the NATS broker.

For TLS, start the proxy's URL with `kafka+tls://` and turn on the
feature `kafka-tls` for the workers:

```rust,ignore
let kafka = KafkaLog::builder(["kafka.example.com:9093"])
    .tls()
    .sasl(SaslMechanism::ScramSha512, "bot", &password);
let source = Broker::kafka_with(kafka, &store).group("bot");
```

A cluster with its own certificate authority needs `tls_roots` in the
workers and `--kafka-ca-file` for the proxy. If the workers' Redis also
uses TLS (`rediss://`), call `rda::tls::TlsBackend::install_default()`
first in `main`.

NATS and Redis take their own certificates the same way:
`NatsLog::builder(url).tls_roots(..)` for `Broker::nats_with` and
`RedisStore::builder(url).tls_roots(..)` for `Broker::redis_with` and
`Store::from_redis` in the workers, `--nats-ca-file` and `--redis-ca-file` for the proxy.
`tls_identity` (`--nats-cert-file` with `--nats-key-file`, and the same for
Redis) shows a certificate to a server that asks for one.

The NATS and Kafka conformance tests run against a server when
`RDA_TEST_NATS_URL` or `RDA_TEST_KAFKA_BROKERS` is set; without one they
are skipped.

## Events in quarantine

An event that failed three deliveries, usually because it crashes the
workers, is set aside, so the others go on. See what is there, and hand it out
again once the bot is fixed. Give the commands the proxy's options or
`RDA_PROXY_*` variables:

```sh
rda-proxy quarantine list --redis redis://redis:6379
rda-proxy quarantine replay 12/1718000000000-3 --redis redis://redis:6379
rda-proxy quarantine discard all --redis redis://redis:6379
```

## Large events

A `GUILD_CREATE` of a very large server can be several megabytes. Redis
takes it as it is. NATS and Kafka refuse messages over 1 MB unless told
otherwise, so raise their limit, to 8 MB for example: `max_payload` in the
NATS server's configuration, `message.max.bytes` on the Kafka broker (or
`max.message.bytes` on the topic).

## Updating

Upgrade the workers first and the proxy last. A new worker reads what an
old proxy sends, but an old worker may not know what a new proxy sends.
