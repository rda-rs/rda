# Recurring tasks

Some work runs on a schedule while the bot runs: refresh a status every
five minutes, post a digest every morning at nine, sync with another
service every hour. RDA runs such work as **tasks**. Unlike
[jobs](jobs.md), which run once each and are saved in the store, a task
is part of the bot's code and runs again and again.

## A task

Write the task as an async function with `#[task]`. It gets a `TaskCtx`
and, after it, any `State<T>` the bot has:

```rust
# #[derive(Clone)]
# struct Db;
# impl Db { async fn active_users(&self) -> Result<u64> { Ok(0) } }
# let db = Db;
use rda::prelude::*;

#[task(every = mins(5))]
async fn refresh_status(ctx: TaskCtx, db: State<Db>) -> Result {
    let count = db.active_users().await?;
    ctx.set_presence(BotPresence::online().watching(format!("{count} active users")))
        .await?;
    Ok(())
}

let client = Client::from_env()?
    .state(db)
    .tasks((refresh_status,)) // or `.tasks(refresh_status)`; a tuple for several
    .build()?;
```

`ctx.set_presence` changes the bot's status on every shard of the
process, as `Client::set_presence` does; command, event and job contexts
have it too. Besides `BotPresence::online()` there are `idle()`, `dnd()`
and `invisible()`, and the activity shortcuts `playing`, `watching`,
`listening`, `competing`, `streaming` and `custom_status`. A shard sends
at most one presence per 15 seconds on average and keeps only the newest,
so a task may set it as often as it likes.

The tasks start with the client, once its shards are set up, and stop at
shutdown. Plugins add theirs
with `app.tasks(..)`. A closure works too, through a `Tasks` registry:
`.tasks(Tasks::new().add("status", TaskOptions::every(mins(5)), async |ctx| { ... }))`.

## When a task runs

- `every = mins(5)` runs at a **fixed rate**: at the start, then every
  five minutes after it, however long a run takes. Ticks missed while
  the process was stalled are skipped, not caught up.
  `start_after = secs(30)` delays the first run.
- `fixed_delay = mins(5)` waits five minutes *after* each run ends, so
  runs never overlap.
- `cron = "0 9 * * MON-FRI", tz = "Europe/Berlin"` runs at the times a
  cron pattern matches, in an IANA time zone (feature `cron`). The
  pattern may start with a seconds field. The zone is required: a
  schedule for "9 o'clock" means nothing without one. Daylight saving
  time works as people expect: a time that does not exist on the day
  clocks go forward runs once right after the gap, and a time that
  happens twice when they go back runs once.
- `jitter = secs(10)` delays each run by a random time up to ten
  seconds, so many processes do not all hit an API at the same moment.

When a fixed-rate run is still going at the next tick, `overlap`
decides: `skip` the tick (the default), `queue1` to run once more when
the current run ends, or `allow` a second run alongside.

Times come from the client's clock, so a test drives tasks with
`TestClock`. When the system clock jumps (a suspend, an NTP step), a
cron task skips the times it stepped over instead of running them all
at once.

An error returned by a run, or a panic, is logged with the task's name;
the task runs again at its next tick. At shutdown no new runs start,
running ones see `ctx.stopping()` complete, and they get 5 seconds to
finish.

## Controlling a task while the bot runs

`ctx.tasks()` in any handler (and `client.tasks()`) gives the bot's
tasks; `get("name")` or `of::<refresh_status>()` returns a `TaskControl`
for one of them:

```rust
# #[task(every = mins(5))]
# async fn refresh_status(ctx: TaskCtx) -> Result { Ok(()) }
/// Pauses or resumes the status updates
#[command(prefix, owners_only)]
async fn status_updates(ctx: Ctx, on: bool) -> Result {
    let control = ctx.tasks().of::<refresh_status>().unwrap();
    if on {
        control.resume()?;
        control.run_now()?; // refresh at once instead of waiting
    } else {
        control.pause()?;
    }
    ctx.reply(format!("Next update: {:?}", control.next_run())).await?;
    Ok(())
}
```

- `pause()` skips the scheduled runs until `resume()`; a run that is
  going on finishes. The schedule keeps ticking, so the task resumes at
  its next regular time.
- `run_now()` runs the task once more now, even when it is paused. The
  `overlap` policy still holds: during a run, the extra run starts when
  it ends.
- `set_every(mins(1))` changes the period of an `every` or `fixed_delay`
  task; the next run comes one new period after the last one.
  `set_cron(..)` switches an `every` or cron task to a cron pattern.
- `is_paused()`, `next_run()` (a wall-clock time, `None` while paused or
  not scheduled here) and `runs()` (how many runs started in this
  process) tell how the task is doing.

All of this is **local to the process** and lasts until it ends; nothing
is saved. A paused singleton keeps its lease, so it stays paused for the
whole bot while that process holds it. A cluster task follows a schedule
all processes share, so it cannot be paused, run now or rescheduled from
one of them: those calls return an error.

## A limited number of runs, and hooks

`count = 3` stops a task after three runs in this process (`run_now`
runs included); `control.is_finished()` then says so. `before` and
`after` name async functions that run once around the task's runs:

```rust
async fn open_connection(ctx: TaskCtx) -> Result {
    // .. connect, or wait until what the task needs is ready ..
    Ok(())
}

async fn close_connection(ctx: TaskCtx) -> Result {
    Ok(())
}

#[task(every = mins(1), before = open_connection, after = close_connection)]
async fn mirror(ctx: TaskCtx) -> Result {
    Ok(())
}
```

- `before` runs before the first run; the schedule (and `start_after`)
  starts when it returns. If it fails, the error is logged and the task
  does not run in this process.
- `after` runs once the last run has ended: at shutdown, after the
  `count` of runs, and for a singleton when the process loses or gives up
  the lease (a singleton runs `before` each time it takes the lease).
  Its context is not stopping, and it gets the shutdown grace period.

Without the macro, `TaskOptions::every(..).count(3).before(..).after(..)`
does the same. Cluster tasks run as separate jobs, so `count`, `before`
and `after` do not apply to them.

## One process only: singletons

A bot that runs in [several processes](deploying.md#several-processes)
runs each task in every one of them. For work that must happen in one
place only, such as polling a feed and posting new items, make the task
a **singleton**:

```rust
# async fn fetch_new_items() -> Result<Vec<String>> { Ok(Vec::new()) }
# async fn post(item: String) -> Result { Ok(()) }
#[task(every = mins(1), singleton)]
async fn poll_feed(ctx: TaskCtx) -> Result {
    for item in fetch_new_items().await? {
        ctx.guard().await?; // still the leader?
        post(item).await?;
    }
    Ok(())
}
```

A singleton runs only in the process that holds its **lease** in the
bot's store. The holder renews the lease every third of its TTL
(`lease_ttl`, 15 seconds by default); when it stops or crashes, another
process takes over within about one TTL. At shutdown the holder gives the
lease up at once.

The store guarantees one holder *at a time*, not that two runs never
overlap in real time: a process that froze for a while may still be in
the middle of a run when it wakes up after its lease passed to another
process. So:

- Call `ctx.guard().await?` before each side effect. It fails once the
  lease is lost or the bot is stopping. A holder that could not renew for
  60% of the TTL stops on its own, before anyone else can take over.
- Writes to your own database can carry `ctx.fence()`, a number that
  grows with every new holder. Reject a write whose fence is lower than
  the last one you saw, and an old holder can never overwrite a new one.

## Once per occurrence: cluster tasks

A weekly report or an hourly sync should run once per occurrence across
all processes, in whichever of them is free. That is a **cluster task**:

```rust
# use rda::tasks::Tasks;
# async fn send_report<T>(at: T) -> Result { Ok(()) }
# let store: Store = any();
#[task(cron = "0 8 * * MON", tz = "Europe/Berlin", scope = cluster)]
async fn weekly_report(ctx: TaskCtx) -> Result {
    send_report(ctx.scheduled_for()).await
}

let tasks = Tasks::new().register(weekly_report);
let client = Client::from_env()?
    .store(store)
    .jobs(tasks.occurrences())
    .tasks(tasks)
    .build()?;
```

The schedule of a cluster task is tied to the clock, not to when a
process started: `every = hours(1)` runs at every full hour, so all
processes agree on the occurrences. When one is due, the first process to
record it in the store enqueues it as a [job](jobs.md), and any worker
runs it. Register `tasks.occurrences()` on the bot's `Jobs` for that.

Each occurrence is scheduled exactly once and runs **at least once**: a
failed run is retried (three attempts), and a run whose process dies is
taken over by another, so make the task safe to repeat.
`ctx.scheduled_for()`, `ctx.late_by()` and `ctx.missed()` say which
occurrence a run is for.

Occurrences missed while no process was running are handled by
`misfire` when a process starts again:

| `misfire` | After a gap |
|---|---|
| `coalesce` (default) | One run, for the newest missed occurrence; `ctx.missed()` counts the others. |
| `skip` | Nothing; the task waits for the next occurrence. |
| `fire_all(10)` | One run per missed occurrence, the newest 10 at most. |

A cluster task cannot use `fixed_delay`, `start_after`, `overlap` or
`singleton`: each occurrence is a job of its own.

## Choosing

| You want | Use |
|---|---|
| Something every few minutes in each process (refresh a local cache) | a plain task |
| Exactly one process doing it, continuously (poll a feed, hold a connection) | `singleton` |
| Each scheduled run done once, wherever (reports, syncs, clean-ups) | `scope = cluster` |
| One run at a given time, set by a user (a reminder) | a [job](jobs.md) with `.after(..)` |

With one process and `Store::memory`, singletons and cluster tasks work
the same way, so a bot can start small and grow into several processes
later without changing its tasks.
