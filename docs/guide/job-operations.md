# Look after your jobs

For bots that already run jobs in production: outages, failed jobs, and
changing a job's data.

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
use rda::jobs::{CatchUp, Jobs};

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
`jobs.delete_dead(id)` removes one. A job that saved a
[checkpoint](bulk-jobs.md) goes on from it; when the new code cannot read
that checkpoint, `jobs.restart_dead(id)` (`rda jobs retry <ID> --from-start`)
runs the job from its beginning, which repeats what it already did. Dead jobs are deleted after 30
days; change that with the worker's `dead_retention`.

`jobs.dead(50)` gives the first 50; `jobs.list_dead(&filter)` pages
through all of them, as `jobs.list` does below.

## Looking into the queue

`jobs.list` pages through the jobs that are waiting or running. A
`JobFilter` picks a job type, a state (`Scheduled`, `Due` or `Running`)
and the page size (50 by default, at most 1000); each page's `next`
continues the listing:

```rust
use rda::jobs::{JobFilter, JobState};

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
cancelled, dead, expired, or lost to another worker). A bot's
[`/metrics`](metrics.md#the-bots-metrics-endpoint) has all of these already;
use the two methods for workers that run without the client.

A completed job is removed from the store at once, so it does not show
up in a listing; the counters keep track of how many completed.

From a terminal, [`rda jobs`](cli.md#rda-jobs-background-jobs) does the
same without writing code: `rda jobs stats`, `rda jobs ls`, `rda jobs
dead`, `rda jobs inspect <ID>`, `rda jobs retry <ID>`, `rda jobs cancel
<ID>`, `rda jobs purge --older-than 7d` and `rda jobs progress` for bulk
jobs. It runs the bot's own binary, which answers through the `Jobs`
given to its client builder and exits without connecting.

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

The same goes for a checkpoint: a newer build reads what an older one saved.
Give new fields `#[serde(default)]`; for another type, read both forms with an
`#[serde(untagged)]` enum.

### Moving a job to another queue

Jobs stay in the queue they were saved in. The bot remembers in the store
which queues it used. When no job names a queue any more but jobs there have
been due for a minute, the client logs a warning with their number and runs
them too, so the first one may be a minute or two late.
`jobs.stats()`, `jobs.list` and `rda jobs` count them as well. It knows the
queues of builds since 0.1.2; empty a queue that only an older build used
before you rename it.

## Running jobs elsewhere

`jobs.worker(http)` builds a worker you run yourself, for example in a
separate process or in a test:

(`tokio::spawn` needs `cargo add tokio`.)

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
