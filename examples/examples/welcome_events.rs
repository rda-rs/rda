//! Gateway events: greet members who join, say goodbye to those who leave,
//! answer messages, and collect reactions for a while.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example welcome_events
//! ```
//!
//! Member events need the privileged Server Members intent, and reading
//! message text needs the privileged Message Content intent: turn both on
//! for the bot in the Developer Portal (Bot › Privileged Gateway Intents),
//! or the bot stops at start-up with an error saying which one is missing.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::sync::Arc;

use rda::prelude::*;

/// The channel where Discord posts its own join messages (the server's
/// "system channel"), read from the cache.
fn system_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> {
    cache.guild(guild)?.structure().guild()?.system_channel_id
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        // The intents of the handlers below are added by themselves
        // (including Server Members for the member events); Message
        // Content affects no event of its own, so it is asked for here.
        .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        // The closure's first parameter selects the event; the others are
        // filled from the context: here the cache and the event context, which
        // sends through the client so its outgoing middleware apply.
        .on(
            async |member: GuildMemberAdd, cache: Arc<Cache>, ctx: EventCtx| {
                let Some(channel) = system_channel(&cache, member.guild_id) else {
                    return Ok(());
                };
                // Outgoing messages ping nobody by default, so the mention
                // shows the name without a notification.
                channel
                    .send(&ctx, format!("Welcome, {}!", member.user.id.mention()))
                    .await?;
                Ok(())
            },
        )
        .on(
            async |member: GuildMemberRemove, cache: Arc<Cache>, ctx: EventCtx| {
                if let Some(channel) = system_channel(&cache, member.guild_id) {
                    channel
                        .send(&ctx, format!("Goodbye, {}.", member.user.username))
                        .await?;
                }
                Ok(())
            },
        )
        // The bot's own messages never reach this handler, so it cannot
        // answer itself.
        .on(async |message: MessageCreate, ctx: EventCtx| {
            match message.content.as_str() {
                "!hello" => {
                    message.react(&ctx, "👋").await?;
                }
                "!count" => {
                    let sent = message
                        .reply("React to this message in the next 30 seconds!")
                        .await?;
                    let id = sent.id;
                    // Collects every reaction added to that message until
                    // the time is up (or 100 reactions came).
                    let reactions = ctx
                        .collect(move |reaction: &ReactionAdd| reaction.message_id == id)
                        .max(100)
                        .timeout(secs(30))
                        .await?;
                    message
                        .channel_id
                        .send(&ctx, format!("Time is up: {} reactions.", reactions.len()))
                        .await?;
                }
                _ => {}
            }
            Ok(())
        })
        // What happens to an error an event handler returns. Without this,
        // it is written to the log.
        .on_event_error(async |failed: EventErrorCtx| {
            println!("{} handler failed: {}", failed.event(), failed.error());
            Ok(())
        })
        .run()
        .await
}
