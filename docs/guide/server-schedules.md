# A schedule for each server

You need this page when every server chooses its own time, such as for a
weekly digest. It uses [jobs](jobs.md).

A [task](tasks.md) runs at one schedule for the whole bot. When each server
chooses its own time, let a job enqueue the next one before it does its work:

(Run `cargo add serde --features derive` first.)

```rust
use rda::config::ConfigSection;
use rda::jobs::{Job, JobCtx, Jobs};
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
