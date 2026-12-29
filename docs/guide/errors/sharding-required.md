# Sharding required

Code: `sharding-required` · `FatalReason::ShardingRequired` · close code 4011 · the shard stops for good

## What happens

The bot is in more servers than its shard count allows, and Discord
closed the connection with 4011.

## What to do

- With automatic sharding (no shard range set) the client reshards on its
  own, without downtime; see [Resharding](../resharding.md). If it stopped
  anyway (`Sharding::without_resharding()`, or it could not start the new shards),
  start it again: it reads the shard count Discord recommends at every
  start.
- With a fixed shard range, raise the shard count to what Discord
  recommends (`GET /gateway/bot`), or let the client choose. Several
  processes: see
  [Resharding across processes](../resharding.md#resharding-across-processes).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
  `#[rda::main]` then exits with code 78 (fix the configuration) with a
  fixed shard range, and with 75 (try again) without one, so that a
  service manager starts the bot again.
- The shard's log line: `error_code=sharding-required` and a `docs` link.
- `rda-proxy gateway` exits with code 78 when it cannot reshard.
