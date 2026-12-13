//! Context menu commands: entries in the "Apps" menu of a user or a
//! message (right-click, or long press on mobile). They take no options;
//! the target is the user or message the menu was opened on.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example context_menu
//! ```
//!
//! This version of RDA has no typed accessor for the target yet, so the
//! example reads it from the raw interaction payload (`data.target_id`
//! and `data.resolved`).

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::model::raw::RawValue;
use rda::prelude::*;

/// The `data` object of the interaction: Discord puts the target there.
fn data(ctx: &Ctx) -> Option<&RawValue> {
    ctx.interaction().payload.get("data")
}

/// The ID of the user or message the menu was opened on.
fn target_id(ctx: &Ctx) -> Result<&str> {
    data(ctx)
        .and_then(|data| data.get("target_id"))
        .and_then(RawValue::as_str)
        .ok_or_else(|| Error::internal("a context menu interaction without `data.target_id`"))
}

/// Shows when an account was created. Menu entries are named with
/// `user_menu` (or `message_menu`); the name may contain spaces and capital
/// letters.
#[command(user_menu = "Account age")]
async fn account_age(ctx: Ctx) -> Result {
    let user: UserId = target_id(&ctx)?
        .parse()
        .map_err(|_| Error::internal("the target is not a user ID"))?;
    // Every Discord ID holds the time it was created.
    let created = user.created_at().as_unix_millis() / 1000;
    ctx.reply(
        Reply::new()
            // `<t:..:R>` makes Discord show the time relative to now, in
            // the reader's time zone.
            .content(format!("<@{user}>'s account was created <t:{created}:R>."))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

/// Counts the words of a message.
#[command(message_menu = "Count words")]
async fn count_words(ctx: Ctx) -> Result {
    let id = target_id(&ctx)?;
    // The target message itself is in `data.resolved.messages`, keyed by
    // its ID.
    let content = data(&ctx)
        .and_then(|data| data.get("resolved"))
        .and_then(|resolved| resolved.get("messages"))
        .and_then(|messages| messages.get(id))
        .and_then(|message| message.get("content"))
        .and_then(RawValue::as_str)
        .unwrap_or_default();
    // The text of the message a menu is used on is sent even without the
    // privileged Message Content intent.
    // discord: developers/events/gateway.mdx, "Message Content Intent".
    let words = content.split_whitespace().count();
    ctx.reply(
        Reply::new()
            .content(format!("That message has {words} words."))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Client::builder(Token::from_env()?)
        // Context menu commands are registered like slash commands.
        .commands((account_age, count_words))
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}
