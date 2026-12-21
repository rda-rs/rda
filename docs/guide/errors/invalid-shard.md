# Invalid shard

Code: `invalid-shard` · `FatalReason::InvalidShard` · close code 4010 · the shard stops for good

## What happens

The shard number or shard count sent to Discord is invalid: the number is
not below the count, or the count is not one Discord accepts for the bot.

## What to do

Check the shard settings: every process must use the same total count,
and its range must lie inside it. See
[Shard ranges](../deploying.md#shard-ranges).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=invalid-shard` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
