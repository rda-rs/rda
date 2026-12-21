# Missing access

Code: `missing-access` · `ErrorKind::MissingAccess` · the user sees the generic message

## What happens

Discord refused a request with error 50001: the bot cannot see the
resource at all. Usually the channel is private and the bot lacks View
Channel there (threads of such a channel included), or the bot is no
longer in the server.

## What to do

Give the bot View Channel (and Read Message History to read messages) in
that channel, or check that it is still in the server. With
[missing permissions](missing-permissions.md) the bot sees the resource
but may not do the action; here it cannot see it.

## Seen as

The handler's log line: `error_code=missing-access` and a `docs` link to this page.
