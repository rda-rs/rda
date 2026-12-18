//! Components V2: messages laid out with containers, sections, text
//! displays, thumbnails, separators, media galleries and files instead
//! of content and embeds.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example components_v2
//! ```
//!
//! Then try `/release`, `/gallery` and `/report`. While developing, sync
//! to one test server instead (see `dev_guild` in the `slash_options`
//! example).

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::builders::component::{FileDisplay, MediaGallery, MediaItem, Separator, Thumbnail};
use rda::prelude::*;

const LOGO: &str = "https://cdn.discordapp.com/embed/avatars/0.png";

/// Shows the notes of a release
#[command]
async fn release(ctx: Ctx) -> Result {
    // A container is a box with an optional accent color, like an embed,
    // but it holds any layout component. Mixed component types go through
    // `Component::from`, or `.into()`.
    let notes = Container::new([
        // A section puts one to three texts next to an accessory: a
        // thumbnail or a button.
        Component::from(Section::new(
            [
                "# Version 1.4",
                "Faster startup, a new `/report` command and fewer pings.",
            ],
            Thumbnail::new(LOGO).description("The project logo"),
        )),
        // A separator adds space, with a line unless it is `invisible()`.
        Separator::new().large().into(),
        // Text displays take Markdown; all of a message's texts together
        // have up to 4000 characters.
        Component::text(
            "**Added**\n- Reports as files\n- Galleries\n\n**Fixed**\n- Duplicate pings",
        ),
        Section::new(
            ["Read the whole changelog on GitHub."],
            Button::link("Changelog", "https://github.com/rda-rs/rda"),
        )
        .into(),
    ])
    .accent_color(Color::BLURPLE);

    // Using any V2 component makes the reply a Components V2 message: RDA
    // sets the IS_COMPONENTS_V2 flag by itself. Such a message has no
    // `content` or embeds (adding them fails before sending), and Discord
    // never lets an edit turn the flag off again.
    ctx.reply(Reply::new().component(notes)).await?;
    Ok(())
}

/// Shows a few pictures
#[command]
async fn gallery(ctx: Ctx) -> Result {
    let pictures = (0..4).map(|number| {
        // The description is the alt text screen readers read; it has up
        // to 1024 characters. Without it RDA warns in debug builds.
        MediaItem::new(format!(
            "https://cdn.discordapp.com/embed/avatars/{number}.png"
        ))
        .description(format!("Default avatar number {number}"))
    });
    let reply = Reply::new()
        .component(Component::text("## Default avatars"))
        // One to ten images or videos.
        .component(MediaGallery::new(pictures))
        .component(Component::row([
            Button::link("More on avatars", "https://discord.com/developers/docs"),
        ]));
    ctx.reply(reply).await?;
    Ok(())
}

/// Sends a short report as a file
#[command]
async fn report(ctx: Ctx) -> Result {
    let text = format!("Report for {}\nEverything is fine.\n", ctx.user_id());
    // A V2 message shows an attachment only where a component points at
    // it: `FileDisplay::new("report.txt")` means `attachment://report.txt`.
    let reply = Reply::new()
        .component(Component::text("Your report is ready:"))
        .component(FileDisplay::new("report.txt"))
        .file(Upload::bytes("report.txt", text.into_bytes()));
    ctx.reply(reply).ephemeral().await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands((release, gallery, report))
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}
