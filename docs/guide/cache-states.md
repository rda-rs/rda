# How the cache stays correct

You need this when a cached answer looks wrong, or when the cache of a
large bot takes too much memory.

## Cache states and repairs

Every cached guild has a state, `cache.guild(id)?.state()`:

| State | Meaning |
|---|---|
| `Loading` | listed in `READY`; its `GUILD_CREATE` has not arrived yet |
| `Ready` | complete and current |
| `Stale` | from an earlier session; the new session's `GUILD_CREATE` replaces it |
| `Suspect` | applying an event to it failed, or an event that changes it did not parse, so its data may be torn or behind |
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
never reaches the cache, so the cache misses what it changed. If that can
be the guild's structure, its members or its voice states, the guild, read
from the payload's `guild_id` (or `id` for `GUILD_CREATE`, `GUILD_UPDATE`
and `GUILD_DELETE`), is marked `Suspect`. A lost message, reaction,
typing or presence event leaves the guild as it is. The `EventParseError`
event reports every one of them, with the guild as `guild_id()`. When the
lost event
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
guilds yourself, turn this off with `.without_cache_refresh()` on the
client builder and call `rda::helpers::refresh_guild`.

## Slim models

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
