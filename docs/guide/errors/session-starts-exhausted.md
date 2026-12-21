# Session starts exhausted

Code: `session-starts-exhausted` · `FatalReason::SessionStartsExhausted { reset_after }` · the shards do not start

## What happens

Discord allows a bot a limited number of gateway session starts per day.
RDA keeps a reserve and refuses to identify several shards at once when
only the reserve is left: running out completely makes Discord end every
session and reset the bot token. `reset_after` says when the limit resets.

## What to do

- Wait for the reset; `error.retry_class()` is `RetryClass::After(..)`.
- Find what used the starts. A restart loop (a crash right after start, an
  orchestrator restarting a failing pod) is the usual cause; resuming
  sessions uses no starts. See [Session starts](../deploying.md#session-starts)
  and [Zero-downtime deploys](../deploying.md#zero-downtime-deploys).
- For a planned mass start, allow it with
  `ClientBuilder::allow_mass_identify`.

## Seen as

- `run` returns an error ending in `(see <link to this page>)`; the
  process exits with code 75 (try again later) and the restart is not
  delayed.
- `rda-proxy gateway` exits with code 75.
