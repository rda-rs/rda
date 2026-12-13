//! Context menu commands: entries in the "Apps" menu of a user or a
//! message (right-click, or long press on mobile). They take no options;
//! the target is the user or message the menu was opened on.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example context_menu
//! ```
//!
//! A `Target<User>` or `Target<Message>` parameter is the user or message
//! the menu was opened on; Discord sends it with the interaction.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::model::format::TimestampStyle;
use rda::model::timestamp::Timestamp;
use rda::prelude::*;

/// Shows when an account was created. Menu entries are named with
/// `user_menu` (or `message_menu`); the name may contain spaces and capital
/// letters.
#[command(user_menu = "Account age")]
async fn account_age(ctx: Ctx, target: Target<User>) -> Result {
    // Every Discord ID holds the time it was created.
    let created = Timestamp::from_wall(target.id.created_at())
        .ok_or_else(|| Error::internal("the account creation time is out of range"))?;
    ctx.reply(
        Reply::new()
            // A formatted timestamp shows in the reader's time zone and
            // language; `Relative` reads like "3 years ago".
            .content(format!(
                "{}'s account was created {}.",
                target.id.mention(),
                created.format(TimestampStyle::Relative)
            ))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

/// Counts the words of a message.
#[command(message_menu = "Count words")]
async fn count_words(ctx: Ctx, target: Target<Message>) -> Result {
    // The text of the message a menu is used on is sent even without the
    // privileged Message Content intent.
    // discord: developers/events/gateway.mdx, "Message Content Intent".
    let words = target.content.split_whitespace().count();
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
