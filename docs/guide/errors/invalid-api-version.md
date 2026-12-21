# Invalid API version

Code: `invalid-api-version` · `FatalReason::InvalidApiVersion` · close code 4012 · the shard stops for good

## What happens

Discord no longer accepts the gateway API version this release of RDA
speaks. Discord announces such changes well in advance.

## What to do

Update RDA. [Compatibility](../compatibility.md) lists the Discord API
version of each release.

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=invalid-api-version` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
