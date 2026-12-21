# Handler timeout

Code: `handler-timeout` · `ErrorKind::HandlerTimeout { limit }` · the user sees the generic message

## What happens

An interaction handler ran longer than its time limit (`limit`) and was
cancelled. The limit keeps a handler that hangs (a lost connection, a
deadlock) from holding resources forever.

## What to do

- Look for a call without a timeout of its own (an HTTP request, a lock);
  the log line names the handler.
- Work that really takes long belongs in a [task](../tasks.md) or a
  [job](../jobs.md): answer first ("Working on it..."), then edit the
  answer when the work is done.
- The limit is configurable with `WorkerConfig::timeout`.

Not to be confused with [wait timed out](wait-timed-out.md), where the
user did not answer in time.

## Seen as

The handler's log line: `error_code=handler-timeout` and a `docs` link to this page.
