# Internal error

Code: `internal` · `ErrorKind::Internal` · the user sees a generic message with a reference

## What happens

An error that is not meant for the user reached the handler through `?`:
a failed database query, a file that cannot be read, a bug. The user sees
a generic message with a short reference; the log line has the same
reference, the handler's name and the whole error chain.

## What to do

1. Search the logs for the reference the user reported.
2. Fix the cause, or turn failures the user can do something about into
   a [user error](user.md) with `.or_user("..")`.
3. To answer differently, add an error handler; see
   [Errors](../command-errors.md).

Without a `tracing` subscriber RDA prints the errors of commands, buttons
and forms to standard error; set one up as shown in [Logs](../logs.md) to
see everything else as well.

## Seen as

The handler's log line: `error_code=internal` and a `docs` link to this page.
