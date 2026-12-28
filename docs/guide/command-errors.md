# Handle errors

A handler returns `rda::Result`. There are two kinds of error:

- **User errors** are meant for the user: wrong input, a missing
  permission, an unknown name. Create them with `rda::bail!("..")`,
  `rda::ensure!(condition, "..")` or `.or_user("..")` on an `Option` or
  `Result`. The user sees the message (prefixed with ❌).
- **Internal errors** are everything else, such as a failed request
  (`?` on any RDA call). The user sees a generic message with a short
  reference, and the details stay in your logs.

```rust
# let (tags, name): (std::collections::HashMap<String, String>, String) = any();
let text = tags
    .get(&name)
    .or_user(format!("There is no tag `{name}`."))?;
```

Never put internal details (paths, tokens, SQL) in a user error: it is
shown as is. To keep the cause for yourself, use
`.user_context("The list could not be saved.")?` on a failed call: the user
sees your sentence, and the log line has the cause under `causes`. A
message that is longer than Discord allows is cut.

A function that returns another error type, such as
`Box<dyn std::error::Error + Send + Sync>`, takes RDA's errors with
`.map_err(rda::Error::into_boxed)?`. Back in a handler, a user error is
still one. With the feature `anyhow`, `?` does it for `anyhow::Result`.

To log errors or answer differently, set an error handler on the client.
It has one: a second `.on_error(..)` replaces the first, so put everything
into the same handler:

```rust
use rda::interaction::router::ErrorCtx;

Client::from_env()?
    .on_error(async |ctx: ErrorCtx| {
        if !ctx.error().is_user() {
            eprintln!("command failed: {}", ctx.error());
        }
        ctx.reply_default().await;
        Ok(())
    })
```

## Error handlers per command, group and plugin

An error handler can also belong to one command, one group or one
plugin, and then sees only their errors. It is an
`async fn(ErrorCtx) -> Result`, given with the `on_error` key:

```rust
use rda::interaction::router::ErrorCtx;

async fn archive_offline(ctx: ErrorCtx) -> Result {
    if ctx.error().is_user() {
        return ctx.propagate(); // let the next handler deal with it
    }
    ctx.reply("The archive is offline. Try again in a few minutes.").await?;
    Ok(())
}

/// Searches the archive
#[command(on_error = archive_offline)]
async fn search(ctx: Ctx, query: String) -> Result {
    // ...
    Ok(())
}
```

- On a `#[group]`, `on_error = ..` gets the errors of every subcommand,
  after the subcommand's own handler.
- A plugin sets one with `app.on_error(..)` in its `build`; it gets the
  errors of the commands, components and modals the plugin registered, and of
  the Views and flows opened from them.
- The builders have the same: `.on_error(..)` on `CommandBuilder` and
  `GroupBuilder`.
- A command takes one `on_error`; giving the key twice is a compile
  error.

An error goes **inside-out**: first to the command's handler, then to
each group's on the way to it (the innermost first), then the plugin's
(and the plugins around it, when plugins add plugins), then the client's
`.on_error(..)`, and last to the default answer. Scopes without a
handler are skipped. The first handler that returns `Ok` ends the chain;
one that returns `ctx.propagate()` hands the error to the next. Wrapping
the error is allowed too: an `Err` made from `ctx.into_error()` (for
example with more context) goes on like `propagate`.

A handler that fails with an error of its own, or panics, is logged, and
the original error goes on to the next handler, so a bug in an error
handler never leaves the user without an answer. One that returns `Ok`
without answering gives them a short note. Rejections by the
command's own guards (missing permissions, a failed check, a cooldown)
are errors like any other and pass the same chain; `ctx.error().kind()`
tells them apart. Prefix uses of a hybrid command go through the same
handlers.
