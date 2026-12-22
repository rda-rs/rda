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
application, **Bot**, **Privileged Gateway Intents** (once 10,000
users can see your bot, it needs Discord's approval). Or stop asking for it; see
[Intents](../intents.md) and
[Privileged intents](../create-app.md#privileged-intents).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=disallowed-intents` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
