# Run code around every command

A [check](checks.md) belongs to one command. A **middleware** runs around all of
them: to log each use, to block a user, or to pause the bot.

```rust
use rda::middleware::{self, LogCommands};

const BLOCKED: [UserId; 1] = [UserId::new(80351110224678912).unwrap()];

Client::from_env()?
    .middleware(LogCommands)
    .middleware(middleware::command(async |ctx: Ctx, next| {
        if BLOCKED.contains(&ctx.user_id()) {
            return Err(Error::user("You cannot use this bot."));
        }
        next.run(ctx).await // goes on to the command
    }))
```

- `next.run(ctx)` runs the command. Without that call, the command does not run.
  An error made with `Error::user` is shown to the user.
- What you write after `next.run(ctx).await` runs when the command has ended. Its
  result tells whether it failed.
- The first middleware you add is the outermost: here every use is logged, also a
  blocked one.

## Buttons, forms and events

The example blocks commands only: each kind of handler has its own middleware.
A block list for everything uses `middleware::interaction`:

| Function | Runs around |
|---|---|
| `middleware::interaction` | everything a user does with the bot: commands, clicks, forms and autocomplete |
| `middleware::command` | commands, also those with a prefix |
| `middleware::component` | clicks on buttons and menus |
| `middleware::modal` | submitted forms |
| `middleware::autocomplete` | requests for suggestions |
| `middleware::event` | the handlers of an event |
| `middleware::outgoing` | every message the bot sends; it can change the text |

## Ready-made ones

- `LogCommands` writes one line per use to the [log](logs.md): the command, the
  user, the server, how long it took and whether it failed.
- `Timeout(secs(5))` stops commands that take longer.
- `IgnoreBots` skips messages and reactions of other bots.

## For some commands only

`#[command(middleware = ..)]` puts one around a single command, and
`app.middleware(..)` in a [plugin](plugins.md#plugins) around what the plugin
registers. Only `middleware::interaction` always runs for the whole bot.
