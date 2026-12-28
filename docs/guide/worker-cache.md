# The cache of workers

You need this when you run the [gateway proxy](gateway-proxy.md).

## Warm caches

The proxy keeps a minimal cache of what it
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
(`rda::http::proxy::ProxyTls`, as for the REST proxy). A proxy that cannot be
reached is asked three times over about two seconds, then the worker
reads the partition without that proxy's guilds. A partition a worker
gives up is dropped from its cache. On a graceful stop the proxy
saves a snapshot of each shard's guilds with the session and resumes
a session only together with it, since a resumed session gets no
`GUILD_CREATE`.

## Cache projection

With `--project-cache on` the proxy also writes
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
guilds expire `--projection-ttl` (such as `12h`, default `1d`) after their
last event. Threads follow the local cache's rules: `THREAD_LIST_SYNC`
replaces the active threads of the channels it names, archived threads
stay until deleted, and the bot's own thread member is left out.
Presences are not projected. Failed
writes are counted in `rda_proxy_gateway_projection_failures_total`.
Give the projection to a worker's client, and `ctx.resolve()` in its
handlers looks values up along the chain local cache, projection,
REST (feature `redis`, which `redis-broker` includes):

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
