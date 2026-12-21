# Privileged intent not enabled

Code: `disallowed-intents` · `FatalReason::DisallowedIntents` · close code 4014 · the shard stops for good

## What happens

The bot asks for a privileged intent (`GUILD_MEMBERS`, `GUILD_PRESENCES`
or `MESSAGE_CONTENT`) the application may not use. RDA usually finds this
before connecting and names the intent; otherwise Discord closes the
connection with 4014.

## What to do

Enable the intent in the
[Developer Portal](https://discord.com/developers/applications): your
application, **Bot**, **Privileged Gateway Intents** (bots in 100 or more
servers need Discord's approval). Or stop asking for it; see
[Intents](../events.md#intents) and
[Privileged intents](../getting-started.md#privileged-intents).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=disallowed-intents` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
