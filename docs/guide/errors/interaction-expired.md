# Interaction expired

Code: `interaction-expired` · `ErrorKind::InteractionExpired` · nothing can be shown to the user

## What happens

An interaction can no longer be answered. Discord allows 3 seconds for
the first answer and 15 minutes for follow-ups; after that Discord answers
with error 10062 (unknown interaction), and the user sees Discord's own
"The application did not respond". Common causes:

- slow work (a database, an API) before the first answer;
- a blocked async runtime (a blocking call, an overloaded host);
- the same interaction answered twice, by two processes or two code paths.

## What to do

Defer early in handlers that may take long; deferring gives you the 15
minutes. Never block the async runtime (use
`tokio::task::spawn_blocking` for blocking work), and make sure only one
process answers each interaction. RDA logs this at DEBUG only: a user who
gave up is not an error of the bot.

See also: [Answering](../commands.md#answering),
[handler timeout](handler-timeout.md).
