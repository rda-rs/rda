# Handle events

Besides interactions, Discord sends your bot **gateway events**: a message
was sent, a member joined, a reaction was added, and so on. In RDA you
handle an event by registering an async closure (or function) whose first
parameter is the event type.

All examples below assume `use rda::prelude::*;`.

## Handlers

```rust
Client::from_env()?
    .on(async |ready: Ready| {
        println!("Logged in as {}", ready.user.username);
        Ok(())
    })
    .on(async |message: MessageCreate| {
        if message.content == "!ping" {
            message.reply("Pong!").await?;
        }
        Ok(())
    })
    // Without this, `message.content` is empty in servers.
    .intents(Intents::MESSAGE_CONTENT)
```

`MESSAGE_CONTENT` must also be switched on in the Developer Portal; see
[Intents](intents.md).

- The type of the first parameter selects the event, so it must be
  written out. Every event type of the prelude (`MessageCreate`,
  `GuildMemberAdd`, `ReactionAdd`, `MessageUpdate`, ...) works.
- An event derefs to Discord's payload, so its fields read directly
  (`message.content`, `member.user.id`). Update events have `new` and
  `old`; `old` is the value before the change when the cache kept it:
  guilds, channels, threads, roles, stage instances, scheduled events,
  entitlements and subscriptions by default, and messages (edited
  messages in `MessageUpdate`), members besides the bot
  (`GuildMemberUpdate`), voice states (`VoiceStateUpdate`), soundboard
  sounds, auto moderation rules, integrations and presences when the
  cache policy keeps them. `GuildMemberUpdate` compares the two with
  `added_roles()`, `removed_roles()`, `nick_changed()`,
  `user_changed()` (a new username, global name or avatar),
  `timeout_started(now)` and `timeout_ended(now)`; `VoiceStateUpdate`
  with `joined()`, `left()` and `moved()`. A handler whose `old` the
  cache policy never keeps is named in the log at start (level `INFO`).
- Delete events (`MessageDelete`, `GuildMemberRemove`, `ChannelDelete`,
  `GuildRoleDelete`, ...) always have the IDs from Discord, and `old`:
  the deleted value as the cache last had it, or `None` when the cache
  did not have it. Guilds, channels, threads, roles, stage instances,
  scheduled events, entitlements and subscriptions are cached by default;
  messages, members besides the bot, invites, soundboard sounds, auto
  moderation rules and integrations only when the cache policy keeps
  them. `MessageDeleteBulk` has the cached ones among its IDs in a list.
  `GuildDelete::is_unavailable()` tells an outage from the bot leaving.
- A handler returns `rda::Result`, so `?` works as in commands. What happens to
  an error is described [below](#when-a-handler-fails).
- A handler may work for one minute; one that takes longer is dropped. Long
  work belongs in a [job](jobs.md) or a task of its own.
  [Waiting](waiting.md) does not count.
- `MessageCreate` answers with `message.reply(..)`, which needs no
  context. Reacting, deleting and the other message helpers take the
  context like on any message: add an `EventCtx` parameter and call
  `message.react(&ctx, "👋")` or `message.delete(&ctx)`.

After the event, a handler can take up to six more values filled from the
context: `EventCtx`, `State<T>`, `Arc<Cache>` and `Http`.

```rust
use std::sync::Arc;

# fn system_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> { None }
# Client::from_env()?
.on(async |member: GuildMemberAdd, cache: Arc<Cache>, ctx: EventCtx| {
    let Some(channel) = system_channel(&cache, member.guild_id) else {
        return Ok(());
    };
    channel
        .send(&ctx, format!("Welcome, {}!", member.user.id.mention()))
        .await?;
    Ok(())
})
```

A delete handler can log what was deleted when the cache had it, and
fall back to the IDs otherwise (messages need `.messages(Lru(..))` in the
cache policy):

```rust
# Client::from_env()?
.on(async |deleted: MessageDelete| {
    match &deleted.old {
        Some(message) => println!("deleted: {}", message.content),
        None => println!("deleted message {} (not cached)", deleted.id),
    }
    Ok(())
})
```

`channel.send(&via, ..)` (on any `ChannelId`) and `user.send(&via, ..)` (a
direct message to a `UserId`) work with any context or the `Http` client.
Many users do not accept direct messages from bots; handle that error
instead of relying on DMs.

`PollEnded` comes once when a poll has ended and its votes are counted,
with the question, the vote totals and the winning answer (`None` for a
tie):

```rust
# Client::from_env()?
.on(async |poll: PollEnded, ctx: EventCtx| {
    let text = match &poll.winner {
        Some(winner) => format!("\"{}\" won.", winner.text.as_deref().unwrap_or("?")),
        None => "It's a tie.".to_owned(),
    };
    poll.channel_id.send(&ctx, format!("{} {text}", poll.question)).await?;
    Ok(())
})
```

`GuildCreate` comes for every server each time the bot starts, so it is
the wrong place for "Thanks for adding me!". Use `GuildJoined`, which comes
only when the bot was just added to a server:

```rust
# Client::from_env()?
.on(async |joined: GuildJoined, ctx: EventCtx| {
    if let Some(channel) = joined.system_channel_id {
        channel.send(&ctx, "Thanks for adding me! Try `/help`.").await?;
    }
    Ok(())
})
```

A server that added the bot while it was offline is not reported.

The bot's own messages never reach `MessageCreate` handlers, so a bot that
answers messages cannot answer itself in a loop. Turn this off with
`.include_own_messages()` if you need them.

Messages of [webhooks](threads-and-webhooks.md#webhooks) do arrive, also of
those the bot made: they have the webhook as their author, not the bot. A bot
that answers or copies messages through a webhook must leave them out:

```rust
# let client: ClientBuilder = any();
client.on(async |message: MessageCreate| {
    if message.webhook_id.is_some() {
        return Ok(());
    }
    // ..
    Ok(())
})
```

## When a handler fails

Nobody sees the error of an event handler in Discord. RDA writes a warning to
the [log](logs.md), with the name of the event and the code of the error. It
does the same when a handler panics, and when it is stopped because it ran for
longer than a minute.

To do something else with these errors, such as posting them in a channel, take
them yourself:

```rust
use rda::event::EventErrorCtx;

# let log = ChannelId::new(20).unwrap();
# Client::from_env()?
.on_event_failure(move |failed: EventErrorCtx| async move {
    let module = failed.plugin().unwrap_or("the bot");
    let text = format!("{} failed in {module}: {}", failed.event(), failed.error());
    log.send(failed.ctx(), text).await?;
    failed.propagate()
})
```

With `failed.propagate()` the error is logged as well; with `Ok(())` it is
dealt with. A [plugin](plugins.md#plugins) can set `app.on_event_failure(..)`
for its own handlers, which hears of their errors first.

A common cause is a missing permission: a welcome message in a channel where the
bot may not write fails with `missing-permissions` or `missing-access`.

## Lifecycle events

Some events come from the client itself rather than from Discord, and are
handled like any other. Two are about the whole bot:

```rust
# struct Db;
# impl Db { async fn flush(&self) -> Result { Ok(()) } }
# Client::from_env()?
.on(async |_: Shutdown, State(db): State<Db>| db.flush().await)
.on(async |_: Reload| {
    println!("Settings were reloaded");
    Ok(())
})
```

- `Shutdown` arrives once when a running client begins to stop (Ctrl-C,
  `SIGTERM`, `client.shutdown()`, or a shard that stopped for good). The
  REST client still works; the handlers count against the shutdown
  allowance like every other running handler, so keep them short.
- `Reload` arrives on `SIGHUP` under `client.run()` on Unix, and on
  `client.reload()` anywhere. A client that was given a `Config` has
  already read it again when the handlers run
  ([Reloading](configuration.md#reloading)); without one, RDA changes
  nothing by itself.

Plugins listen to them with `app.on(..)`, the same way.

What handlers collected in memory is best saved when the last of them has
ended. `on_stopped` runs then; it has the shared state, but nothing can be
sent to Discord any more. All `on_stopped` handlers together have five
seconds:

```rust
# struct Db;
# impl Db { async fn flush(&self) -> Result { Ok(()) } }
# Client::from_env()?
.on_stopped(async |stopped: rda::client::Stopped| {
    stopped.state::<Db>()?.flush().await
})
```

Events that still wait for their turn when the shutdown begins are left
out, and the log says how many. With
[saved sessions](updating.md#zero-downtime-deploys) the next start gets them again.

### The connection

Each shard (one connection to Discord; a small bot has one) tells how it
is doing. Most bots only need the first of these:

```rust
# Client::from_env()?
.on(async |ready: AllShardsReady| {
    println!("Online with {} shard(s)", ready.shards);
    Ok(())
})
.on(async |lost: ShardDisconnected| {
    println!("Shard {} is offline", lost.shard);
    Ok(())
})
```

- `AllShardsReady`: the bot is fully started, and its servers are in the
  cache. It comes once per start.
- `ShardConnected`: a shard started a new session. Its servers follow.
- `ShardDisconnected`: a shard lost its connection. This is normal, and
  RDA reconnects by itself.
- `ShardResumed`: the shard is back and missed nothing.
- `SessionInvalidated`: the shard cannot continue where it was. Events
  from the time it was offline are lost, and `ShardConnected` follows.

Workers behind the gateway proxy get only `ShardConnected` and
`ShardResumed`, because the proxy holds the connections.

## Order and parallelism

Handlers run in parallel across channels, servers and members, but the
events of one channel (or server, or member) run in the order Discord sent
them. A handler should finish quickly, since it holds up the next event of the
same channel. Start long work with `ctx.spawn(async move { .. })`: the handler
ends, the work goes on, and the bot waits for it when it stops.

A handler can [wait for a click](waiting.md#waiting-for-a-click) on a message
it sent, or send a [persistent View](persistent-views.md) for buttons that
work for days.

To learn who banned a member or deleted a channel, see
[Find out who did it](audit-log.md).
