# Background jobs

Some work should happen later, or must not be lost when it fails: a
reminder in ten minutes, a channel that is deleted after a day, a
welcome message that has to be retried when Discord has a hiccup. RDA
runs such work as **jobs**: typed tasks that are saved in the bot's
[store](settings.md#a-store), run by a worker, and retried until they
succeed.

## A job

A job is an `async fn` with the `#[job]` attribute. It takes the job
context and a payload, any type serde can serialize:

(Run `cargo add serde --features derive` first.)

```rust
use rda::jobs::{Job, JobCtx};
use rda::prelude::*;

#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    text: String,
}

/// Sends a reminder.
#[job(max_attempts = 5, timeout = secs(30))]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    reminder.channel.send(&ctx, reminder.text).await?;
    Ok(())
}
```

Shared state comes as further parameters, `State(db): State<Db>`, as in
every other handler; `Arc<Cache>`, `Resolver` and `Http` work too.

The job is saved under its function's name (`remind`); change it with
`name = "..."`. When you rename a job, list its old name so that the jobs
already saved still run: `#[job(former_names = ["remind"])]`. A newer build
of the bot reads the payload back too, so keep its form compatible: give new
fields `#[serde(default)]`.

## Running jobs

Give the bot a store and its jobs. The client saves the jobs in the
store and starts a worker with the shards:

```rust
# #[job]
# async fn remind(ctx: JobCtx, Job(text): Job<String>) -> Result { Ok(()) }
# #[job]
# async fn cleanup(ctx: JobCtx, Job(days): Job<u32>) -> Result { Ok(()) }
# /// Reminds you of something
# #[command]
# async fn remindme(ctx: Ctx) -> Result { Ok(()) }
use rda::store::Store;

Client::from_env()?
    .store(Store::local("data/bot.redb")?)
    .jobs((remind, cleanup))
    .commands(remindme)
    .run()
    .await?;
```

`Store::local` keeps the jobs in a file and needs
`cargo add rda --features local-store`. [Choose a store](stores.md) has the
others.

`.jobs(..)` takes one job function, a tuple of them or a `Jobs`
registry, and adds to the jobs given before, so plugins can register
their own with `app.jobs(..)`. The bot has one `Jobs`; a handler takes it
as `State<Jobs>`. Without a store, `build()` reports the missing store.
For settings of the whole registry (shard affinity, global limits), make
a `Jobs` yourself and give that; its store is then used:

```rust
# let store: Store = any();
# #[job]
# async fn remind(ctx: JobCtx, Job(text): Job<String>) -> Result { Ok(()) }
use rda::jobs::Jobs;

let jobs = Jobs::new(store).register(remind).global_limit("default", 4);
let client = Client::from_env()?.jobs(jobs).build()?;
```

A job that needs an answer from a person sends buttons and ends: see
[Asking from a job, a task or an event](waiting.md#asking-from-a-job-a-task-or-an-event).

## Enqueueing

Any handler can enqueue with a `State<Jobs>` parameter:

```rust
# use rda::jobs::Jobs;
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { channel: ChannelId, text: String }
# #[job]
# async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result { Ok(()) }
/// Reminds you of something
#[command]
async fn remindme(ctx: Ctx, State(jobs): State<Jobs>, minutes: u64, text: String) -> Result {
    let channel = ctx.channel_id();
    jobs.enqueue(remind, Reminder { channel, text })
        .after(mins(minutes))
        .await?;
    ctx.reply("I'll remind you.").await?;
    Ok(())
}
```

- `.after(duration)` or `.at(time)` delays the job; without either it
  runs at once.
- `.unique(key)` enqueues only if no job of the same type with that key
  is waiting or running, and returns the existing job's ID otherwise:
  one reminder per user with `.unique(user_id.to_string())`.
- `#[job(unique = args)]` does the same with the payload itself as
  the key: a job is not enqueued twice with an equal payload.
- Awaiting gives `Enqueued::Created(id)` or `Enqueued::Existing(id)`.
  `jobs.cancel(id)` removes a job that has not run yet.

## A schedule for each server

A [task](tasks.md) runs at one schedule for the whole bot. When each server
chooses its own time, let a job enqueue the next one before it does its work:

```rust
# use rda::jobs::{Job, JobCtx, Jobs};
# use rda::config::ConfigSection;
use rda::tasks::Cron;

/// What a server chose.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Digest {
    channel: Option<ChannelId>,
    cron: String, // such as "0 9 * * MON"
}

impl ConfigSection for Digest {
    const NAME: &'static str = "digest";
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Post {
    guild: GuildId,
    cron: String,
}

/// Enqueues the next post of a server.
async fn schedule(jobs: &Jobs, post: Post) -> Result {
    let now = jobs.store().kv().now().await?;
    let Some(at) = Cron::new(&post.cron, "Europe/Berlin")?.next_after(now) else {
        return Ok(());
    };
    let key = format!("{}:{}:{}", post.guild, post.cron, at.as_unix_millis());
    jobs.enqueue(digest, post).at(at).unique(key).await?;
    Ok(())
}

/// Posts the digest of a server.
#[job]
async fn digest(ctx: JobCtx, Job(post): Job<Post>, State(store): State<Store>) -> Result {
    let settings = GuildConfig::<Digest>::load(&store, post.guild).await?;
    let Some(channel) = settings.channel.filter(|_| settings.cron == post.cron) else {
        return Ok(()); // turned off, or another time was chosen
    };
    schedule(ctx.jobs(), post).await?;
    channel.send(&ctx, "Here is what happened this week.").await?;
    Ok(())
}
```

Call `schedule` when a server saves its settings. The jobs are in the store, so
nothing is needed when the bot starts.

- The key has the time in it. While a job runs, its own key is taken, so a job
  that enqueues itself under the same key, such as only the server's ID, gets
  itself back as `Existing`, and the schedule ends. With the time in the key,
  the next job is a new one, and a job that is tried again finds the next one
  already there.
- A job whose pattern is not the server's any more ends without a next one. So
  after a change only the new schedule goes on, and there is nothing to cancel.

## Failures and retries

A job that returns an error, panics or runs past its `timeout` is
retried after a wait that doubles each time (`backoff`, by default from
5 seconds up to an hour), with a random part so jobs that failed
together do not all retry at once. After `max_attempts` failed runs
(8 by default) the job moves to the dead jobs and the error is logged.
Return `Err(GiveUp::new("reason").into())` to end a job at once, when
another attempt cannot help.

An outage uses no attempts. When a job fails because its request never
got to Discord (no connection, a rate limit, a paused
[route](outages.md#rest-outages-and-circuit-breakers)), it runs again
after a wait that grows to five minutes, for up to 24 hours;
`outage_limit = hours(48)` in `#[job(..)]` changes that. A server error or
a timeout does use an attempt: the message may have been sent, so
`max_attempts` limits how often it can appear. Raise `max_attempts` for a job that must get its
message out even if that means sending it twice. A job with several steps
starts over each time: save its progress (see below), so that an outage in
the second step does not repeat the first.

Jobs run **at least once**, not exactly once: if the bot stops in the
middle of a job, the job runs again. Make a job's effects safe to repeat,
for example by checking whether the work is already done. For a message,
a nonce does it: Discord does not post a second message with the same
nonce within a few minutes, and gives the job the first one instead.

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { channel: ChannelId, text: String }
#[job]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    let message = Reply::new()
        .content(reminder.text)
        .nonce(ctx.idempotency_nonce("reminder"));
    reminder.channel.send(&ctx, message).await?;
    Ok(())
}
```

A message with a nonce is also sent again by itself after a network error.
A long job can
save its progress with `ctx.checkpoint(&progress)` and read it back on
the next attempt with `ctx.saved()`.

## Priorities

When more jobs are due than the worker can run at once, it picks them by
priority: `High`, then `Normal` (the default), `Low` and `Bulk`. A job
that waits moves up one level for every 10 minutes it is overdue, so
urgent work goes first without starving the rest. Set the priority of a
job type with `#[job(priority = Low)]`, or of one job with
`.priority(JobPriority::High)` when you enqueue it.

## Late jobs

A job can be picked up long after its time, for example when the bot
was offline. `ctx.late_by()` says how late the run is. The `misfire`
setting decides whether a late job still runs:

- `misfire = fire_now()` (the default) runs it however late.
- `misfire = fire_within(hours(1))` runs it only if it is at most an
  hour late.
- `misfire = skip()` runs it only if it is at most a minute late
  (`skip_after(duration)` sets another limit).

A job that is too late expires: it is removed without running and the
expiry is logged. It does not count as a failure.

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { channel: ChannelId, text: String }
/// Reminds a channel of something; pointless when more than an hour late.
#[job(misfire = fire_within(hours(1)))]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    let mut text = reminder.text;
    if ctx.late_by() > mins(5) {
        text.push_str(" (sorry, this reminder is late)");
    }
    reminder.channel.send(&ctx, text).await?;
    Ok(())
}
```

## Shutting down

When the bot shuts down, the worker stops taking new jobs and tells the
running ones through `ctx.stopping()`. They get 5 seconds to finish;
jobs still running after that are stopped and put back on the queue
without using up an attempt. A job that returns an error because it was
asked to stop is put back the same way. To give the jobs of one queue more
time, or to run fewer of them at once, use `Jobs::configure_workers`.

## Durability

Jobs live in the store: with `Store::in_memory` they are gone when the
bot restarts. Use `Store::local("data/bot.redb")?` (feature
`local-store`) to keep them on disk, or use `Store::redis` or `Store::postgres` (features `redis` and `postgres`) to share them between
[several processes](several-processes.md); with those, a job
enqueued in one process wakes the workers of the others at once. A job's claim is renewed while it runs, so a long job is not
taken over; if the bot dies, its jobs run again once their claims lapse
(30 seconds by default).

To see what waits, try dead jobs again or run the jobs in another process, see
[Look after your jobs](job-operations.md).
