//! Durable jobs on Workers: `/remind` saves a job in the `BotJobs` Durable
//! Object, whose alarm sends the reminder when it is due.

use rda::jobs::{Job, JobCtx, Jobs};
use rda::prelude::*;
// `#[durable_object]` expands to code that names `wasm_bindgen`.
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

/// What a reminder job carries.
#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    text: String,
}

/// Sends a reminder.
#[rda::job(max_attempts = 5)]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    reminder.channel.send(ctx.http()?, reminder.text).await?;
    Ok(())
}

/// Registers the bot's job types: the Worker and the Durable Object must
/// know the same ones.
pub(crate) fn register(jobs: Jobs) -> Jobs {
    jobs.register(remind)
}

/// Reminds you of something
#[command]
pub(crate) async fn remindme(
    ctx: Ctx,
    State(jobs): State<Jobs>,
    #[option(desc = "In how many minutes", min = 1, max = 10080)] minutes: i64,
    #[option(desc = "What to remind you of")] text: String,
) -> Result {
    let channel = ctx.channel_id().or_user("Use this in a channel.")?;
    let minutes = u64::try_from(minutes).unwrap_or(1);
    jobs.enqueue(remind, Reminder { channel, text })
        .after(mins(minutes))
        .await?;
    ctx.reply(format!("I'll remind you in {minutes} minutes."))
        .ephemeral()
        .await?;
    Ok(())
}

/// The Durable Object that keeps the jobs and runs them from its alarm
/// (bound as `JOBS` in wrangler.toml).
#[durable_object]
pub struct BotJobs(rda::workers::JobQueue);

impl DurableObject for BotJobs {
    fn new(state: worker::State, env: Env) -> Self {
        Self(rda::workers::JobQueue::new(state, env, |jobs, _env| {
            Ok(register(jobs))
        }))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }

    async fn alarm(&self) -> worker::Result<Response> {
        self.0.alarm().await
    }
}
