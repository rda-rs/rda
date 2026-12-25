# Change the payload of a job

You need this page when a new version of your bot changes the data of a
[job](jobs.md) that may still be waiting.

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

## Moving a job to another queue

Jobs stay in the queue they were saved in. The bot remembers in the store
which queues it used. When no job names a queue any more but jobs there have
been due for a minute, the client logs a warning with their number and runs
them too, so the first one may be a minute or two late.
`jobs.stats()`, `jobs.list` and `rda jobs` count them as well. It knows the
queues of builds since 0.1.2; empty a queue that only an older build used
before you rename it.
