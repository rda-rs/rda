# Answer a prefix command

Check where a use came from with `ctx.origin()`:

```rust
# let ctx: Ctx = any();
match ctx.origin() {
    Origin::Interaction(_) => { /* a slash command */ }
    Origin::Message(message) => { /* message.content, message.author, .. */ }
    _ => {}
}
```

`ctx.interaction()` is an `Option`: `Some` for a slash use, `None` for a
message. Most handlers never need it: `ctx.user_id()`, `ctx.guild_id()`,
`ctx.channel_id()`, `ctx.command_name()` and the answers below work for
both. A slash-only helper that does need the interaction can turn the
`None` into the user error "This only works with the slash command.":

```rust
# let ctx: Ctx = any();
let interaction = ctx.interaction().ok_or_else(Error::needs_interaction)?;
```

`ctx.prefix()` is the prefix the user typed (`"!"`, or the bot's mention
followed by a space), `None` for a slash use. `ctx.invocation()` is the
whole invocation as typed, without the options: `"!cfg put"` when an
alias was used, `"/config set"` for the slash command. Use it in usage
messages, so they show the form the user knows:

```rust
# let ctx: Ctx = any();
ctx.reply(format!("Usage: `{} <key> <value>`", ctx.invocation())).await?;
```

For a message, the answers become channel messages:

| Call | From a message |
|---|---|
| `ctx.reply(..)` | A reply to the invoking message (without pinging its author) |
| `ctx.followup(..)` | A plain message in the channel |
| `ctx.defer()` | The typing indicator (up to 10 seconds, or until the bot sends a message) |
| `handle.edit(..)` / `handle.delete()` on the `ReplyHandle` an answer returns | Edits or deletes the channel message, with the same code as for a slash command |
| `.ephemeral()` / `#[command(ephemeral)]` | Follows `PrefixConfig::ephemeral`: `EphemeralFallback::Error` (the default) refuses with "This only works with the slash command.", `Dm` sends it as a DM, `Public` posts it normally |
| Views (`ctx.reply_view`, `ctx.open_view`), persistent Views, `ctx.wait_for_component`, `ctx.collect_components`, `handle.wait_for_click()` | Work as for a slash command: a click on the bot's message is an interaction, answered by the View, the wait or the `#[component]` handler. Owner and `only_invoker` checks use the message's author |
| `ctx.paginate(..)`, `ctx.confirm(..)` | Work as for a slash command (see the note on time limits below); `confirm(..).in_place()` fails with `ErrorKind::NeedsInteraction`, there is no click to update |
| `ctx.show_modal(..)`, `ctx.modal::<M>()`, Activities | Fail with `ErrorKind::NeedsInteraction`: Discord opens a modal or an Activity only as the answer to an interaction. Put a button on the reply and open the modal from its click (`click.modal::<M>()`), which is one |

A prefix use passes the same middleware and error handlers as a slash
use of the command: the global ones, its plugin's (including the
per-server switch of `App::toggleable`) and the command's own. Command
middleware therefore also see prefix uses; read them with methods that
work for both (`ctx.command_name()`, `ctx.user_id()`,
`ctx.channel_id()`, `ctx.guild_id()`); `ctx.interaction()` is `None` for
a message. In an error handler, `ErrorCtx::message()` gives the invoking
message and `ErrorCtx::reply` answers either kind of use.

Errors no handler takes are answered as a reply to the invoking
message: `❌` and the message for user errors, the generic text with a
reference for internal ones.

## Commands that take a while

`ctx.defer()` shows the typing indicator once, for up to ten seconds.
For longer work, keep it on with a guard: `ctx.typing_guard()` sends the
indicator again every eight seconds until the guard is dropped (or the
bot shuts down). `#[command(typing)]` does this for the whole run of a
prefix command, from the moment its options are read:

```rust
# async fn build_report() -> Result<String> { Ok(String::new()) }
/// Builds the monthly report
#[command(prefix, typing)]
async fn report(ctx: Ctx) -> Result {
    let text = build_report().await?; // the indicator is on meanwhile
    ctx.reply(text).await?;
    Ok(())
}
```

Outside a command, `channel.typing_guard(&ctx)?` (from the prelude's
`TypingExt`) does the same in any channel with any context. Discord
stops showing the indicator when the bot sends a message, and some
clients keep it a few seconds after the guard is dropped.

A prefix command runs like an event handler: in its channel's turn and
with the event handler time limit (60 seconds by default). Spawn work that
takes longer.

This matters for answers with components. A wait for a click, a View's
own clicks aside, runs inside the handler: while it waits, later
messages in the same channel wait too, and `paginate` and `confirm` stop
taking clicks a few seconds before the 60 seconds are up (they then
remove or disable their buttons). A View opened with `ctx.reply_view`
does not wait in the handler, so it is not limited this way: its clicks
are handled for five minutes after the last one. For a long wait, run it
in a task:

```rust
/// Asks before wiping
#[command(prefix)]
async fn wipe(ctx: Ctx) -> Result {
    let task = ctx.clone();
    let _ = ctx.spawn(async move {
        if let Ok(true) = task.confirm("Wipe every note?").await {
            let _ = task.followup("Wiped.").await;
        }
    });
    Ok(())
}
```
