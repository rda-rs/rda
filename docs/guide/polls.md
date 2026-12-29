# Polls

A `Poll` (in the prelude) rides along with any new message: a command
reply, a followup or `channel.send(..)`. Discord counts the votes and
closes the poll when its duration runs out (24 hours unless set):

```rust
# let (ctx, channel): (Ctx, ChannelId) = any();
let poll = Poll::new("Where should we eat?")
    .answer("Burgers")
    .answer_with_emoji("Pizza", "🍕")
    .duration(Duration::from_secs(8 * 3600)) // whole hours, 1 to 768
    .multiselect();
let message = channel.send(&ctx, Reply::new().poll(poll)).await?;

// Later: list who picked an answer (IDs count from 1 in the order the
// answers were added), or close the poll early.
let mut voters = message.poll_voters(&ctx, 2);
while let Some(user) = voters.next().await {
    let user = user?;
    // ..
}
message.end_poll(&ctx).await?;
```

`message.poll` holds the poll as Discord has it, with the votes so far.
`MessagePollVoteAdd` and `MessagePollVoteRemove` tell of every vote. So this
shows the result while people still vote:

```rust
use rda::event::MessagePollVoteAdd;

async fn voted(vote: MessagePollVoteAdd, ctx: EventCtx) -> Result {
    let message = vote.channel_id.message(&ctx, vote.message_id).await?;
    let Some(poll) = &message.poll else { return Ok(()) };
    let Some(results) = &poll.results else { return Ok(()) };
    for answer in &poll.answers {
        let text = answer.poll_media.text.as_deref().unwrap_or_default();
        println!("{text}: {}", results.votes(answer.answer_id));
    }
    Ok(())
}
```

The poll is checked before sending: a question of 1 to 300 characters,
1 to 10 answers of 1 to 55 characters, and a duration of whole hours up
to 32 days. A broken rule fails with an `InvalidMessage` error and
nothing is sent. A poll cannot be edited or added to a sent message, and
it cannot share a message with Components V2. The voter list fetches up
to 100 users per request as you read it; `.limit(n)` stops early and
`.collect()` gathers them all. When a poll ends, the `PollEnded` event
arrives with the final tally. With the permission preflight (on unless
`ClientBuilder::without_preflight()`), a bot known to lack the Send Polls
permission gets a `MissingPermissions` user error.
