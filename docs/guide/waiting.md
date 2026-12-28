# Wait for events

A handler can also stop and wait: for the next message of a user, for a
few reactions, or for a stream of events.

## Waiting for an answer

`wait_for_message` waits for the next message the user of a command
sends in its channel, for at most the time you set. `.await` gives
`None` when the time runs out:

```rust
# let ctx: Ctx = any();
// Start waiting before asking, so a quick answer is not missed.
let answer = ctx.wait_for_message().timeout(secs(30));
ctx.reply("I am thinking of a number from 1 to 10. Type it!").await?;
let Some(message) = answer.await? else {
    ctx.followup("Too slow!").await?;
    return Ok(());
};
message.reply(format!("You said {}.", message.content)).await?;
```

Reading another user's message text needs the Message Content intent.

The wait does not take the message away. A user who runs the command twice
answers both with one message, so give a command that asks in chat
`concurrency = per_member(1)`. An answer that starts with your prefix, such
as `!stop`, also runs that command.

## Waiting for an event

`wait_for` does the same for any event and any filter, in commands and
event handlers:

```rust
# let (ctx, invited): (Ctx, UserId) = any();
let joined = ctx
    .wait_for(move |member: &GuildMemberAdd| member.user.id == invited)
    .timeout(mins(5));
ctx.reply("Send them the invite now.").await?;
if joined.await?.is_some() {
    ctx.followup("They are here!").await?;
}
```

A wait starts at the call, not at `.await`: create it before you prompt
the user. Waits see events before handlers do, but not the bot's own
messages. While an event handler waits, its time limit stands still, and
other handlers and later events go on. When the client stops, a handler
that waits ends there. A wait for
an event the client's intents never deliver fails at once with an error
naming the intent to add (`listen::<E>()` on the builder adds it).

A slash command can wait for up to 14 minutes, or as long as
`.interaction_timeout(..)` on the client's builder says. A longer wait ends
shortly before that, as if its own time were over, so the command can still
answer.
An event handler or a
[prefix command](prefix-answers.md#commands-that-take-a-while) may wait longer:
only its own work counts toward its limit of 60 seconds. To let the handler
end while the wait goes on, spawn it:

```rust
# Client::from_env()?
.listen::<MessageCreate>() // adds the intent the wait needs
.on(async |member: GuildMemberAdd, ctx: EventCtx| {
    let task = ctx.clone();
    ctx.spawn(async move {
        let user = member.user.id;
        let first = task
            .wait_for(move |message: &MessageCreate| message.author.id == user)
            .timeout(mins(10));
        if let Ok(Some(message)) = first.await {
            println!("{user} wrote in {}", message.channel_id);
        }
    });
    Ok(())
})
```

## Collecting events

`collect` gathers every matching event until a limit is reached:
`.max(n)` events, the `.timeout(..)`, or an `.idle(..)` gap without a new
event. `.await` gives the events in arrival order (possibly none):

```rust
# Client::from_env()?
.on(async |message: MessageCreate, ctx: EventCtx| {
    if message.content == "!count" {
        let sent = message
            .reply("React to this message in the next 30 seconds!")
            .await?;
        let id = sent.id;
        let reactions = ctx
            .collect(move |reaction: &ReactionAdd| reaction.message_id == id)
            .max(100)
            .timeout(secs(30))
            .await?;
        message
            .channel_id
            .send(&ctx, format!("Time is up: {} reactions.", reactions.len()))
            .await?;
    }
    Ok(())
})
```

Call `.stream()` instead of awaiting to handle the events one at a time
as they arrive.

## Waiting for a click

An event handler can wait for a click on a message it sent. Nobody "used"
an event handler, so say with `user` who may click:

```rust
# let welcome: ChannelId = any();
# Client::from_env()?
.on(move |member: GuildMemberAdd, ctx: EventCtx| async move {
    let user = member.user.id;
    let hello = Reply::new()
        .content(format!("Welcome, {}!", user.mention()))
        .component(Component::row([Button::success("I read the rules", "rules-read")]));
    let sent = welcome.send(&ctx, hello).await?;
    let click = ctx.wait_for_component(&sent).user(user).timeout(mins(10)).await?;
    if let Some(click) = click {
        click.reply("Thank you!").ephemeral().await?;
    }
    Ok(())
})
```

In a command, wait through the [answer's handle](replying.md) instead.

- The wait is gone when the bot restarts. For buttons that must work for
  days, see [the next section](#asking-from-a-job-a-task-or-an-event).
- A wait on a message ends when the message is deleted, if the bot
  receives message events. `clicks.end_reason()` of a `collect_components`
  stream then says `Deleted`.
- `clicks.restart(secs(30))` on such a stream starts its time again, for a
  game that gives each move 30 seconds.

## Asking from a job, a task or an event

A job or a task should not wait for a click: it would hold its place for
as long, and a restart runs it again. Send the buttons and finish. A
`#[component]` handler takes the click, also days later, and finds what it
is about in the custom ID:

```rust
# #[derive(serde::Serialize, serde::Deserialize)]
# struct Order { channel: ChannelId, number: u32 }
/// Asks the team whether an order may go out
#[job]
async fn check_order(ctx: JobCtx, Job(order): Job<Order>) -> Result {
    let buttons = [
        Button::success("Send it", decide_order::id(order.number, true)),
        Button::danger("Cancel it", decide_order::id(order.number, false)),
    ];
    let question = Reply::new()
        .content(format!("Order {} is ready.", order.number))
        .component(Component::row(buttons));
    order.channel.send(&ctx, question).await?;
    Ok(())
}

#[component("order:{number}:{send}")]
async fn decide_order(ctx: ComponentCtx, number: u32, send: bool) -> Result {
    let decision = if send { "goes out" } else { "is cancelled" };
    ctx.update(format!("Order {number} {decision}.")).clear_components().await?;
    Ok(())
}
```

Give both to the client, with `.jobs(..)` and `.components(decide_order)`.
Anyone who sees the message can click, so check permissions in the handler.
When the buttons change a state, an event handler can also send a
[persistent View](persistent-views.md) with `ctx.persistent_views(guild)?`.

## Event streams

For a loop instead of a handler, build the client first and open a stream
of one event type. A stream does not add intents by itself: `listen`
adds the ones its event needs (privileged ones such as `MESSAGE_CONTENT`
still need asking for):

(`tokio::spawn` needs `cargo add tokio`.)

```rust
let client = Client::from_env()?
    .listen::<MessageCreate>()
    .intents(Intents::MESSAGE_CONTENT)
    .build()?;
let mut messages = client.events::<MessageCreate>();
tokio::spawn(async move {
    while let Some(message) = messages.next().await {
        println!("{}", message.content);
    }
});
client.run().await?;
```

The stream ends when the client stops. It holds a limited number of
events; while it is full, new events are dropped and `messages.dropped()`
counts them.
