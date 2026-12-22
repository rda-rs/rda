# Buttons and forms

Now moderators can decide: **Approve** closes a suggestion, **Reject** asks
for a reason first.

You need: the bot from [Options and replies](options-and-replies.md).

## The program

This is the finished bot. Replace `src/main.rs` with:

<!-- file: examples/examples/suggestion_box.rs -->
```rust
//! The suggestion box from the guide's tutorial: `/suggest` posts an idea,
//! moderators approve it with a button or reject it with a reason. The
//! buttons keep working after a restart, because all they need is in their
//! custom ID.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example suggestion_box
//! ```

use rda::prelude::*;

/// Sends an idea to the server
#[command(guild_only)]
async fn suggest(
    ctx: Ctx,
    #[option(desc = "Your idea", min_length = 10, max_length = 1000)] idea: String,
) -> Result {
    let author = ctx.user_id();
    ctx.reply(
        Embed::new()
            .title("New suggestion")
            .description(idea)
            .field("From", author.mention().to_string()),
    )
    .component(Component::row([
        Button::success("Approve", approve::id(author)),
        Button::danger("Reject", reject::id(author)),
    ]))
    .await?;
    ctx.followup("Thanks! The moderators will look at it.")
        .ephemeral()
        .await?;
    Ok(())
}

/// Stops anyone who cannot manage the server.
fn ensure_moderator(ctx: &Ctx) -> Result {
    let moderator = ctx
        .user_permissions()
        .is_some_and(|permissions| permissions.contains(Permissions::MANAGE_GUILD));
    ensure!(moderator, "Only moderators can decide about suggestions.");
    Ok(())
}

/// A click on "Approve".
#[component("approve:{author}")]
async fn approve(ctx: ComponentCtx, author: UserId) -> Result {
    ensure_moderator(&ctx)?;
    ctx.update(format!(
        "✅ {} approved the idea of {}.",
        ctx.user_id().mention(),
        author.mention()
    ))
    .clear_components()
    .await?;
    Ok(())
}

/// The form a moderator fills in to reject an idea.
#[derive(Modal)]
#[modal(title = "Reject the suggestion")]
struct Rejection {
    #[input(label = "Reason", paragraph, max_length = 500)]
    reason: String,
}

/// A click on "Reject": opens the form.
#[component("reject:{author}")]
async fn reject(ctx: ComponentCtx, author: UserId) -> Result {
    ensure_moderator(&ctx)?;
    ctx.show_modal(Rejection::form(rejected::id(author))).await
}

/// The submitted form.
#[modal("rejected:{author}")]
async fn rejected(ctx: ModalCtx, form: Rejection, author: UserId) -> Result {
    ctx.update(format!(
        "❌ {} rejected the idea of {}: {}",
        ctx.user_id().mention(),
        author.mention(),
        form.reason
    ))
    .clear_components()
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?
        .commands(suggest)
        .components((approve, reject))
        .modals(rejected)
        .run()
        .await
}
```

Send a suggestion and click the buttons. Then stop the bot, start it again
and click a button of an old message: it still works.

## How a button finds its code

Discord sends a click with the button's *custom ID*, a short text you
choose. `#[component("approve:{author}")]` says: this function handles
every ID that starts with `approve:`, and the rest is the author.

`approve::id(author)` builds such an ID. Because the author travels in the
button itself, the bot has nothing to remember, and a restart loses
nothing. For more than a few values, keep the data in a database and put
only its key into the ID.

## Changing the message

`ctx.update(..)` edits the message the button is on. Only what you set
changes: here the text is added, the embed stays, and `clear_components()`
removes the buttons.

## Forms

`#[derive(Modal)]` turns a struct into a form. A `String` field must be
filled in; an `Option<String>` may stay empty. `show_modal` opens it, and
the function with the matching `#[modal(..)]` gets the answers.

A form has to be the first answer to a click, so open it before any slow
work.

## Who may click

Everyone in the channel sees the buttons, so the handlers check the
permission themselves with `ensure_moderator`. For commands you do not need
code: `#[command(permissions = MANAGE_GUILD)]` does it, see
[Who can use a command](command-permissions.md).

**Next:** [Put it online](put-online.md)
