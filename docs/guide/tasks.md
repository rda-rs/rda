# Recurring tasks

Some work runs on a schedule while the bot runs: refresh a status every
five minutes, post a digest every morning at nine, sync with another
service every hour. Such work runs as **tasks**. Unlike
[jobs](jobs.md), which run once each and are saved in the store, a task
is part of the bot and runs again and again.

## A task

Write an async function with `#[task]`. It gets a `TaskCtx`
and, after it, any values it needs: `State<T>`, `Arc<Cache>`, `Resolver`,
`Http`, or a type of yours that implements `rda::context::FromContext`
(which commands, events, jobs and flows take too):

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

Client::from_env()?
    .state(db)
    .tasks(refresh_status) // a tuple for several: `.tasks((refresh_status, digest))`
    .run()
    .await?;
```

`ctx.set_presence` changes the bot's status on every shard of the
process; command, event and job contexts have it too. Besides `BotPresence::online()` there are `idle()`, `dnd()`
and `invisible()`, and the activity shortcuts `playing`, `watching`,
`listening`, `competing`, `streaming` and `custom_status`. A shard sends
at most one presence per 15 seconds and keeps only the newest, so a task may
set it often.

The tasks start with the client and stop at shutdown. The first run comes
before the bot's servers are in the cache: a task that reads them starts
with `ctx.ready().await?`. Plugins add theirs with `app.tasks(..)`. A closure works too, through a `Tasks` registry:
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
  pattern may start with a seconds field. Daylight saving time works as
  people expect: a time that does not exist on the day clocks go forward
  runs once right after the gap, and a time that happens twice when they
  go back runs once.
- `jitter = secs(10)` delays each run by a random time up to ten
  seconds, so many processes do not all hit an API at the same moment.

When a fixed-rate run is still going at the next tick, `overlap`
decides: `skip` the tick (the default), `queue1` to run once more when
the current run ends, or `allow` a second run alongside.

Times come from the client's clock, so a test drives tasks with
`TestClock`. When the system clock jumps (a suspend, an NTP step), a
cron task skips the times it stepped over instead of running them all
at once. Set back by five minutes or more, it counts from the new time,
so times that already ran can run again.

At shutdown no new runs start, running ones see `ctx.stopping()`
complete, and they get 5 seconds to finish. Work that a run left behind with `ctx.spawn(..)` gets the same signal
from `ctx.cancelled()`, also when another process takes the task over.

## When a run fails

An error returned by a run, or a panic, is logged with the task's name,
and the task runs again at its next tick. `retry(3, secs(5))` repeats a
failed run sooner: here up to three times, after 5, 10 and 20 seconds.

A run that hangs, on a service that never answers, would keep the task
from running again. `timeout = mins(2)` ends such a run and counts it as
failed.

To hear about failures in Discord, give the tasks an error handler. It
runs when a run and its repetitions failed:

```rust
use rda::tasks::{TaskErrorCtx, Tasks};

# let log = ChannelId::new(1).unwrap();
#[task(every = hours(1), retry(3, secs(5)))]
async fn sync_shop(ctx: TaskCtx) -> Result {
    Ok(())
}

let tasks = Tasks::new().register(sync_shop).on_error(move |failed: TaskErrorCtx| async move {
    let text = format!("`{}` failed: {}", failed.task(), failed.error());
    log.send(failed.ctx(), text).await?;
    Ok(())
});
let client = Client::from_env()?.tasks(tasks).build()?;
```

A task that asks people something sends buttons and ends: see
[Asking from a job, a task or an event](waiting.md#asking-from-a-job-a-task-or-an-event).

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
    let next = control.next_run().map(|at| at.relative().to_string());
    ctx.reply(format!("Next update: {}", next.as_deref().unwrap_or("paused"))).await?;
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
- `is_paused()`, `next_run()` (`None` while paused or
  not scheduled here) and `runs()` (how many runs started in this
  process) tell how the task is doing.

All of this is **local to the process** and lasts until it ends. A paused
singleton keeps its lease, so it stays paused for the whole bot while that
process holds it. A cluster task follows a schedule all processes share, so
these calls return an error for it.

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
  Its context is not stopping, and it gets the shutdown grace period
  (5 seconds; change it with `Tasks::shutdown_grace`).

Without the macro, `TaskOptions::every(..).count(3).before(..).after(..)`
does the same. Cluster tasks run as separate jobs with three attempts
each, so `count`, `retry`, `before` and `after` do not apply to them.

[A complete example](../../examples/examples/scheduled_tasks.rs)
