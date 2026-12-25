# Permissions unknown

Code: `permissions-unknown` · `ErrorKind::PermissionsUnknown { reason }` · the user sees "The server is not loaded yet; try again in a moment."

## What happens

A permission or role hierarchy question, such as "may the bot ban this
member?", could not be answered reliably because the cache lacks the data:
the server is not loaded yet, or a channel, the bot's member or one of the
roles involved is not cached. RDA refuses instead of guessing; `reason`
says what was missing.

## What to do

- Usually nothing: right after start-up the servers arrive within
  seconds, and the next try works. The message is translatable under
  `rda-permissions-unknown`; see [RDA's own texts](../translations.md#rdas-own-texts).
- If it keeps happening, check that the cache keeps guilds, channels,
  roles and the bot's member, and that the bot has the `GUILDS` intent;
  see [The cache](../cache.md).

## Seen as

The handler's log line at INFO, as for every [user error](user.md):
`error_code=permissions-unknown`, with what is missing.
