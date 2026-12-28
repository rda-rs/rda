# Reply to a command

| Call | What it does |
|---|---|
| `ctx.reply(..)` | The answer. After a defer it fills in the "thinking..." placeholder; after an answer it sends a followup. |
| `ctx.followup(..)` | An additional message after the first answer. |
| `ctx.defer()` / `ctx.defer_ephemeral()` | Shows "thinking..." before slow work. |
| `ctx.show_modal(..)` | Opens a form; must be the first answer. See [Components and modals](components-and-modals.md). |

`reply` and `followup` take a string or a whole `Reply`, and options can
be chained before the `.await`. These two send the same message:

```rust
# let ctx: Ctx = any();
ctx.reply("Only you can see this.").ephemeral().await?;

ctx.reply(Reply::new().content("Only you can see this.").ephemeral())
    .await?;
```

Awaiting an answer gives a `ReplyHandle` to the sent message. It works
the same for a slash command and a prefix command, for the first answer
and for a followup, so editing or deleting a reply needs one code path:

```rust
/// Counts down
#[command]
async fn countdown(ctx: Ctx) -> Result {
    let handle = ctx.reply("3...").await?;
    handle.edit("2...").await?;
    handle.edit("Lift-off!").await?;
    let message = handle.message().await?; // the `Message`, fetched if needed
    ctx.reply(format!("That was message {}.", message.id)).await?;
    Ok(())
}
```

| On a `ReplyHandle` | What it does |
|---|---|
| `.edit(..)` | Changes the message; only what you set changes. |
| `.delete()` | Deletes the message. |
| `.message()` | The `Message`; fetched from Discord when it was not returned. |
| `.followup(..)` | Sends another message after it. |
| `.wait_for_click()` | Waits for the next click on the message's buttons or menus (gateway bots). |
| `.clicks()` | Collects clicks on the message until a limit: `.max(n)`, `.timeout(..)`, `.idle(..)`. |

Interaction replies are reached with the interaction token, which works
for 15 minutes. After that a public reply is changed with the bot token;
an ephemeral reply can no longer be changed, and the call fails with an
error that says so.

Discord wants a first answer within three seconds. You rarely need to
defer by hand: a command that has not answered after 2.5 seconds is
deferred automatically, and your later `reply` fills in the placeholder.
Control this per command with `defer = off | auto | ephemeral`. The key
`ephemeral` makes every answer of the command visible only to the user.
Code that keeps the processor busy, such as drawing a picture, needs a
thread of its own: see
[Slow code and waiting](troubleshooting.md#slow-code-and-waiting).

```rust
# async fn build_report() -> Result<String> { Ok(String::new()) }
/// Builds a long report
#[command(ephemeral)]
async fn report(ctx: Ctx) -> Result {
    let text = build_report().await?; // after 2.5 seconds: "thinking..."
    ctx.reply(text).await?;
    ctx.followup("Run it again tomorrow for new numbers.").await?;
    Ok(())
}
```

Messages sent through RDA ping nobody unless you allow it, so a mention
such as `<@id>` in a reply shows the name without a notification.
