//! Cookbook: cooldowns. `/daily` once a day per user, `/fortune` three
//! times a minute per channel, and `/suggest`, whose cooldown only counts
//! uses that went through.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_cooldowns
//! ```

use rda::interaction::cooldown::Cooldown;
use rda::prelude::*;

/// Collects your daily reward
#[command(cooldown = per_user(hours(24)))]
async fn daily(ctx: Ctx) -> Result {
    ctx.reply("You collected 100 coins. Come back tomorrow!")
        .await?;
    Ok(())
}

/// Tells your fortune
#[command(cooldown = per_channel(mins(1)).uses(3))]
async fn fortune(ctx: Ctx) -> Result {
    const FORTUNES: &[&str] = &[
        "A pleasant surprise is waiting for you.",
        "Today is a good day to finish what you started.",
        "Someone will ask you for advice soon.",
    ];
    // Not random, but different for every use.
    let index = ctx.id().get() % FORTUNES.len() as u64;
    ctx.reply(FORTUNES[index as usize]).await?;
    Ok(())
}

/// The cooldowns a handler checks itself, kept in the bot's state so
/// their counts last between uses.
struct Cooldowns {
    suggest: Cooldown,
}

/// Sends a suggestion to the team
#[command(guild_only)]
async fn suggest(
    ctx: Ctx,
    State(cooldowns): State<Cooldowns>,
    #[option(desc = "Your idea", max_length = 1000)] idea: String,
) -> Result {
    // A suggestion that is rejected does not use up the cooldown, because
    // the check comes after the validation.
    rda::ensure!(
        idea.split_whitespace().count() >= 3,
        "Please describe your idea in a few words."
    );
    ctx.check_cooldown(&cooldowns.suggest).await?;
    ctx.reply("Thanks, the team will read your suggestion.")
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands((daily, fortune, suggest))
        .state(Cooldowns {
            suggest: Cooldown::per_member(mins(10)),
        })
        .run()
        .await
}
