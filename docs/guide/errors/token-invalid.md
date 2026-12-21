# Invalid token

Code: `token-invalid` · `FatalReason::TokenInvalid` · close code 4004 · the shard stops for good

## What happens

The bot has no usable token. Either none was found in the environment (or
the one there is malformed), or Discord rejected it: it is wrong, or it
was reset or revoked, at start-up or while the bot runs. Discord also resets a token it finds
posted publicly, for example in a public repository.

## What to do

If the message says `no bot token found`, set one of the variables of step
2; `cargo run` does not read a `.env` file, `rda dev` does.

1. Open the [Developer Portal](https://discord.com/developers/applications),
   choose the application, then **Bot** and **Reset Token**.
2. Put the new token where the bot reads it (`RDA_TOKEN`, `RDA_TOKEN_FILE` or `DISCORD_TOKEN`)
   and restart. Never commit it; see
   [Keeping the token safe](../getting-started.md#keeping-the-token-safe).

With a durable store, restarts after this error wait before connecting,
so a restart loop does not hammer Discord; see
[Restart loops](../deploying.md#restart-loops).

## Seen as

- The bot stops at start-up with `no bot token found` or
  `Discord rejected the bot token`, and a link to this page.
- `run` returns an error ending in `(see <link to this page>)` when a
  running shard is refused.
- The shard's log line: `error_code=token-invalid` and a `docs` link to this page.
- `rda-proxy gateway` exits with code 78 and logs what to fix.
