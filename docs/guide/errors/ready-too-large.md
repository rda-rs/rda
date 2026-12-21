# READY too large

Code: `ready-too-large` · `FatalReason::ReadyTooLarge` · the shard stops right after connecting

## What happens

The READY event Discord sent when the shard connected was larger than the
gateway message limit, so it was dropped. Connecting again would get the
same READY and use up session starts, so the shard stops instead.

## What to do

The default limit (32 MiB of decompressed data) is far above what a
shard's READY holds, which lists its servers as short stubs. With default
options this points to a problem: please
[open an issue](https://github.com/rda-rs/rda/issues) with the log line.
Using `rda-gateway` directly, raise `ShardOptions::max_message`.

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=ready-too-large` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
