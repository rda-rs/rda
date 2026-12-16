//! Embeds: the rich boxes with a title, fields, a footer and a colored
//! stripe. Shows building one part by part, inline and block fields,
//! footers and authors with icons, colors from hex text, and several
//! embeds in one message.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example embeds
//! ```
//!
//! Then try `/account`, `/hex` and `/palette`. While developing, sync to
//! one test server instead (see `dev_guild` in the `slash_options`
//! example).

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::builders::embed::{EmbedAuthor, EmbedFooter};
use rda::prelude::*;

/// Shows when an account was made
#[command]
async fn account(ctx: Ctx, #[option(desc = "Whose account")] user: UserId) -> Result {
    // The creation time is part of every Discord ID. The embed shows it in
    // each viewer's own time zone; the builder never reads the clock.
    let created = Timestamp::from_wall(user.created_at());
    let mut embed = Embed::new()
        .title("Account")
        // Mentions in an embed show the name and never ping.
        .description(user.mention().to_string())
        // `inline_field` lets up to three fields sit side by side; `field`
        // puts one on its own line.
        .inline_field("ID", user.to_string())
        .inline_field("Asked by", ctx.user_id().mention().to_string())
        .field("Created", "See the time next to the footer.")
        // Plain text works for the footer and the author; their own types
        // add an icon or a link.
        .footer(EmbedFooter::new("Account lookup").icon("https://cdn.discordapp.com/embed/avatars/0.png"))
        .author(EmbedAuthor::new("RDA examples").url("https://github.com/rda-rs/rda"))
        .color(Color::BLURPLE);
    if let Some(created) = created {
        embed = embed.timestamp(created);
    }
    // An embed is a reply of its own; `Reply::new().content(..).embed(..)`
    // sends text with it. Discord's limits (256 characters in a title,
    // 25 fields, 6000 characters in all, ...) are checked before sending.
    ctx.reply(embed).await?;
    Ok(())
}

/// Shows a color
#[command]
async fn hex(
    ctx: Ctx,
    #[option(desc = "A color such as #5865F2", max_length = 7)] code: String,
) -> Result {
    let Some(color) = Color::from_hex(&code) else {
        ctx.reply("Write the color as six hex digits, such as `#5865F2`.")
            .ephemeral()
            .await?;
        return Ok(());
    };
    let embed = Embed::new()
        .title(color.to_string())
        .inline_field("Red", color.red().to_string())
        .inline_field("Green", color.green().to_string())
        .inline_field("Blue", color.blue().to_string())
        .color(color);
    ctx.reply(embed).await?;
    Ok(())
}

/// Shows Discord's brand colors
#[command]
async fn palette(ctx: Ctx) -> Result {
    let colors = [
        ("Blurple", Color::BLURPLE),
        ("Green", Color::GREEN),
        ("Yellow", Color::YELLOW),
        ("Fuchsia", Color::FUCHSIA),
        ("Red", Color::RED),
    ];
    // A message carries up to 10 embeds.
    let embeds = colors.into_iter().map(|(name, color)| {
        Embed::new()
            .title(name)
            .description(color.to_string())
            .color(color)
    });
    ctx.reply(
        Reply::new()
            .content("Discord's brand colors:")
            .embeds(embeds),
    )
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::builder(Token::from_env()?)
        .commands((account, hex, palette))
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}
