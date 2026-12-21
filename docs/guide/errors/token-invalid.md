# Invalid token

Code: `token-invalid` · `FatalReason::TokenInvalid` · close code 4004 · the shard stops for good

## What happens

Discord rejected the bot token: it is wrong, or it was reset or revoked,
at start-up or while the bot runs. Discord also resets a token it finds
posted publicly, for example in a public repository.

## What to do

1. Open the [Developer Portal](https://discord.com/developers/applications),
   choose the application, then **Bot** and **Reset Token**.
2. Put the new token where the bot reads it (`RDA_TOKEN`, `RDA_TOKEN_FILE` or `DISCORD_TOKEN`)
   and restart. Never commit it; see
   [Keeping the token safe](../getting-started.md#keeping-the-token-safe).

With a durable store, restarts after this error wait before connecting,
so a restart loop does not hammer Discord; see
[Restart loops](../deploying.md#restart-loops).

## Seen as

- `run` returns an error ending in `(see <link to this page>)`.
- The shard's log line: `error_code=token-invalid` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
