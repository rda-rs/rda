//! Cookbook: `/remind` sends a reminder later, as a background job saved
//! in a store on disk, so a reminder is not lost when the bot restarts
//! before it is due.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_reminders
//! ```

use std::sync::Arc;

use rda::jobs::Jobs;
use rda::prelude::*;
use rda::store::Store;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::LocalStore;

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
            ctx.http()?,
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
    #[option(desc = "In how many minutes", min = 1, max = 10080)] minutes: i64,
    #[option(desc = "What to remind you of", max_length = 500)] text: String,
) -> Result {
    let channel = ctx.channel_id().or_user("Use this in a channel.")?;
    let reminder = Reminder {
        channel,
        user: ctx.user_id(),
        text,
    };
    jobs.enqueue(remind, reminder)
        .after(mins(minutes.unsigned_abs()))
        .await?;
    ctx.reply(format!("I'll remind you in {minutes} minutes."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    // The store: one file on disk, opened by one process at a time.
    let clock = Arc::new(RealClock::new());
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let backend = LocalStore::open("data/reminders.redb", clock.clone(), runtime)?;
    Client::from_env()?
        .store(Store::new(backend, clock))
        // The client runs the jobs in the store, including those saved
        // before a restart.
        .jobs(remind)
        .commands(remind_me)
        .run()
        .await
}
