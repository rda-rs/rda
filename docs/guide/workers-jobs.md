# Jobs and schedules on Workers

You need: a bot from [Serverless and Cloudflare Workers](workers.md)
(feature `worker-09`).

## Cron Triggers

A Worker runs on a schedule through Cron Triggers instead of the
gateway client's tasks and job workers. List the schedules in
`wrangler.toml` and route them to handlers with `CronTriggers`:

```toml
[triggers]
crons = ["0 * * * *", "30 4 * * *"]
```

```rust,ignore
use rda::http_mode::{CronTriggers, ScheduledCtx};
use worker::{Env, ScheduleContext, ScheduledEvent, event};

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _: ScheduleContext) {
    rda::workers::init_logs(&env);
    rda::workers::scheduled(event, env, |_env| {
        Ok(CronTriggers::new()
            .on("0 * * * *", |ctx: ScheduledCtx| async move {
                // Post the hourly summary with ctx.http().
                Ok(())
            })
            .on("30 4 * * *", |ctx: ScheduledCtx| async move {
                // Daily clean-up, for the day before ctx.scheduled_at().
                Ok(())
            }))
    })
    .await;
}
```

Each handler gets a REST client built from the `DISCORD_TOKEN` secret,
the expression that fired and the time the run was due. Several handlers
for one expression run in order; a failing handler, a schedule without a
handler and setup errors are [logged](workers.md#reading-the-log), because a
Worker's `scheduled` handler cannot report errors. `triggers.crons()` lists the expressions,
to compare with `wrangler.toml` in a test.

## Durable jobs

`#[job]` functions and `Jobs` work on Workers too: the jobs are saved in
a Durable Object, which wakes itself with its alarm when the next job is
due and runs it there, with the same retries, backoff and dead jobs as
in a gateway bot (see [Jobs](jobs.md)). Interaction handlers enqueue
exactly as on a server.

Bind the object and declare its class in `wrangler.toml`. The queue
lives in the object's SQLite storage, so the migration must name it in
`new_sqlite_classes`:

```toml
[durable_objects]
bindings = [{ name = "JOBS", class_name = "BotJobs" }]

[[migrations]]
tag = "v1"
new_sqlite_classes = ["BotJobs"]
```

Declare the class in your crate (a Durable Object class must be exported
by the Worker itself, with the `worker` crate's attribute) and let
`rda::workers::JobQueue` do the work (`cargo add serde --features derive` for
the job's payload):

```rust,ignore
use rda::jobs::{Job, JobCtx, Jobs};
use rda::prelude::*;
// `#[durable_object]` expands to code that names `wasm_bindgen`.
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    text: String,
}

/// Sends a reminder.
#[job(max_attempts = 5)]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    reminder.channel.send(ctx.http(), reminder.text).await?;
    Ok(())
}

/// The Worker and the object must register the same job types.
fn register(jobs: Jobs) -> Jobs {
    jobs.register(remind)
}

#[durable_object]
pub struct BotJobs(rda::workers::JobQueue);

impl DurableObject for BotJobs {
    fn new(state: worker::State, env: Env) -> Self {
        rda::workers::init_logs(&env);
        Self(rda::workers::JobQueue::new(state, env, |jobs, _env| Ok(register(jobs))))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }

    async fn alarm(&self) -> worker::Result<Response> {
        self.0.alarm().await
    }
}
```

In the Worker, make the `Jobs` from `rda::workers::job_store` and hand
it to the bot as state:

```rust,ignore
rda::workers::handle(request, env, context, |env| {
    let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
    let jobs = register(Jobs::new(rda::workers::job_store(env, "JOBS")?));
    Ok(HttpBot::builder(key).commands(remindme).state(jobs))
})
.await
```

`remindme` takes `State(jobs): State<Jobs>` and calls
`jobs.enqueue(remind, reminder).after(mins(10)).await?`, as in a gateway
bot. `Jobs::list`, `stats`, `cancel`, `dead`, `retry_dead` and the other
management calls work from the Worker as well.

How it runs:

- Every enqueue or management call is one request from the Worker to
  the object (all jobs live in one object). Adding a job moves the
  object's alarm to the earliest due job.
- The alarm runs the due jobs one after the other through `Jobs::drain`:
  at most 50 per alarm and for at most 30 seconds of the platform clock
  (`JobQueue::max_jobs` and `JobQueue::time_budget` change that); when
  more are due, the next alarm is set at once, so each batch gets a fresh
  invocation. Before it starts, the alarm is set a minute ahead, so an
  invocation that is cut off is retried; a job whose run was cut off runs
  again once its claim lapses (its timeout plus 30 seconds). Jobs run at
  least once: make them safe to repeat.
- Jobs reach Discord with a REST client built from the `DISCORD_TOKEN`
  secret (`ctx.http()`); give the object shared values with
  `JobQueue::state`.
- Each job is bounded by its `timeout`. Keep jobs short: they share the
  alarm's invocation, and Workers limit its CPU time.

Differences from a gateway bot: jobs run one at a time, so `JobCtx::pacer`
and `Worker` do not exist here; a job of a type the object does not
register is put back every minute instead of moving to the dead jobs
after a day; `Jobs::shard_affine` and `Jobs::global_limit` have no
effect; the store of `job_store` holds only jobs (its key-value and lease
parts return errors). Recurring work still belongs in
[Cron Triggers](#cron-triggers).
