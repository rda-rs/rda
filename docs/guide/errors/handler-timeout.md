# Handler timeout

Code: `handler-timeout` · `ErrorKind::HandlerTimeout { limit }` · the user sees the generic message

## What happens

A handler ran longer than its time limit (`limit`) and was cancelled. The
limit is

- 14 minutes for an interaction, a little less than the 15 minutes in which
  Discord accepts answers. Change it with
  `ClientBuilder::interaction_timeout(..)`,
- one minute for an event handler and a prefix command.
  [Waiting](../waiting.md) for a user does not count. Change it with
  `ClientBuilder::event_handler_timeout(..)`.

It keeps a handler that hangs (a lost connection, a
deadlock) from holding resources forever.

## What to do

- Look for a call without a timeout of its own (an HTTP request, a lock);
  the log line names the handler.
- Work that really takes long belongs in a [task](../tasks.md) or a
  [job](../jobs.md): answer first ("Working on it..."), then edit the
  answer when the work is done.
- A bot that receives its [interactions over
  HTTP](../http-interactions.md) can change the limit with
  `HttpBot::builder(..).handler_timeout(..)`.

Not to be confused with [wait timed out](wait-timed-out.md), where the
user did not answer in time.

## Seen as

The handler's log line: `error_code=handler-timeout` and a `docs` link to this page.
