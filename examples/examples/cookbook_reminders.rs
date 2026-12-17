//! Cookbook: `/remind` sends a reminder later, as a background job saved
//! in a store on disk, so a reminder is not lost when the bot restarts
//! before it is due.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_reminders
//! ```

use rda::jobs::Jobs;
use rda::model::format::TimestampStyle;
use rda::prelude::*;

/// What a reminder job needs. It is saved in the store, so keep its form
/// compatible: give fields added later `#[serde(default)]`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    user: UserId,
    text: String,
}

/// Sends a reminder. Retried with a growing wait if Discord fails.
#[rda::job(max_attempts = 5, timeout = secs(30))]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    let user = reminder.user.mention();
    reminder
        .channel
        .send(
            &ctx,
            // Messages ping nobody by default; this one may ping the user.
            Reply::new()
                .content(format!(
                    "{user}, you asked me to remind you: {}",
                    reminder.text
                ))
                .ping(user),
        )
        .await?;
    Ok(())
}

/// Reminds you of something later
#[command(name = "remind")]
async fn remind_me(
    ctx: Ctx,
    State(jobs): State<Jobs>,
    #[option(desc = "When, such as 10m, 2h or 1d")] after: Duration,
    #[option(desc = "What to remind you of", max_length = 500)] text: String,
) -> Result {
    rda::ensure!(
        after >= mins(1) && after <= days(7),
        "Pick a time from one minute up to a week."
    );
    let channel = ctx.channel_id().or_user("Use this in a channel.")?;
    let reminder = Reminder {
        channel,
        user: ctx.user_id(),
        text,
    };
    jobs.enqueue(remind, reminder).after(after).await?;
    // Shown as "in 2 hours", in the user's language and kept current.
    let due = Timestamp::from_wall(ctx.now().to_wall().saturating_add(after))
        .or_user("That is too far in the future.")?
        .format(TimestampStyle::Relative);
    ctx.reply(format!("I'll remind you {due}."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        // The store: one file on disk, opened by one process at a time.
        .store(Store::local("data/reminders.redb")?)
        // The client runs the jobs in the store, including those saved
        // before a restart.
        .jobs(remind)
        .commands(remind_me)
        .run()
        .await
}
