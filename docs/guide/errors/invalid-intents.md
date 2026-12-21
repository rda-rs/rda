# Invalid intents

Code: `invalid-intents` · `FatalReason::InvalidIntents` · close code 4013 · the shard stops for good

## What happens

The intents value sent to Discord contains bits Discord does not know.
With RDA's `Intents` type this only happens with a value built from raw
bits or read from configuration.

## What to do

Use the named constants (`Intents::GUILDS | Intents::GUILD_MESSAGES`) and
check where configured intents come from. See [Intents](../events.md#intents).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=invalid-intents` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
