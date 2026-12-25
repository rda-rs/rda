# Wait timed out

Code: `wait-timed-out` · `ErrorKind::WaitTimedOut` · nothing is shown to the user

## What happens

The bot waited for the user and the user did not answer in time: they
closed a modal without sending it, or did not click before the wait's
timeout. `error.culprit()` is `Culprit::User`.

## What to do

Usually nothing, so RDA logs it at DEBUG only. To tell the user, handle it in an error handler:

```rust
use rda::error::ErrorKind;
use rda::interaction::router::ErrorCtx;

Client::from_env()?
    .on_error(async |ctx: ErrorCtx| {
        if let ErrorKind::WaitTimedOut = ctx.error().kind() {
            // for example, say that the menu expired
        }
        ctx.reply_default().await;
        Ok(())
    })
```

A client has one error handler; if yours exists already, add the `if` to it.

Not to be confused with [handler timeout](handler-timeout.md), where the
bot's own handler ran too long.
