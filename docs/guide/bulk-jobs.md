# Many jobs and queues

You need this when jobs come in thousands, or when some of them must not
slow down the others.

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
