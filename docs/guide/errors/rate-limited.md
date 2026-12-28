# Rate limit wait too long

Code: `rate-limited` · `ErrorKind::RateLimited { retry_after, .. }` · the user sees the generic message

## What happens

RDA waits for Discord's rate limits by itself: a limited request is held
until it may go. This error means the wait would have been longer than
the request allows, so RDA gave up instead of blocking the handler.
`retry_after` says when it could have gone. How long a request may wait
depends on its priority: follow-ups, edits and other real-time requests
wait up to 10 seconds, background and bulk work up to 60. The first answer
to an interaction never waits.

## What to do

- A handler that hits this often sends too much at once (messages, edits,
  role changes in a loop): batch the requests, or move the work to a
  [job](../jobs.md), which may wait.
- For work that can wait, raise the request's limit with `.max_wait(..)`.
- Some limits have a code of their own: `error.http_error()` and its
  `code()` tell a channel's slowmode (20016) or the daily limit of new
  commands (30034) from the others.
- `error.retry_class()` is `RetryClass::After(retry_after)`, so a job
  retries at the right time.
- To answer differently, look for it in your bot's [error
  handler](../command-errors.md) (a client has only one):

```rust
use rda::error::ErrorKind;
use rda::interaction::router::ErrorCtx;

Client::from_env()?
    .on_error(async |ctx: ErrorCtx| {
        if let ErrorKind::RateLimited { retry_after, .. } = ctx.error().kind() {
            // tell the user when to try again
        }
        ctx.reply_default().await;
        Ok(())
    })
```

## Seen as

The handler's log line: `error_code=rate-limited` and a `docs` link to this page.
