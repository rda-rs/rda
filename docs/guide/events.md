# Events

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
```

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
  `timeout_started(now)` and `timeout_ended(now)`; `VoiceStateUpdate`
  with `joined()`, `left()` and `moved()`. A handler whose `old` the
  cache policy never keeps gets a warning when the client is built.
- Delete events (`MessageDelete`, `GuildMemberRemove`, `ChannelDelete`,
  `GuildRoleDelete`, ...) always have the IDs from Discord, and `old`:
  the deleted value as the cache last had it, or `None` when the cache
  did not have it. Guilds, channels, threads, roles, stage instances,
  scheduled events, entitlements and subscriptions are cached by default;
  messages, members besides the bot, invites, soundboard sounds, auto
  moderation rules and integrations only when the cache policy keeps
  them. `MessageDeleteBulk` has the cached ones among its IDs in a list.
  `GuildDelete::is_unavailable()` tells an outage from the bot leaving.
- A handler returns `rda::Result`. Errors are dropped by default; log them
  with `.on_event_error(|error, event| ...)`.
- `MessageCreate` answers with `message.reply(..)`, which needs no
  context. Reacting, deleting and the other message helpers take the
  context like on any message: add an `EventCtx` parameter and call
  `message.react(&ctx, "👋")` or `message.delete(&ctx)`.

After the event, a handler can take up to six more values filled from the
context: `EventCtx`, `State<T>`, `Arc<Cache>` and `Http`.

```rust
# use std::sync::Arc;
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

The bot's own messages never reach `MessageCreate` handlers, so a bot that
answers messages cannot answer itself in a loop. Turn this off with
`.include_own_messages()` if you need them.

## Lifecycle events

Two events come from the client itself rather than from Discord, and are
handled like any other:

```rust,ignore
.on(async |_: Shutdown, State(db): State<Db>| db.flush().await)
.on(async |_: Reload, State(config): State<Config>| config.reread().await)
```

- `Shutdown` arrives once when a running client begins to stop (Ctrl-C,
  `SIGTERM`, `client.shutdown()`, or a shard that stopped for good). The
  REST client still works; the handlers count against the shutdown
  allowance like every other running handler, so keep them short.
- `Reload` arrives on `SIGHUP` under `client.run()` on Unix, and on
  `client.reload()` anywhere. RDA changes nothing by itself; re-read your
  configuration in the handler.

Plugins listen to them with `app.on(..)`, the same way.

## Intents

Intents tell Discord which events to send. RDA adds the intents your
handlers need by itself: registering a `GuildMemberAdd` handler adds the
Server Members intent. Without any handler the bot asks only for
`GUILDS`; slash commands, components and modals need no intents at all.

The cache policy adds intents the same way: keeping bans adds
`GUILD_MODERATION`, keeping messages adds the message intents. Resources
the cache keeps by default add none.

Presence updates are often most of a bot's traffic. If they are more
than 70% of the events the bot receives, the client logs a warning once;
drop `GUILD_PRESENCES` if the bot does not read presences.

Two cases need you:

- **Privileged intents** (Server Members, Presence, Message Content) must
  also be switched on for the bot in the Developer Portal, under **Bot ›
  Privileged Gateway Intents**. If one is missing there, the bot stops at
  start-up with an error that names it. A cache policy that needs one
  (members besides the bot, other users in thread member lists,
  presences) does not add it: the client logs a warning until you ask
  for it with `.intents(..)`. Until then that data is incomplete, not
  empty: the cache still holds the bot, members in voice channels and
  the bot's own thread memberships.
- **Message Content** does not belong to any event, so RDA cannot infer
  it. Ask for it when you read the text of messages:

  ```rust
  Client::from_env()?
      .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
  ```

  Without it, `content` is empty except in direct messages, messages
  that mention the bot, and the bot's own messages.

## Order and parallelism

Handlers run in parallel across channels, servers and members, but the
events of one channel (or server, or member) run in the order Discord sent
them. A handler should finish quickly; spawn long work (`tokio::spawn`)
instead of holding up the next event of the same channel.

## Waiting for an event

Inside a command or event handler, `wait_for` waits for the first event
that matches a filter, for at most the time you set. `.await` gives
`None` when the time runs out:

```rust
# let ctx: Ctx = any();
let user = ctx.user_id();
let channel = ctx.channel_id();
// Start waiting before asking, so a quick answer is not missed.
let answer = ctx
    .wait_for(move |message: &MessageCreate| {
        message.author.id == user && message.channel_id == channel
    })
    .timeout(secs(30));
ctx.reply("I am thinking of a number from 1 to 10. Type it!").await?;
let Some(message) = answer.await? else {
    ctx.followup("Too slow!").await?;
    return Ok(());
};
message.reply(format!("You said {}.", message.content)).await?;
```

The wait starts when `wait_for` is called, not at `.await`: create it
before you prompt the user. Waits see events before handlers do. Reading
another user's message text needs the Message Content intent. A wait for
an event the client's intents never deliver fails at once with an error
naming the intent to add (`listen::<E>()` on the builder adds it).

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

## Who did it: the audit log

Gateway events say what happened, not who did it. `ctx.audit_for(&event)`
finds the audit log entry that explains an event: who banned a user,
kicked a member, deleted a channel or changed a role, and the reason they
gave.

```rust
# Client::from_env()?
.on(async |ban: GuildBanAdd, ctx: EventCtx| {
    if let Some(entry) = ctx.audit_for(&ban).await? {
        tracing::info!(
            moderator = ?entry.user_id,
            reason = ?entry.reason,
            "user banned"
        );
    }
    Ok(())
})
```

Discord sends each audit log entry as its own event
(`GUILD_AUDIT_LOG_ENTRY_CREATE`), shortly before or after the event it
explains. The client keeps the entries of the last 30 seconds and waits
up to five seconds (`.timeout(..)` to change it) for one that has not
arrived yet. `None` means there is no entry: a member who left on their
own (a `GuildMemberRemove` without a kick), an action Discord does not
log, or a bot without the View Audit Log permission in that guild.

It works with member removals (kicks), bans and unbans, member updates
(nickname, roles, timeouts), and channel and role creation, updates and
deletion. For anything else, build an `AuditQuery` with the guild, the
target ID and the action types, and pass that instead.

The client must receive audit log events: add `Intents::GUILD_MODERATION`
(a ban handler adds it already). Without it, `audit_for` fails with an
error that says so. To read older entries, page through the audit log
with `guild_id.audit_log(&ctx)`.

## Event streams

For a loop instead of a handler, build the client first and open a stream
of one event type. A stream does not add intents by itself: `listen`
adds the ones its event needs (privileged ones such as `MESSAGE_CONTENT`
still need asking for):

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

## The cache

With the default `cache` feature, the client keeps an in-memory cache of
servers, channels, roles and members, filled from gateway events. Take it
as `Arc<Cache>` in any handler:

```rust
fn system_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> {
    cache.guild(guild)?.structure().guild()?.system_channel_id
}
```

A few lookups save the usual walks: `cache.channel(id)` finds a channel
without its guild, `cache.guild_ids()` lists the cached guilds, and
`cache.mutual_guilds(user)` the guilds where the user is a cached member.
On a guild's structure, `role_named`, `channel_named` and `emoji_named`
find by exact name, and `display_color(&member.roles)` gives the color a
member is shown in; `guild.member_named(name)` matches a cached member's
username, then nickname, then global name:

```rust
fn rules_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> {
    let structure = cache.guild(guild)?.structure();
    structure.channel_named("rules").map(|channel| channel.id())
}
```

Names change and are not unique, so keep IDs in configuration. Member
lookups only see the members the cache keeps (see the policy below):
with the default policy only the bot, so `mutual_guilds` and
`member_named` need cached members to be useful.

The cache only knows what the bot's intents let Discord send: members
need the Server Members intent. It is empty until the bot is ready.
`.cache(policy)` changes what it keeps and `.without_cache()` turns it
off.

Each kind of data is a `CacheResource`. Servers, channels, roles,
threads, emojis, stickers, stage instances and scheduled events are
always kept; members besides the bot, presences, voice states, bans,
invites, messages and a few others are off until you turn them on.
Sweepers remove what no event ever removes (archived threads, expired
invites, ...); `.sweep(..)` changes how often they run:

```rust
use rda::cache::{CachePolicy, CacheResource, Lru, MemberPolicy, Sweep};
use rda::prelude::*; // `hours`, `mins`

let policy = CachePolicy::default()
    .members(MemberPolicy::voice().or(MemberPolicy::owner()))
    .messages(Lru(200))
    .resource(CacheResource::Bans, true)
    .sweep(CacheResource::Threads, Sweep::every(mins(10)).older_than(hours(2)));

Client::from_env()?.cache(policy)
```

`cache.stats()` counts what the cache holds per resource. With the
`memstats` feature, `cache.stats().bytes_by_resource()` estimates the
memory of each resource, which tells you what is worth turning off.

### Cache first, then Discord

When the cache may not have what a handler needs (a role of a guild
that is still loading, a member the policy does not keep), ask the
resolver: `ctx.resolve()` in every handler context, or a `Resolver`
parameter. It answers from the cache when it can and fetches from
Discord otherwise; a channel, thread or role it fetched goes into the
cache, so the next lookup is local:

```rust
/// Shows a role's name
#[command]
async fn role_name(ctx: Ctx, role: RoleId) -> Result {
    let role = ctx.resolve().role(ctx.guild_id()?, role).await?;
    ctx.reply(format!("That role is called {}.", role.name)).await?;
    Ok(())
}
```

`guild`, `channel`, `thread`, `role`, `member`, `emoji`, `sticker` and
`voice_state` are available; `voice_state` gives `None` for a user who
is not in a voice channel. A guild whose
cache is stale or being repaired is skipped and fetched instead. Values
fetched from Discord are as fresh as the request; for a check that must
see the newest state, fetch it with `ctx.http()` directly.

A bot that runs several processes can put a shared store between the
cache and Discord with `.external_store(store)` on the client builder,
such as the cache projection a gateway proxy writes to Redis (see
[Deploying](deploying.md#several-processes-the-gateway-proxy-and-workers)).
The resolver then asks the cache, the store, and Discord, in that order;
a store that cannot answer counts as a miss. HTTP-mode bots have no
gateway cache: with the `cache` feature, `ctx.resolve()` asks the
store given with `HttpBot::builder(..).external_store(..)` and then
Discord.

### Cache states and repairs

Every cached guild has a state, `cache.guild(id)?.state()`:

| State | Meaning |
|---|---|
| `Loading` | listed in `READY`; its `GUILD_CREATE` has not arrived yet |
| `Ready` | complete and current |
| `Stale` | from an earlier session; the new session's `GUILD_CREATE` replaces it |
| `Suspect` | applying an event to it failed, or an event for it did not parse, so its data may be torn or behind |
| `Unavailable` | Discord cannot send it right now (an outage) |
| `Partial` | restored over REST: structure, active threads and the bot's own member and voice state are current; other members, other users' voice states, presences, stage instances and scheduled events are unknown |

Only `Ready` data is complete. A `Partial` guild has everything a
permission check needs (roles, channels, the bot's member), so permission
and preflight checks answer for it as for a `Ready` guild, and the
resolver reads its structure from the cache; a member or voice state it
lacks is looked up in the next source. `state().has_structure()` is true
for both. In every other state, permission checks against the cache
answer `Unknown` and the resolver fetches instead.

An event that RDA knows but cannot parse (Discord changed its shape)
never reaches the cache, so the cache misses what it changed. Its guild,
read from the payload's `guild_id` (or `id` for `GUILD_CREATE`,
`GUILD_UPDATE` and `GUILD_DELETE`), is marked `Suspect`; the
`EventParseError` event reports it as `guild_id()`. When the lost event
is a guild's `GUILD_CREATE`, the guild is marked `Suspect` even if the
cache did not know it yet, so a guild the bot just joined is fetched as
well. REST has no list of voice states, no presences and no member list
for this, so those stay empty until the next `GUILD_CREATE` or member
chunks fill them; only the bot's own member and its own voice state
(whether and where the bot is connected to voice) are fetched with the
guild. The
same happens to a `GUILD_CREATE` larger than the shard's message limit:
the guild ID is read from the dropped message before it is discarded.
A compressed message is never kept whole; its event name and guild are
read while it is decompressed and dropped. Only an uncompressed message
so large that the WebSocket layer refuses it stays unread, and its guild
waits for its next `GUILD_CREATE`; raise the limit if that happens.
Every dropped message, whatever its event, is also dispatched as an
`OversizedEvent` with its event name, the guild of a `GUILD_CREATE` and
its size, for handlers and streams that want to alert on it.
When an event that does not parse is not even valid JSON, no guild can
be read and nothing is marked.

`Loading` and `Stale` guilds fix themselves when their `GUILD_CREATE`
arrives. A `Suspect` guild has no such event coming, so the client
fetches it again over REST (the guild, its channels, its active threads
and the bot's member) until it is `Partial`. REST cannot return the
rest, so the client does not fetch a `Partial` guild again; events keep
its structure current, and its next `GUILD_CREATE` that parses and fits
(a new session, or the bot rejoining) makes it `Ready`. Member chunks
(`Client::request_members`) fill its members and presences in, but do
not change the state. A guild is fetched at most
once a second and two guilds at a time; when gateway events changed the
guild while it was fetched, the copy only fills gaps and the guild is
fetched again a second later, and failed requests are retried after 2,
4, 8, ... seconds, at most a minute apart. The
`rda_cache_refresh_total{outcome}` metric counts the refreshes. A guild
whose `GUILD_CREATE` was lost this way after `READY` counts toward the
shard's readiness once its refresh made it `Partial`: the pipeline
dispatches a `Lifecycle::GuildRefilled` notice for it, so readiness does
not wait out the guild timeout.

A guild whose `GUILD_CREATE` is lost again on every session (always too
large, or a shape RDA cannot read) is fetched over REST every time, so
the bot keeps working with a `Partial` guild. Each shard counts these
losses per guild: the first two are logged at `debug`, the third in a
row logs one `error` naming the shard, the guild, the event and its size
and counts once in `rda_gateway_guild_oversized_repeated_total{shard}`,
and later ones log a `warn`. A `GUILD_CREATE` of the guild that arrives
whole, or the bot leaving the guild, starts the count over. For an
oversized one, raise the shard's message limit.

When the bot is no longer in a suspect guild, for example because the
`GUILD_DELETE` for a kick did not parse, Discord answers the refresh
with `Unknown Guild` (or `Missing Access` for the guild itself). The
guild is then removed from the cache as that `GUILD_DELETE` would have
removed it, counted as `gone`, and not fetched again; if the bot was
added back while the request was in flight, the fresh `GUILD_CREATE`
wins and the guild stays. `Missing Access` on the channel, thread or
member request only means a missing permission: the guild stays and is
retried. To repair
guilds yourself, turn this off with `.cache_refresh(false)` on the
client builder and call `rda::helpers::refresh_guild`.

### Slim models

A full member costs a few hundred bytes with its user. When a bot needs
only a few fields of every member, for example the roles to check a
level system, keep a model of your own instead with
`.member_model::<M>(selection)`. The cache builds it from each member
event and drops it when the member leaves; the full member and its user
are not kept:

```rust
use rda::cache::{CacheModel, CachePolicy, CachedMember, MemberPolicy};

struct SlimMember {
    roles: Box<[RoleId]>,
}

impl CacheModel<CachedMember> for SlimMember {
    fn from_full(member: &CachedMember) -> Self {
        Self { roles: member.roles.clone() }
    }

    // Counted by `cache.model_stats()` with the `memstats` feature.
    fn heap_bytes(&self) -> usize {
        size_of_val(&*self.roles)
    }
}

// The bot's own full member (for its permissions), a slim model for all.
let policy = CachePolicy::default().member_model::<SlimMember>(MemberPolicy::all());
```

Read it with `ctx.member_model::<SlimMember>()` in a command (the user
who used it), `ctx.member_model::<SlimMember>(guild, user)` in an event
handler, or `cache.guild(guild)?.member_model::<SlimMember>(user)`.
Keeping every member still needs the Server Members intent. Cache
snapshots cannot hold your types, so a cache with models refuses to
restore one and starts from a fresh session instead.

See the [`welcome_events`](../../examples/examples/welcome_events.rs)
example for a complete bot.
