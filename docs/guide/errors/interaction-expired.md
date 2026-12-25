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
process answers each interaction.

RDA defers for you after 2.5 seconds, so a first answer that still comes
too late usually means that the whole program was held up, not only slow.

## Seen as

- When the **first** answer came too late: a warning "Discord refused the
  first answer to an interaction as too late", with the handler and how
  long it took. It is logged once per handler, then at DEBUG.
- When another process had answered already: a warning that "someone else
  had already answered an interaction", once.
- Later answers that find the token expired are logged at DEBUG only: a
  user who gave up is not an error of the bot.

See also: [Answering](../replying.md),
[handler timeout](handler-timeout.md).
