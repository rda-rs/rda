# Use the cache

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
member is shown in. `booster_role()` is the role of the members who boost,
and `cache.current_bot_role(guild)` the bot's own. `guild.member_named(name)` matches a cached member's
username, then nickname, then global name:

```rust
fn rules_channel(cache: &Cache, guild: GuildId) -> Option<ChannelId> {
    let structure = cache.guild(guild)?.structure();
    structure.channel_named("rules").map(|channel| channel.id())
}
```

`cache.guild_name(guild)` is a server's name,
`guild.voice_channel_of(user)` the voice channel someone is in, and
`guild.channel_and_parents(channel)` a channel followed by the channel and
category it is in, for settings where a category stands for all in it. A
helper that gets only the context asks `ctx.cache()?`.

`guild.members_with_role(role)` returns the cached members who have a role,
`guild.members_who_can_view(channel, now)` those who can see a channel,
and `guild.members()` all of them. `structure.channels_in(Some(category))`
lists a category's channels in the order Discord shows them, and
`channels_in(None)` those without one.

Names change and are not unique, so keep IDs in configuration. Member
lookups only see the members the cache keeps (see the policy below):
with the default policy only the bot, so `mutual_guilds`, `member_named`
and `members_with_role` need cached members to be useful.

The cache only knows what the bot's intents let Discord send: members
need the Server Members intent. It is empty until the bot is ready.
`.cache(policy)` changes what it keeps and `.without_cache()` turns it
off.

Each kind of data is a `CacheResource`. Servers, channels, roles and
threads are always kept. Emojis, stickers, stage instances and scheduled
events are kept until you turn them off, which saves memory in a bot that
never looks them up (`.resource(CacheResource::Emojis, false)`). Members
besides the bot, presences, voice states, bans, invites, messages and a
few others are off until you turn them on.
The bot's own member stays whichever members you choose, except with
`MemberPolicy::none()`: its permissions are read from it.
Sweepers remove what no event ever removes (archived threads, expired
invites, ...); `.sweep(..)` changes how often they run:

```rust
use rda::cache::{CachePolicy, CacheResource, Lru, MemberPolicy, Sweep};
use rda::prelude::*; // `hours`, `mins`

let policy = CachePolicy::default()
    .members(MemberPolicy::own().or(MemberPolicy::voice()))
    .messages(Lru(200))
    .resource(CacheResource::Bans, true)
    .sweep(CacheResource::Threads, Sweep::every(mins(10)).older_than(hours(2)));

Client::from_env()?.cache(policy)
```

`.members(..)` replaces the default, which keeps the bot's own membership.
Permission checks need it, so start with `MemberPolicy::own()` and add to
it with `.or(..)`.

Discord sends no channel update for every message or pin: a cached
channel's `last_message_id` and `last_pin_timestamp`, a thread's message
count and a scheduled event's `user_count` are those of the last event
about the channel, thread or scheduled event itself. To find quiet
channels, note the time of each `MessageCreate` yourself or fetch the
channel.

Messages are what members wrote, so keep no more than you need. `.only(..)`
says which messages enter, for example those of servers with a message log,
and `.max_age(..)` how long they stay:

```rust
use rda::cache::{CachePolicy, Lru};
use rda::prelude::*;

let policy = CachePolicy::default()
    .messages(Lru(500).max_age(hours(24)).only(|message| message.guild_id.is_some()));
```

`cache.stats()` counts what the cache holds per resource. With the
`memstats` feature, `cache.stats().bytes_by_resource()` estimates the
memory of each resource, which tells you what is worth turning off.

## Every member of a server

A list of everyone with a role needs three settings, since Discord does not
send all members by itself:

```rust
use rda::cache::{CachePolicy, MemberPolicy};

Client::from_env()?
    .cache(CachePolicy::default().members(MemberPolicy::all()))
    .intents(Intents::GUILDS | Intents::GUILD_MEMBERS) // privileged
    .chunk_guilds(true) // asks Discord for the full lists after the start
```

This costs memory and makes the start slower, so look for a smaller way first:

- For members you know, `ctx.resolve().members(guild, ids)`.
- To count the members of a role, `guild.fetch_role_member_counts(&ctx)`. It
  needs no cache and no intent.

Who is online needs `.presences(true)` in the policy and the privileged
`GUILD_PRESENCES` intent too.

## Cache first, then Discord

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
is not in a voice channel. `find_member`, `find_channel`, `find_role` and
`find_user` give `None` for what no longer exists, such as a member who left,
and an error only when Discord could not answer. A guild whose
cache is stale or being repaired is skipped and fetched instead. Values
fetched from Discord are as fresh as the request; for a check that must
see the newest state, fetch it with `ctx.http()` directly.

A bot that runs several processes can put a shared store between the
cache and Discord with `.external_store(store)` on the client builder,
such as the cache projection a gateway proxy writes to Redis (see
[The gateway proxy](gateway-proxy.md)).
The resolver then asks the cache, the store, and Discord, in that order;
a store that cannot answer counts as a miss. HTTP-mode bots have no
gateway cache: with the `cache` feature, `ctx.resolve()` asks the
store given with `HttpBot::builder(..).external_store(..)` and then
Discord.
