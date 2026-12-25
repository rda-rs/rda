# When a job fails

You need this page when a [job](jobs.md) can fail, such as one that asks
another service.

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
starts over each time: save its progress, as shown further down this
page, so that an outage in the second step does not repeat the first.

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
