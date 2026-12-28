# Tasks in several processes

You need this when the bot runs as [several
processes](several-processes.md) and a task must not run in each of
them.

## One process only: singletons

For work that must happen in one
place only, such as polling a feed and posting new items, make the task
a **singleton**:

```rust
# async fn fetch_new_items() -> Result<Vec<String>> { Ok(Vec::new()) }
# async fn post(item: String) -> Result { Ok(()) }
#[task(every = mins(1), scope = singleton)]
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
all processes, in whichever of them is free. That is a **cluster task**
(`cron = ..` needs the `cron` feature):

```rust
# async fn send_report<T>(at: T) -> Result { Ok(()) }
# let store: Store = any();
#[task(cron = "0 8 * * MON", tz = "Europe/Berlin", scope = cluster)]
async fn weekly_report(ctx: TaskCtx) -> Result {
    send_report(ctx.scheduled_for()).await
}

let client = Client::from_env()?
    .store(store)
    .tasks(weekly_report)
    .build()?;
```

The schedule of a cluster task is tied to the clock, not to when a
process started: `every = hours(1)` runs at every full hour, so all
processes agree on the occurrences. When one is due, the first process to
record it in the store enqueues it as a [job](jobs.md), and any worker
runs it. The client sets that job up by itself, also for the cluster
tasks of plugins; all it needs is the store. A bot without one warns at
start-up, because its singletons and cluster tasks would never run.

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

When you change the schedule, the new one counts from the first start of the
new build: times before it are not "missed". A task that was removed and
comes back later with the same schedule does have missed occurrences. Give it
`misfire = skip`, or a new name, when it should not catch up.

A cluster task cannot use `fixed_delay`, `start_after`, `overlap` or
`lease_ttl`: each occurrence is a job of its own.

## Choosing

| You want | Use |
|---|---|
| Something every few minutes in each process (refresh a local cache) | a plain task |
| Exactly one process doing it, continuously (poll a feed, hold a connection) | `scope = singleton` |
| Each scheduled run done once, wherever (reports, syncs, clean-ups) | `scope = cluster` |
| One run at a given time, set by a user (a reminder) | a [job](jobs.md) with `.after(..)` |

With one process and `Store::in_memory()`, singletons and cluster tasks work
the same way, so a bot can start small and grow into several processes
later without changing its tasks.
