//! Ready-made prompts: a yes/no confirmation before a destructive action,
//! and a list shown one page at a time, eagerly or page by page as it is
//! needed.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example prompts
//! ```

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::interaction::prompt::Answer;
use rda::prelude::*;

/// Pretends to clear the channel's recent messages, after asking
#[command(guild_only)]
async fn clear(
    ctx: Ctx,
    #[option(desc = "How many messages", min = 1, max = 100)] count: i64,
) -> Result {
    // Only the user who ran the command can answer; the buttons are
    // disabled once they did or the time ran out.
    let answer = ctx
        .confirm(format!("Delete the last {count} messages?"))
        .yes("Delete")
        .no("Keep")
        .danger()
        .timeout(secs(30))
        .answer()
        .await?;
    let text = match answer {
        Answer::Yes => format!("Deleted {count} messages (not really, this is an example)."),
        Answer::No => "Nothing was deleted.".to_owned(),
        _ => "No answer, so nothing was deleted.".to_owned(),
    };
    ctx.followup(text).ephemeral().await?;
    Ok(())
}

/// Shows the planets, one per page
#[command]
async fn planets(ctx: Ctx) -> Result {
    let facts = [
        ("Mercury", "The smallest planet and the closest to the Sun."),
        ("Venus", "The hottest planet, under thick clouds."),
        ("Earth", "The only planet known to carry life."),
        ("Mars", "A cold desert with the tallest volcano."),
        (
            "Jupiter",
            "The largest planet, with a storm older than telescopes.",
        ),
        ("Saturn", "Famous for its bright rings."),
        ("Uranus", "It spins on its side."),
        ("Neptune", "The windiest planet."),
    ];
    let pages: Vec<Embed> = facts
        .into_iter()
        .map(|(name, fact)| {
            Embed::new()
                .title(name)
                .description(fact)
                .color(Color::BLURPLE)
        })
        .collect();
    // Buttons move between the pages until nobody clicked for five
    // minutes; then they are removed and the page shown stays.
    ctx.paginate(pages).await?;
    Ok(())
}

/// Counts up to a thousand, ten numbers per page
#[command]
async fn numbers(ctx: Ctx) -> Result {
    // A hundred pages are made only when they are shown.
    let paginator = Paginator::lazy(100, |page| async move {
        let first = page * 10 + 1;
        let lines: Vec<String> = (first..first + 10).map(|n| n.to_string()).collect();
        Ok(Embed::new().title("Numbers").description(lines.join("\n")))
    })
    .timeout(mins(2))
    .only_invoker(false);
    ctx.paginate(paginator).await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::builder(Token::from_env()?)
        .commands((clear, planets, numbers))
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}
