# Reminders

`/remind` sends the user a reminder in the same channel after a time
such as `10m`, `2h` or `1d` (a `Duration` option). The reminder is a background job saved in a store on disk, so it
is sent even if the bot restarts in between.

**Needs:** no intents. In the channel, the bot needs Send Messages. The
store is one file (`data/reminders.redb`), opened by one process at a
time; it needs the `local-store` feature of `rda`, and `serde` for the
job's payload:

```sh
cargo add rda --features local-store
cargo add serde --features derive
```

<!-- file: examples/examples/cookbook_reminders.rs -->
```rust
use rda::jobs::Jobs;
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
#[job(max_attempts = 5, timeout = secs(30))]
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
    let channel = ctx.channel_id();
    let reminder = Reminder {
        channel,
        user: ctx.user_id(),
        text,
    };
    jobs.enqueue(remind, reminder).after(after).await?;
    // Shown as "in 2 hours", in the user's language and kept current.
    let due = (ctx.now() + after).relative();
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
```

Notes:

- Jobs run at least once: a bot that stops while sending can send a
  reminder twice after the restart. For reminders that is fine; see
  [Background jobs](job-failures.md) for work that must not
  repeat.
- A reminder that came due while the bot was offline is sent when it
  starts again. Its payload is read back by newer builds of the bot, so
  give fields added later `#[serde(default)]`.
- A reminder that comes due while Discord cannot be reached waits for the
  end of the [outage](job-failures.md), for up to a day.
- The reminder pings the user on purpose (`Reply::ping`); without it the
  mention would only show the name.
- For a time of day instead of a wait, take a `TimeZone` option (feature
  `cron`): `zone.parse("18:30", ctx.now())` is the next half past six there,
  and `jobs.enqueue(..).at(moment)` runs the job at that moment.
- If the channel is deleted or the bot loses access, sending fails and the
  job is retried up to `max_attempts` times before it moves to the dead
  jobs.
- For a bot of several processes, use a shared store such as
  `Store::redis(..)` instead of a file.
