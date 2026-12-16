//! Cookbook: counts the messages each member sends and shows the most
//! active members with `/leaderboard`, ten per page, with buttons to turn
//! the pages.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_leaderboard
//! ```

use std::collections::HashMap;
use std::sync::Mutex;

use rda::prelude::*;

/// Messages per member of every server. In memory, so the counts start
/// over when the bot restarts; a real bot would keep them in a database.
#[derive(Default)]
struct Activity(Mutex<HashMap<(GuildId, UserId), u64>>);

/// Shows the most active members of this server
#[command(guild_only)]
async fn leaderboard(ctx: Ctx, State(activity): State<Activity>) -> Result {
    let guild = ctx.guild_id()?;
    let mut ranking: Vec<(UserId, u64)> = activity
        .0
        .lock()
        .expect("activity lock")
        .iter()
        .filter(|((server, _), _)| *server == guild)
        .map(|((_, user), count)| (*user, *count))
        .collect();
    rda::ensure!(!ranking.is_empty(), "Nobody has written anything yet.");
    ranking.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    let pages: Vec<Embed> = ranking
        .chunks(10)
        .enumerate()
        .map(|(page, members)| {
            let lines: Vec<String> = members
                .iter()
                .enumerate()
                .map(|(row, (user, count))| {
                    format!(
                        "**{}.** {} · {count} messages",
                        page * 10 + row + 1,
                        user.mention()
                    )
                })
                .collect();
            Embed::new()
                .title("Most active members")
                .description(lines.join("\n"))
                .color(Color::BLURPLE)
        })
        .collect();
    // One page is sent without buttons; more get first, previous, next
    // and last buttons until nobody clicked for five minutes.
    ctx.paginate(pages).await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(leaderboard)
        .state(Activity::default())
        // Counting needs no message text, so no privileged intent.
        .on(async |message: MessageCreate, State(activity): State<Activity>| {
            if let Some(guild) = message.guild_id
                && message.author.bot != Some(true)
            {
                let mut counts = activity.0.lock().expect("activity lock");
                *counts.entry((guild, message.author.id)).or_default() += 1;
            }
            Ok(())
        })
        .run()
        .await
}
