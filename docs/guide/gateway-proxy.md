# The gateway proxy and workers

You need this when you want to deploy the bot's code without touching
its connections to Discord.

For large bots, the shards and the handlers can run in different
processes. `rda-proxy gateway` holds the gateway sessions and publishes
every event to Redis Streams; any number of *workers* run the bot's
handlers on those events. Workers can be restarted, scaled and deployed
without touching a gateway session, and a worker that crashes loses no
events. Workers are RDA programs: the proxy speaks to the broker, not
Discord's WebSocket protocol, so bots of other libraries cannot connect.

```sh
RDA_TOKEN_FILE=/run/secrets/bot-token rda-proxy gateway \
    --redis redis://redis:6379 --intents 37377 --shards 0..16/16
```

`--intents` is the sum of the intents your handlers need. 37377 is Guilds
(1), Guild Messages (512), Direct Messages (4096) and Message Content
(32768). The last one is privileged: without it in the Developer Portal the
proxy stops, so use 4609 if you do not need it. In the bot,
`client.intents().bits()` is the number.

A worker is an ordinary client with an event source instead of shards
(feature `redis-broker` of `rda` for Redis, `nats` for NATS JetStream, `kafka`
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
  cannot run the same shard: each shard is leased in Redis. If Redis does
  not answer for about 18 seconds, the shards disconnect, keep what they
  received, and resume once Redis is back.
- **Settings must match.** The proxy and every worker use the same
  Redis database and prefix (`--redis-prefix`, `RedisSource::prefix`),
  partition count (`--partitions`, `RedisSource::partitions`; a worker or
  proxy with another one stops with an error; before you lower it, stop
  the proxy and let the workers finish, because the partitions above the
  new count are no longer read) and, when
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
  to identify again shows it, and shards that a reshard adds take the one
  the others share. A presence set for one shard stays with its number.
  Commands are signed with the envelope
  keys, and the proxy sends only presence updates, voice states and
  member requests. The commands fail as "shard not running" for the
  first moments after a worker starts, until it read the shard count
  the proxy publishes.
- **Guilds removed while a shard was away.** `READY` goes to one
  partition, but it ends guilds in every partition (for example after
  the bot was removed while the shard was disconnected). Right after
  each `READY`, the proxy publishes the shard's guild list of every
  partition to that partition; workers apply it to their caches and
  drop the guilds it no longer names. Handlers never see these lists.
- **Session starts.** The proxy counts the daily
  [session starts](session-starts.md) of its shards like a bot does and
  exits with code 75 instead of digging into the reserve with many
  identifies at once (`--allow-mass-identify on` allows it). Resumed
  sessions take no start.
- **Health and metrics.** The proxy serves `/healthz`, `/readyz` and
  `/metrics` on `--metrics-listen` (default `127.0.0.1:9091`).
  `/healthz` answers as long as the process runs; `/readyz` once every
  shard of its range has a session, and no longer while it shuts down.
  Use `/healthz` as the liveness probe, so a Discord outage does not get
  the proxy restarted.

More about the proxy:

- [The cache of workers](worker-cache.md): how a worker knows servers it
  never saw, and how other services read them.
- [Answer when workers are down](auto-defer.md): keep users from seeing
  "The application did not respond" during a deploy.
- [Choose an event broker](brokers.md): Redis, NATS or Kafka, and the events
  that workers could not finish.

What workers cannot do: their cache holds only what their partitions
carry. Voice events go to the worker that holds the guild, so drive
voice from that worker (it is the one that receives the guild's
interactions and commands anyway). Interactions work as usual; REST goes to
Discord or the [REST proxy](rest-proxy.md). `rda-proxy gateway --help`
lists every option; each has an `RDA_PROXY_*` variable. It exits with 0
after a clean shutdown, 1 when it failed, 2 for a wrong command line, 75
when the session start limit does not allow its shards to start before
it resets, and 78 for a wrong setting.
