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

The job is saved under its function's name (`remind`); change it with
`name = "..."`. Renaming a job orphans the jobs that are already saved,
and the payload is read back by a newer build of the bot, so keep its
form compatible: give new fields `#[serde(default)]`.

## Changing a payload

Jobs are saved with the version of their payload, so a newer build can
read the jobs an older one saved. Adding a field with `#[serde(default)]`
needs no new version. For a change that is not compatible, raise the
version and keep the old payload types, each converting into the next
with `From`:

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct ReminderV1 { text: String }
# #[derive(serde::Serialize, serde::Deserialize)]
# struct ReminderV2 { text: String }
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { text: String }
# impl From<ReminderV1> for ReminderV2 { fn from(v: ReminderV1) -> Self { Self { text: v.text } } }
# impl From<ReminderV2> for Reminder { fn from(v: ReminderV2) -> Self { Self { text: v.text } } }
#[job(version = 3, migrate_from = [ReminderV1, ReminderV2])]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    // ..
#     Ok(())
}
```

Here a job saved as version 1 is read as `ReminderV1`, converted into a
`ReminderV2` and then into a `Reminder`. While an older and a newer build
run side by side, the older one leaves jobs of the newer version alone.
A job whose type no running build knows is retried every minute and
moves to the dead jobs a day after a worker first met it. That first
sighting is noted in the job's errors in the store, so the day counts
across workers and restarts.

## Running jobs

Give the bot a store and its jobs. The client saves the jobs in the
store and starts a worker with the shards:

```rust
# let url = "redis://127.0.0.1/";
# #[job]
# async fn remind(ctx: JobCtx, Job(text): Job<String>) -> Result { Ok(()) }
# #[job]
# async fn cleanup(ctx: JobCtx, Job(days): Job<u32>) -> Result { Ok(()) }
# /// Reminds you of something
# #[command]
# async fn remindme(ctx: Ctx) -> Result { Ok(()) }
use rda::store::Store;

let client = Client::from_env()?
    .store(Store::redis(url).await?)
    .jobs((remind, cleanup))
    .commands(remindme)
    .build()?;
```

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

## Failures and retries

A job that returns an error, panics or runs past its `timeout` is
retried after a wait that doubles each time (`backoff`, by default from
5 seconds up to an hour), with a random part so jobs that failed
together do not all retry at once. After `max_attempts` failed runs
(8 by default) the job moves to the dead jobs and the error is logged.
Return `Err(GiveUp::new("reason").into())` to end a job at once, when
another attempt cannot help.

Jobs run **at least once**, not exactly once: if the bot stops in the
middle of a job, the job runs again. Make a job's effects safe to repeat,
for example by checking whether the work is already done. A long job can
save its progress with `ctx.checkpoint(&progress)` and read it back on
the next attempt with `ctx.saved()`.

## Bulk jobs

Work over many items, such as giving a role to every member on a list,
runs as one job in chunks with `ctx.bulk`. It saves the position after
every chunk, so a failure, a restart or a shutdown costs at most one
chunk:

```rust
# use rda::jobs::Chunk;
# #[derive(serde::Serialize, serde::Deserialize)]
# struct GrantRole { guild: GuildId, role: RoleId, members: Vec<UserId> }
#[job(priority = Bulk, timeout = hours(1))]
async fn grant_role(ctx: JobCtx, Job(task): Job<GrantRole>) -> Result {
    let total = task.members.len();
    ctx.bulk(Some(total as u64), |cursor: Option<usize>| {
        let (ctx, task) = (ctx.clone(), &task);
        async move {
            let start = cursor.unwrap_or(0);
            let end = (start + 100).min(total);
            for &member in &task.members[start..end] {
                ctx.http().api().add_guild_member_role(task.guild, member, task.role).await?;
            }
            let done = (end - start) as u64;
            Ok(if end == total { Chunk::finished(done) } else { Chunk::next(end, done) })
        }
    })
    .await?;
    Ok(())
}
```

The closure gets the cursor to start at (`None` the first time) and
returns `Chunk::next(cursor, done)` or `Chunk::finished(done)`. A chunk
that failed runs again on the retry; chunks that finished do not. When
the bot shuts down, `bulk` saves the position and returns
`ctx.interrupted()`, so the job continues later without using up an
attempt. `jobs.list(..)` shows how far each bulk job has got:
`job.progress()` gives the items done and the total, and
`job.bulk_progress::<usize>()` the cursor too.

### Pacing the requests

A bulk job that sends one request after the other is slow; one that
sends them all at once runs into Discord's rate limits. `ctx.pacer()`
finds the speed in between. Send the requests through it and it decides
how many run at once on each route: one at first, one more after every
20 requests that did not wait for the rate limit (up to the remaining
count Discord reports), half as many after a request that waited over a
second for the rate limiter, was answered with a 429 (even one the client
retried successfully) or was refused for the rate limit. It reads these
from what the REST client reports about each request, so a slow network
never slows the job down by mistake. Its requests go out with bulk
priority, so users' commands always go first, and never wait past the
job's timeout. `each` runs a batch of items through it:

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct GrantRole { guild: GuildId, role: RoleId, members: Vec<UserId> }
# let (ctx, task, guild, role): (JobCtx, GrantRole, GuildId, RoleId) = any();
# let (start, end): (usize, usize) = any();
let (http, pacer) = (ctx.http().clone(), ctx.pacer().clone());
let done = ctx
    .pacer()
    .each(task.members[start..end].to_vec(), move |member| {
        let (http, pacer) = (http.clone(), pacer.clone());
        async move {
            pacer.send(http.api().add_guild_member_role(guild, member, role)).await?;
            Ok(())
        }
    })
    .await?;
```

The first failure stops the batch; the retry continues from the last
checkpoint, so keep the requests safe to repeat (adding a role twice is
fine).

## Priorities

When more jobs are due than the worker can run at once, it picks them by
priority: `High`, then `Normal` (the default), `Low` and `Bulk`. A job
that waits moves up one level for every 10 minutes it is overdue, so
urgent work goes first without starving the rest. Set the priority of a
job type with `#[job(priority = Low)]`, or of one job with
`.priority(JobPriority::High)` when you enqueue it.

## Queues

Every job type belongs to a queue, `default` unless it names another:

```rust
#[job(queue = "mail")]
async fn send_digest(ctx: JobCtx, Job(user): Job<UserId>) -> Result {
    // ..
#     Ok(())
}
```

Each queue gets its own worker (the client starts one per queue), so a
pile of slow digests does not hold up reminders. `jobs.list(..)`,
`jobs.stats()` and `jobs.cancel(id)` cover every queue;
`JobFilter::new().queue("mail")` and `jobs.queue_stats("mail")` look at
one. The `/metrics` gauges are labelled with the queue's name.

## Limiting a queue across processes

Each worker runs at most its `concurrency` of jobs at once, so a bot
with four processes runs four times as many. When an outside service
allows only a few calls at a time, cap the queue for the whole bot:

```rust
# use rda::jobs::Jobs;
# let store: Store = any();
# #[job]
# async fn export_report(ctx: JobCtx, Job(guild): Job<GuildId>) -> Result { Ok(()) }
let jobs = Jobs::new(store).register(export_report).global_limit("exports", 2);
```

Workers take a slot (a lease in the store) before they pick up a job of
the queue and give it back when the job ends. A slot of a process that
died frees up once its lease lapses (the worker's `visibility`, 30
seconds by default). Set the same limit in every process.

## Running a job where its shard runs

A bot split over several processes runs each guild's shard in one of
them. A job that needs the guild's cache or its shard's gateway
connection can be sent there: make the jobs shard-affine and enqueue
with the guild.

```rust
# use rda::jobs::Jobs;
# let (store, guild): (Store, GuildId) = any();
# #[job]
# async fn refresh_roles(ctx: JobCtx, Job(guild): Job<GuildId>) -> Result { Ok(()) }
let jobs = Jobs::new(store).register(refresh_roles).shard_affine();
// in a handler:
jobs.enqueue(refresh_roles, guild).guild(guild).await?;
```

The job is saved in its queue's part for the guild's shard, and only
the process running that shard picks it up (each client starts a worker
per queue and shard it runs). Jobs enqueued without a guild go to the
queue itself, which every process runs. Every process must use
`shard_affine` alike; a shard's jobs wait while no process runs it.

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

## Catching up after an outage

When the bot comes back after hours offline, thousands of jobs can be
due at once. A worker whose oldest due job has waited longer than
twice its poll interval (one minute by default) switches to catch-up
mode until it is back on time:

- It starts jobs at a steady pace instead of all at once: at most 20
  per second, and no more than half of what the REST rate limit leaves
  for background work (7.5 per second with Discord's default limit of
  50 requests per second). Replies to users keep their share.
- It takes due jobs guild by guild in turn. A guild with 100,000
  overdue reminders does not hold back the reminders of the other
  guilds; within a guild, jobs keep their order.

A job's guild is its *partition*: `.guild(guild)` sets it when you
enqueue, `.partition(id)` sets any other 64-bit key (a user ID for DM
reminders, say). Jobs without one share a partition.

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { channel: ChannelId, text: String }
# #[job]
# async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result { Ok(()) }
# let (jobs, reminder, guild): (rda::jobs::Jobs, Reminder, GuildId) = any();
jobs.enqueue(remind, reminder).guild(guild).after(hours(2)).await?;
```

`jobs.is_catching_up()` and the `rda_jobs_catch_up{queue}` metric show
the mode. Change the pace, or turn it off for jobs that do not call
Discord, with `CatchUp`:

```rust
# use rda::jobs::{CatchUp, Jobs};
# let (store, http): (Store, Http) = any();
let jobs = Jobs::new(store)
    .catch_up(CatchUp::new().lag(mins(5)).rate(5, secs(1)));
// For one worker you start yourself:
let worker = jobs.worker(http).catch_up(CatchUp::disabled());
```

Fairness works on the jobs a worker has claimed: in catch-up mode it
claims 64 due jobs ahead (`CatchUp::window`) and picks among them. If a
single guild's backlog is due before everything else and fills the
whole window, that guild still goes first until other guilds' jobs come
into view; a larger window helps, at the cost of holding more claims.

## Dead jobs

A job that cannot succeed is not thrown away. When its attempts are used
up, when it gives up, or when its saved payload cannot be read (for
example after an incompatible change to the payload type), it moves to
the dead jobs with its payload, the reason and its last ten errors:

```rust
# let jobs: rda::jobs::Jobs = any();
for job in jobs.dead(50).await? {
    println!("{} {:?}: {}", job.id, job.name, job.reason);
    for error in &job.errors {
        println!("  attempt {}: {}", error.attempt, error.message);
    }
}
```

Once the cause is fixed, `jobs.retry_dead(id)` puts a job back on the
queue with all its attempts available again, and
`jobs.retry_all_dead(Some("remind"), None)` does so for every dead job
of a type (`None` for all of them; give a time instead of the second
`None` to put back only the jobs that died since then);
`jobs.delete_dead(id)` removes one. Dead jobs are deleted after 30
days; change that with the worker's `dead_retention`.

`jobs.dead(50)` gives the first 50; `jobs.list_dead(&filter)` pages
through all of them, as `jobs.list` does below.

## Looking into the queue

`jobs.list` pages through the jobs that are waiting or running. A
`JobFilter` picks a job type, a state (`Scheduled`, `Due` or `Running`)
and the page size (50 by default, at most 1000); each page's `next`
continues the listing:

```rust
# use rda::jobs::{JobFilter, JobState};
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Reminder { channel: ChannelId, text: String }
# let jobs: rda::jobs::Jobs = any();
let mut filter = JobFilter::new().name("remind").state(JobState::Due);
loop {
    let page = jobs.list(&filter).await?;
    for job in &page.items {
        let reminder: Reminder = job.payload_as()?;
        println!("{} attempt {}: {}", job.id, job.attempt, reminder.text);
    }
    let Some(next) = page.next else { break };
    filter = filter.after(next);
}
```

`jobs.stats()` counts the jobs by state and tells how long the oldest
due job has waited (`oldest_due_lag`): a lag that keeps growing means
the workers do not keep up. `jobs.counters()` counts what this process
enqueued, claimed and how the runs ended (done, retried, put back,
cancelled, dead, expired, or lost to another worker). Their fields are
the `jobs_*` metrics of `rda::metrics` (`JOBS_DUE`,
`JOBS_FINISHED_TOTAL`, ...); export them under those names.

A completed job is removed from the store at once, so it does not show
up in a listing; the counters keep track of how many completed.

From a terminal, [`rda jobs`](cli.md#rda-jobs-background-jobs) does the
same without writing code: `rda jobs stats`, `rda jobs ls`, `rda jobs
dead`, `rda jobs inspect <ID>`, `rda jobs retry <ID>`, `rda jobs cancel
<ID>`, `rda jobs purge --older-than 7d` and `rda jobs progress` for bulk
jobs. It runs the bot's own binary, which answers through the `Jobs`
given to its client builder and exits without connecting.

## Shutting down

When the bot shuts down, the worker stops taking new jobs and tells the
running ones through `ctx.stopping()`. They get 5 seconds to finish;
jobs still running after that are stopped and put back on the queue
without using up an attempt. A job that returns an error because it was
asked to stop is put back the same way.

## Durability

Jobs live in the store: with `Store::in_memory` they are gone when the
bot restarts. Use `Store::local("data/bot.redb")?` (feature
`local-store`) to keep them on disk, or use `Store::redis` or `Store::postgres` to share them between
[several processes](deploying.md#several-processes); with those, a job
enqueued in one process wakes the workers of the others at once. A job's claim is renewed while it runs, so a long job is not
taken over; if the bot dies, its jobs run again once their claims lapse
(30 seconds by default).

## Jobs in your own Postgres transaction

With a Postgres store, a job can be added in the same transaction as the
bot's own writes, so it exists exactly when they do: a receipt job for an
order that was saved, never one for an order that was rolled back. The
job becomes visible to the workers (and wakes them) when the transaction
commits. `transactional` resolves the job like awaiting the schedule
would, and the result runs in your transaction:

```rust,ignore
// Cargo.toml: rda = { version = "...", features = ["tokio-postgres-07"] }
let transaction = client.transaction().await?;
transaction.execute("INSERT INTO orders (id) VALUES ($1)", &[&order]).await?;
jobs.enqueue_as::<SendReceipt>(Receipt { order })
    .unique(format!("order:{order}"))
    .transactional(&postgres)?
    .execute(&transaction)
    .await?;
transaction.commit().await?;
```

`postgres` is the `PostgresStore` the jobs' store was built from
(`Store::from_postgres`). `execute` takes a `tokio_postgres` transaction
or client (feature `tokio-postgres-07`). With another client (sqlx,
diesel-async, ...), bind the job's `queue()`, `payload()`,
`run_at_millis()`, `unique_key()` and `priority_level()` to its
`statement()` and turn the returned `(created, id)` row into the result
with `outcome`.

## Running jobs elsewhere

`jobs.worker(http)` builds a worker you run yourself, for example in a
separate process or in a test:

```rust
# let (jobs, http, stop): (rda::jobs::Jobs, Http, tokio::sync::oneshot::Receiver<()>) = any();
let worker = jobs.worker(http).concurrency(8);
tokio::spawn(worker.run(async move { stop.await.ok(); }));
```

Its settings: `queue` and `shard` (which jobs it runs; the default
queue by default), `concurrency` (jobs at the same time), `visibility`
(how long a claim lasts without renewal), `poll_interval` (the longest
it sleeps before looking at the store again; new jobs wake it at once
when the store sends wake-up signals, as Memory, LocalStore, Redis and
Postgres do), `shutdown_grace` and `dead_retention`.
