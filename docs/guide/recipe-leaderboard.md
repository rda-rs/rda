# Leaderboard

Counts the messages each member sends and shows the most active members
of the server with `/leaderboard`, ten per page, with buttons to turn the
pages.

**Needs:** the **Server Messages** intent (`GUILD_MESSAGES`), which the
`MessageCreate` handler asks for by itself. It is not privileged, and
counting needs no message text, so the privileged Message Content intent
is not needed. The bot needs View Channel in the channels it should count.

<!-- file: examples/examples/cookbook_leaderboard.rs -->
```rust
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
                && !message.author.is_bot()
            {
                let mut counts = activity.0.lock().expect("activity lock");
                *counts.entry((guild, message.author.id)).or_default() += 1;
            }
            Ok(())
        })
        .run()
        .await
}
```

Notes:

- The counts live in memory (`State`) and start over at every restart.
  Keep them in a database for a real leaderboard; the command stays the
  same.
- `ctx.paginate(pages)` shows the first page with first, previous, next
  and last buttons. Only the user who ran the command can turn the pages,
  and the buttons are removed after five minutes without clicks. With many
  pages, `Paginator::lazy` makes each page only when it is shown. See
  [Confirmations and pages](prompts.md).
- Members who left the server still show, by their mention. Messages of
  other bots are not counted; the bot's own messages never reach its
  handlers.
