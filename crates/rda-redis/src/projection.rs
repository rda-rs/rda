//! [`RedisCacheProjection`]: a read-only copy of guild data in Redis,
//! written by the process that receives the gateway events and read by
//! every other process through [`ExternalStore`].

use std::collections::HashSet;
use std::fmt;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_cache::{EventPosition, ExternalStore, ExternalStoreError};
use rda_model::channel::Channel;
use rda_model::gateway::{DispatchEvent, GuildCreate};
use rda_model::guild::{Guild, GuildChannel, GuildMember, GuildRole};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::json::{FromJson, Serialize, to_vec};
use rda_store::StoreError;
use redis::{Script, Value};

use crate::{RedisStore, corrupt, millis, reply, unavailable};

/// How long a guild's projection lives after its last write by default.
pub const DEFAULT_PROJECTION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// `KEYS[1]` the guild's meta hash (`guild` JSON and the position `pe`,
/// `ps`), `[2]` its channels, `[3]` roles, `[4]` members (hashes of ID →
/// JSON). `ARGV[1]`, `[2]` the event's position, `[3]` the lifetime in ms,
/// `[4]` the most members kept, then operations as triples of name, ID and
/// JSON.
///
/// An event older than the guild's position is ignored (`-1`); otherwise
/// returns the IDs of the channels it removed, for the channel index.
static APPLY: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
local pe = tonumber(ARGV[1])
local ps = tonumber(ARGV[2])
local old = redis.call('HMGET', KEYS[1], 'pe', 'ps')
local oe = tonumber(old[1])
if oe and (pe < oe or (pe == oe and ps < tonumber(old[2]))) then return -1 end
local cap = tonumber(ARGV[4])
local removed = {}
local function forget_channels()
  for _, id in ipairs(redis.call('HKEYS', KEYS[2])) do table.insert(removed, id) end
end
for i = 5, #ARGV, 3 do
  local op = ARGV[i]
  local id = ARGV[i + 1]
  local json = ARGV[i + 2]
  if op == 'reset' then
    forget_channels()
    redis.call('DEL', KEYS[1], KEYS[2], KEYS[3], KEYS[4])
  elseif op == 'guild' then
    redis.call('HSET', KEYS[1], 'guild', json)
  elseif op == 'channel' then
    redis.call('HSET', KEYS[2], id, json)
  elseif op == 'channel-' then
    redis.call('HDEL', KEYS[2], id)
    table.insert(removed, id)
  elseif op == 'roles-reset' then
    redis.call('DEL', KEYS[3])
  elseif op == 'role' then
    redis.call('HSET', KEYS[3], id, json)
  elseif op == 'role-' then
    redis.call('HDEL', KEYS[3], id)
  elseif op == 'member' then
    if redis.call('HEXISTS', KEYS[4], id) == 1 or redis.call('HLEN', KEYS[4]) < cap then
      redis.call('HSET', KEYS[4], id, json)
    end
  elseif op == 'member-' then
    redis.call('HDEL', KEYS[4], id)
  end
end
redis.call('HSET', KEYS[1], 'pe', pe, 'ps', ps)
for k = 1, 4 do
  if redis.call('EXISTS', KEYS[k]) == 1 then redis.call('PEXPIRE', KEYS[k], tonumber(ARGV[3])) end
end
return removed
",
    )
});

/// One write of an event to a guild's projection.
struct Op {
    name: &'static str,
    id: u64,
    json: Vec<u8>,
}

impl Op {
    fn new(name: &'static str, id: u64, json: Vec<u8>) -> Self {
        Self { name, id, json }
    }
}

/// Guild data of a bot kept in Redis, so that processes without the
/// guild in their own cache (broker workers, HTTP-mode replicas, services
/// written in other languages) can read it without a REST request.
///
/// # Writing
///
/// The process that receives the gateway events (a gateway proxy, or a
/// bot) feeds every event to [`apply`](Self::apply) in order, after its
/// own cache applied it, with the event's position. The projection keeps:
///
/// | Data | From | Redis |
/// |---|---|---|
/// | guild metadata (without channels, members and roles) | `GUILD_CREATE`, `GUILD_UPDATE` | `<prefix>proj:{g<id>}:meta`, field `guild` |
/// | guild channels (not threads) | `GUILD_CREATE`, `CHANNEL_*` | `<prefix>proj:{g<id>}:channels` |
/// | roles | `GUILD_CREATE`, `GUILD_UPDATE`, `GUILD_ROLE_*` | `<prefix>proj:{g<id>}:roles` |
/// | members, up to a limit per guild (off by default) | `GUILD_CREATE`, `GUILD_MEMBER_*`, `GUILD_MEMBERS_CHUNK` | `<prefix>proj:{g<id>}:members` |
/// | channel → guild index | channel writes | `<prefix>proj:channels` |
///
/// Values are Discord's JSON, as the model types serialize it, so other
/// languages can read them too. A guild's keys share a hash tag (Redis
/// Cluster); each event is applied by one Lua script, atomically.
///
/// # Consistency
///
/// - Each guild stores the position of the last event applied to it; an
///   event at an older position is ignored, so a writer that replays
///   events after a restart, or a second writer during a shard handover,
///   never moves a guild back. Positions are the cache's
///   [`EventPosition`]s: broker stream entry IDs in a gateway proxy.
/// - Readers see each event's writes all at once, but a projection lags
///   its writer by a round trip, and the guild's emojis and stickers only
///   change with `GUILD_UPDATE`. Use it where a slightly old answer is
///   fine, like a REST response.
/// - When a write fails (Redis unreachable), the guild is remembered and
///   its whole projection deleted once Redis answers again, so readers go
///   to REST instead of reading data that missed events; its next
///   `GUILD_CREATE` projects it again.
/// - An unavailable guild (an outage) keeps its data; a guild the bot
///   left is deleted.
///
/// # Memory
///
/// Every guild's keys expire [`ttl`](Self::ttl) after its last write
/// (default a day): a guild without events for that long (and no new
/// session, whose `GUILD_CREATE` writes it again) leaves the projection
/// and its readers use REST. Members are not kept unless
/// [`members_per_guild`](Self::members_per_guild) allows some; past the
/// limit new members are skipped, while kept ones are still updated and
/// removed. The channel index holds one field per channel and is cleaned
/// when channels and guilds are deleted and when a read finds a field
/// pointing to a guild that no longer has the channel.
///
/// # Reading
///
/// [`guild`](Self::guild), [`channel`](Self::channel),
/// [`role`](Self::role) and [`member`](Self::member), or the same through
/// [`ExternalStore`] in a resolver chain.
///
/// # Examples
///
/// ```no_run
/// # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_model::id::ChannelId;
/// use rda_redis::{RedisCacheProjection, RedisStore};
///
/// let store = RedisStore::connect("redis://127.0.0.1:6379").await?;
/// let projection = RedisCacheProjection::new(store);
/// if let Some(channel) = projection.channel(ChannelId::new(1).unwrap()).await? {
///     println!("#{}", channel.name);
/// }
/// # Ok(()) }
/// ```
pub struct RedisCacheProjection {
    store: RedisStore,
    ttl: Duration,
    members: u32,
    /// Guilds whose write failed: deleted once Redis answers again.
    dirty: Mutex<HashSet<GuildId>>,
}

impl RedisCacheProjection {
    /// The projection in `store` (under its prefix), with the default
    /// lifetime ([`DEFAULT_PROJECTION_TTL`]) and no members.
    pub fn new(store: RedisStore) -> Self {
        Self {
            store,
            ttl: DEFAULT_PROJECTION_TTL,
            members: 0,
            dirty: Mutex::new(HashSet::new()),
        }
    }

    /// How long a guild's projection lives after its last write; at least
    /// a minute. Only the writer's setting matters.
    #[must_use]
    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.max(Duration::from_secs(60));
        self
    }

    /// The most members kept per guild (default 0: members are not kept).
    /// Each costs a few hundred bytes of Redis memory. Only the writer's
    /// setting matters.
    #[must_use]
    pub fn members_per_guild(mut self, members: u32) -> Self {
        self.members = members;
        self
    }

    /// Whether the projection keeps members
    /// ([`members_per_guild`](Self::members_per_guild) above zero): the
    /// writer then has to parse `GUILD_MEMBERS_CHUNK` events for it.
    pub fn keeps_members(&self) -> bool {
        self.members > 0
    }

    /// Applies the events, in order, each at its position. Events that do
    /// not change projected data are skipped without a round trip.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached. The
    /// guilds of the events not applied are deleted from the projection by
    /// a later call once Redis answers again.
    pub async fn apply(
        &self,
        events: &[(&DispatchEvent, EventPosition)],
    ) -> Result<(), StoreError> {
        self.clean_dirty().await?;
        for (index, (event, position)) in events.iter().enumerate() {
            let Some((guild, ops)) = self.ops(event).await else {
                continue;
            };
            if let Err(error) = self.write(guild, *position, &ops).await {
                let mut dirty = self.dirty.lock().unwrap_or_else(PoisonError::into_inner);
                dirty.insert(guild);
                dirty.extend(
                    events[index..]
                        .iter()
                        .filter_map(|(event, _)| event.guild_id()),
                );
                return Err(error);
            }
        }
        Ok(())
    }

    /// The position of the last event applied to `guild`, if the
    /// projection has the guild.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the record is
    /// unreadable.
    pub async fn position(&self, guild: GuildId) -> Result<Option<EventPosition>, StoreError> {
        let (epoch, seq): (Option<u64>, Option<u64>) = redis::cmd("HMGET")
            .arg(self.key(guild, "meta"))
            .arg("pe")
            .arg("ps")
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(epoch
            .zip(seq)
            .map(|(epoch, seq)| EventPosition::new(epoch, seq)))
    }

    /// The guild's metadata with its current roles; `None` when the
    /// projection does not have the guild.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn guild(&self, guild: GuildId) -> Result<Option<Guild>, StoreError> {
        let (json, roles): (Option<Vec<u8>>, Vec<Vec<u8>>) = redis::pipe()
            .cmd("HGET")
            .arg(self.key(guild, "meta"))
            .arg("guild")
            .cmd("HVALS")
            .arg(self.key(guild, "roles"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let Some(mut json) = json else {
            return Ok(None);
        };
        let mut guild: Guild = parse(&mut json, "guild")?;
        guild.roles = roles
            .into_iter()
            .map(|mut role| parse(&mut role, "role"))
            .collect::<Result<_, _>>()?;
        Ok(Some(guild))
    }

    /// A guild channel; `None` when the projection does not have it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn channel(&self, channel: ChannelId) -> Result<Option<GuildChannel>, StoreError> {
        let index = self.index_key();
        let guild: Option<u64> = redis::cmd("HGET")
            .arg(&index)
            .arg(channel.get())
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let Some(guild) = guild.and_then(GuildId::new) else {
            return Ok(None);
        };
        let json: Option<Vec<u8>> = redis::cmd("HGET")
            .arg(self.key(guild, "channels"))
            .arg(channel.get())
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        match json {
            Some(mut json) => parse(&mut json, "channel").map(Some),
            None => {
                // The guild expired or no longer has the channel.
                let _: Result<i64, _> = redis::cmd("HDEL")
                    .arg(&index)
                    .arg(channel.get())
                    .query_async(&mut self.store.connection())
                    .await;
                Ok(None)
            }
        }
    }

    /// A role of `guild`; `None` when the projection does not have it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn role(
        &self,
        guild: GuildId,
        role: RoleId,
    ) -> Result<Option<GuildRole>, StoreError> {
        self.entry(guild, "roles", role.get(), "role").await
    }

    /// The member `user` of `guild`; `None` when the projection does not
    /// keep it (see [`members_per_guild`](Self::members_per_guild)).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn member(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> Result<Option<GuildMember>, StoreError> {
        self.entry(guild, "members", user.get(), "member").await
    }

    async fn entry<T: FromJson>(
        &self,
        guild: GuildId,
        kind: &str,
        id: u64,
        what: &str,
    ) -> Result<Option<T>, StoreError> {
        let json: Option<Vec<u8>> = redis::cmd("HGET")
            .arg(self.key(guild, kind))
            .arg(id)
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        json.map(|mut json| parse(&mut json, what)).transpose()
    }

    /// The key of `kind` (`meta`, `channels`, `roles`, `members`) of
    /// `guild`.
    fn key(&self, guild: GuildId, kind: &str) -> String {
        format!("{}proj:{{g{}}}:{kind}", self.store.prefix(), guild.get())
    }

    fn index_key(&self) -> String {
        format!("{}proj:channels", self.store.prefix())
    }

    /// Deletes the projections of guilds whose writes failed.
    async fn clean_dirty(&self) -> Result<(), StoreError> {
        let dirty: Vec<GuildId> = {
            let dirty = self.dirty.lock().unwrap_or_else(PoisonError::into_inner);
            if dirty.is_empty() {
                return Ok(());
            }
            dirty.iter().copied().collect()
        };
        for guild in dirty {
            self.force_reset(guild).await?;
            self.dirty
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&guild);
        }
        Ok(())
    }

    /// Runs the operations of one event on `guild`'s projection and
    /// updates the channel index.
    async fn write(
        &self,
        guild: GuildId,
        position: EventPosition,
        ops: &[Op],
    ) -> Result<(), StoreError> {
        let mut invocation = APPLY.prepare_invoke();
        for kind in ["meta", "channels", "roles", "members"] {
            invocation.key(self.key(guild, kind));
        }
        invocation
            .arg(position.epoch)
            .arg(position.seq)
            .arg(millis(self.ttl))
            .arg(self.members);
        for op in ops {
            invocation.arg(op.name).arg(op.id).arg(op.json.as_slice());
        }
        let reply: Value = invocation
            .invoke_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let removed = match reply {
            Value::Int(_) => return Ok(()),
            reply => reply::array(reply, "projection write")?,
        };
        let index = self.index_key();
        let mut pipe = redis::pipe();
        for id in removed {
            pipe.cmd("HDEL")
                .arg(&index)
                .arg(reply::text(id, "projection write")?)
                .ignore();
        }
        for op in ops.iter().filter(|op| op.name == "channel") {
            pipe.cmd("HSET")
                .arg(&index)
                .arg(op.id)
                .arg(guild.get())
                .ignore();
        }
        pipe.cmd("PEXPIRE")
            .arg(&index)
            .arg(millis(self.ttl))
            .ignore();
        let () = pipe
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Deletes a guild's projection with its position, so the next event
    /// written for it starts afresh.
    async fn force_reset(&self, guild: GuildId) -> Result<(), StoreError> {
        let channels: Vec<String> = redis::cmd("HKEYS")
            .arg(self.key(guild, "channels"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let mut pipe = redis::pipe();
        pipe.cmd("DEL")
            .arg(self.key(guild, "meta"))
            .arg(self.key(guild, "channels"))
            .arg(self.key(guild, "roles"))
            .arg(self.key(guild, "members"))
            .ignore();
        if !channels.is_empty() {
            pipe.cmd("HDEL")
                .arg(self.index_key())
                .arg(channels)
                .ignore();
        }
        let () = pipe
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// The guild and the operations `event` means for the projection;
    /// `None` for events that change nothing it keeps.
    async fn ops(&self, event: &DispatchEvent) -> Option<(GuildId, Vec<Op>)> {
        let members = self.members > 0;
        let mut ops = Vec::new();
        let guild = match event {
            DispatchEvent::GuildCreate(create) => {
                let GuildCreate::Available(available) = &**create else {
                    return None;
                };
                ops.push(Op::new("reset", 0, Vec::new()));
                let guild = Guild::from(&**available);
                push_guild(&mut ops, &guild)?;
                for channel in &available.channels {
                    if let Channel::Guild(channel) = channel {
                        ops.push(Op::new("channel", channel.id.get(), json(channel)?));
                    }
                }
                if members {
                    let limit = usize::try_from(self.members).unwrap_or(usize::MAX);
                    for member in available.members.iter().take(limit) {
                        ops.push(Op::new("member", member.user.id.get(), json(member)?));
                    }
                }
                available.id
            }
            DispatchEvent::GuildUpdate(guild) => {
                push_guild(&mut ops, guild)?;
                guild.id
            }
            DispatchEvent::GuildDelete(gone) if gone.unavailable != Some(true) => {
                ops.push(Op::new("reset", 0, Vec::new()));
                gone.id
            }
            DispatchEvent::ChannelCreate(channel) | DispatchEvent::ChannelUpdate(channel) => {
                let Channel::Guild(channel) = &**channel else {
                    return None;
                };
                ops.push(Op::new("channel", channel.id.get(), json(channel)?));
                channel.guild_id
            }
            DispatchEvent::ChannelDelete(channel) => {
                let Channel::Guild(channel) = &**channel else {
                    return None;
                };
                ops.push(Op::new("channel-", channel.id.get(), Vec::new()));
                channel.guild_id
            }
            DispatchEvent::GuildRoleCreate(event) | DispatchEvent::GuildRoleUpdate(event) => {
                ops.push(Op::new("role", event.role.id.get(), json(&event.role)?));
                event.guild_id
            }
            DispatchEvent::GuildRoleDelete(event) => {
                ops.push(Op::new("role-", event.role_id.get(), Vec::new()));
                event.guild_id
            }
            DispatchEvent::GuildMemberAdd(add) if members => {
                let member: GuildMember = convert(&**add)?;
                ops.push(Op::new("member", add.user.id.get(), json(&member)?));
                add.guild_id
            }
            DispatchEvent::GuildMemberUpdate(update) if members => {
                let mut update = (**update).clone();
                if update.joined_at.is_none() {
                    // Discord may leave `joined_at` out; take the kept one.
                    let kept = self.member(update.guild_id, update.user.id).await.ok()??;
                    update.joined_at = Some(kept.joined_at);
                }
                let member: GuildMember = convert(&update)?;
                ops.push(Op::new("member", update.user.id.get(), json(&member)?));
                update.guild_id
            }
            DispatchEvent::GuildMemberRemove(remove) if members => {
                ops.push(Op::new("member-", remove.user.id.get(), Vec::new()));
                remove.guild_id
            }
            DispatchEvent::GuildMembersChunk(chunk) if members => {
                for member in &chunk.members {
                    ops.push(Op::new("member", member.user.id.get(), json(member)?));
                }
                chunk.guild_id
            }
            _ => return None,
        };
        Some((guild, ops))
    }
}

/// Writes a guild's metadata (roles apart) and replaces its roles.
fn push_guild(ops: &mut Vec<Op>, guild: &Guild) -> Option<()> {
    let mut metadata = guild.clone();
    metadata.roles = Vec::new();
    metadata.extra = None;
    ops.push(Op::new("guild", guild.id.get(), json(&metadata)?));
    ops.push(Op::new("roles-reset", 0, Vec::new()));
    for role in &guild.roles {
        ops.push(Op::new("role", role.id.get(), json(role)?));
    }
    Some(())
}

/// A value as JSON; `None` (the event is skipped) if it cannot be encoded,
/// which the model types never do.
fn json<T: Serialize + ?Sized>(value: &T) -> Option<Vec<u8>> {
    to_vec(value).ok()
}

/// A gateway payload as the model type with the same fields (unknown keys
/// such as `guild_id` are dropped).
fn convert<T: FromJson + Clearable>(value: &impl Serialize) -> Option<T> {
    let mut bytes = to_vec(value).ok()?;
    let mut converted = T::from_json(&mut bytes).ok()?;
    converted.clear_extra();
    Some(converted)
}

/// Model types whose unknown keys can be dropped.
trait Clearable {
    fn clear_extra(&mut self);
}

impl Clearable for GuildMember {
    fn clear_extra(&mut self) {
        self.extra = None;
    }
}

/// Parses a stored value.
fn parse<T: FromJson>(json: &mut [u8], what: &str) -> Result<T, StoreError> {
    T::from_json(json).map_err(|_| corrupt(&format!("projection {what}")))
}

impl ExternalStore for RedisCacheProjection {
    fn guild(&self, guild: GuildId) -> BoxFuture<'_, Result<Option<Guild>, ExternalStoreError>> {
        Box::pin(async move {
            Self::guild(self, guild)
                .await
                .map_err(ExternalStoreError::new)
        })
    }

    fn channel(
        &self,
        channel: ChannelId,
    ) -> BoxFuture<'_, Result<Option<GuildChannel>, ExternalStoreError>> {
        Box::pin(async move {
            Self::channel(self, channel)
                .await
                .map_err(ExternalStoreError::new)
        })
    }

    fn role(
        &self,
        guild: GuildId,
        role: RoleId,
    ) -> BoxFuture<'_, Result<Option<GuildRole>, ExternalStoreError>> {
        Box::pin(async move {
            Self::role(self, guild, role)
                .await
                .map_err(ExternalStoreError::new)
        })
    }

    fn member(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> BoxFuture<'_, Result<Option<GuildMember>, ExternalStoreError>> {
        Box::pin(async move {
            Self::member(self, guild, user)
                .await
                .map_err(ExternalStoreError::new)
        })
    }
}

impl fmt::Debug for RedisCacheProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisCacheProjection")
            .field("prefix", &self.store.prefix())
            .field("ttl", &self.ttl)
            .field("members_per_guild", &self.members)
            .finish_non_exhaustive()
    }
}
