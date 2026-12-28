//! Scheduled tasks: work that the bot repeats by itself. One task keeps the
//! bot's status up to date, one posts a reminder every two hours, and
//! `/reminders` pauses and resumes the second one.
//!
//! A task is part of the code and starts with the bot. Work that somebody
//! asks for, to be done once, is a job: see `cookbook_reminders`. A task can
//! also run at fixed times, with the feature `cron`: every morning at nine is
//! `#[task(cron = "0 9 * * *", tz = "Europe/Berlin")]`.
//!
//! `REMINDER_CHANNEL` is the ID of the channel for the reminders:
//!
//! ```text
//! REMINDER_CHANNEL=... RDA_TOKEN=... cargo run -p rda-examples --example scheduled_tasks
//! ```

use std::sync::Arc;

use rda::prelude::*;

/// Where the reminders go.
struct ReminderChannel(ChannelId);

/// Shows in the bot's status how many servers it is in.
#[task(every = mins(5))]
async fn show_servers(ctx: TaskCtx, cache: Arc<Cache>) -> Result {
    // The first run starts with the bot, before its servers are known.
    ctx.ready().await?;
    let status = format!("over {} servers", cache.guild_count());
    ctx.set_presence(BotPresence::online().watching(status))
        .await
}

/// Posts a reminder. The first one comes two hours after the start, so that
/// restarts post nothing. A failed run is repeated up to three times.
#[task(every = hours(2), start_after = hours(2), retry(3, secs(5)))]
async fn stretch(ctx: TaskCtx, State(channel): State<ReminderChannel>) -> Result {
    channel
        .0
        .send(&ctx, "Time to stand up and stretch!")
        .await?;
    Ok(())
}

/// Turns the reminders on or off
// Until the bot restarts: a pause is not saved.
#[command(owners_only)]
async fn reminders(
    ctx: Ctx,
    #[option(desc = "Whether the bot posts reminders")] on: bool,
) -> Result {
    let task = ctx
        .tasks()
        .of::<stretch>()
        .or_user("There is no such task.")?;
    let answer = if on {
        task.resume()?;
        "The reminders are on."
    } else {
        task.pause()?;
        "The reminders are off."
    };
    ctx.reply(answer).ephemeral().await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    let channel = std::env::var("REMINDER_CHANNEL")
        .ok()
        .and_then(|id| id.parse().ok())
        .or_user("Set REMINDER_CHANNEL to the ID of a text channel.")?;
    Client::from_env()?
        .state(ReminderChannel(channel))
        .tasks((show_servers, stretch))
        .commands(reminders)
        .run()
        .await
}
