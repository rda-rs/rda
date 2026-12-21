# Sharding required

Code: `sharding-required` · `FatalReason::ShardingRequired` · close code 4011 · the shard stops for good

## What happens

The bot is in more servers than its shard count allows, and Discord
closed the connection with 4011.

## What to do

- With automatic sharding (no shard range set) the client reshards on its
  own, without downtime; see [Resharding](../deploying.md#resharding).
- With a fixed shard range, raise the shard count to what Discord
  recommends (`GET /gateway/bot`), or let the client choose. Several
  processes: see
  [Resharding across processes](../deploying.md#resharding-across-processes).

## Seen as

- With a fixed shard range: `run` returns an error ending in
  `(see <link to this page>)`.
- The shard's log line: `error_code=sharding-required` and a `docs` link.
- `rda-proxy gateway` exits with code 78 when it cannot reshard.
