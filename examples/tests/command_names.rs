//! `command-names` in this crate's `Cargo.toml` names commands and groups
//! that have no name of their own.

use rda::prelude::*;
use rda_test::bot::TestBot;

/// Shows the level roles
#[command]
async fn level_roles(ctx: Ctx) -> Result {
    ctx.reply("None yet").await?;
    Ok(())
}

/// Keeps its name
#[command(name = "keep_this")]
async fn kept(ctx: Ctx) -> Result {
    ctx.reply("Kept").await?;
    Ok(())
}

/// Shows an entry
#[command]
async fn show_entry(ctx: Ctx) -> Result {
    ctx.reply("An entry").await?;
    Ok(())
}

/// Looks things up
#[group(subcommands(show_entry))]
struct word_book;

#[rda::test]
async fn names_of_two_words_have_a_hyphen() -> Result {
    let bot = TestBot::new(|router| {
        router
            .register(level_roles)
            .register(kept)
            .register(word_book)
    });
    let answer = bot.slash("level-roles").send().await;
    answer.assert_replied_with("None yet");
    let answer = bot.slash("keep_this").send().await;
    answer.assert_replied_with("Kept");
    let answer = bot.subcommand("word-book", &["show-entry"]).send().await;
    answer.assert_replied_with("An entry");
    Ok(())
}
