//! [`RedisCacheProjection`]: a read-only copy of guild data in Redis,
//! written by the process that receives the gateway events and read by
//! every other process through [`ExternalStore`].

use std::collections::HashSet;
use std::fmt;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_cache::{EventPosition, ExternalStore, ExternalStoreError};
use rda_model::channel::{Channel, Thread};
use rda_model::gateway::{DispatchEvent, GuildCreate};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildMember, GuildRole, GuildSticker};
use rda_model::id::{ChannelId, EmojiId, GuildId, RoleId, StickerId, UserId};
use rda_model::json::{FromJson, Serialize, to_vec};
use rda_model::voice::VoiceState;
use rda_store::{StoreError, StoreErrorKind};
use redis::{Script, Value};

use crate::{RedisStore, corrupt, reply, script_ttl, unavailable};

/// How long a guild's projection lives after its last write by default.
pub const DEFAULT_PROJECTION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// `KEYS[1]` the guild's meta hash (`guild` JSON and the position `pe`,
/// `ps`), then hashes of ID → JSON: `[2]` channels, `[3]` roles, `[4]`
/// members, `[5]` threads, `[6]` emojis, `[7]` stickers, `[8]` voice
/// states. `ARGV[1]`, `[2]` the event's position, `[3]`
/// the lifetime in ms, `[4]` the most members kept, then operations as
/// triples of name, ID and JSON.
///
/// Operations on a hash are named after its kind (`channel`, `role`, ...):
/// `<kind>` sets an entry, `<kind>?` sets it only if it is there, `<kind>-`
/// deletes one, `<kind>*` empties the hash. `reset` deletes the whole
/// guild, `guild` sets its metadata, `threads-sync` deletes the active
/// threads of the parents in the JSON list (all of them for an empty
/// string).
///
/// An event older than the guild's position is ignored (`-1`); otherwise
/// returns two lists, the IDs of the channels and of the threads it
/// removed, for the indexes.
static APPLY: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
local pe = tonumber(ARGV[1])
local ps = tonumber(ARGV[2])
local old = redis.call('HMGET', KEYS[1], 'pe', 'ps')
local oe = tonumber(old[1])
if oe and (pe < oe or (pe == oe and ps < tonumber(old[2]))) then return -1 end
local cap = tonumber(ARGV[4])
local hashes = {channel = 2, role = 3, member = 4, thread = 5, emoji = 6, sticker = 7, voice = 8}
local channels, threads = {}, {}
local function forget(key, list)
  for _, id in ipairs(redis.call('HKEYS', key)) do table.insert(list, id) end
end
-- Deletes the threads `matches` selects; an unreadable one goes too.
local function drop_threads(matches)
  local all = redis.call('HGETALL', KEYS[5])
  for j = 1, #all, 2 do
    local ok, thread = pcall(cjson.decode, all[j + 1])
    if not ok or type(thread) ~= 'table' or matches(thread) then
      redis.call('HDEL', KEYS[5], all[j])
      table.insert(threads, all[j])
    end
  end
end
for i = 5, #ARGV, 3 do
  local op = ARGV[i]
  local id = ARGV[i + 1]
  local json = ARGV[i + 2]
  local kind, mode = string.match(op, '^(%l+)([?*-]?)$')
  local key = kind and hashes[kind] and KEYS[hashes[kind]]
  if op == 'reset' then
    forget(KEYS[2], channels)
    forget(KEYS[5], threads)
    redis.call('DEL', unpack(KEYS))
  elseif op == 'guild' then
    redis.call('HSET', KEYS[1], 'guild', json)
  elseif op == 'threads-sync' then
    local parents, all = {}, json == ''
    if not all then
      for _, parent in ipairs(cjson.decode(json)) do parents[parent] = true end
    end
    drop_threads(function(thread)
      local meta = thread.thread_metadata
      local archived = type(meta) == 'table' and meta.archived == true
      return not archived and (all or parents[thread.parent_id] == true)
    end)
  elseif key and mode == '' then
    if kind ~= 'member' or redis.call('HEXISTS', key, id) == 1 or redis.call('HLEN', key) < cap then
      redis.call('HSET', key, id, json)
    end
  elseif key and mode == '?' then
    if redis.call('HEXISTS', key, id) == 1 then redis.call('HSET', key, id, json) end
  elseif key and mode == '-' then
    redis.call('HDEL', key, id)
    if kind == 'channel' then
      table.insert(channels, id)
      -- A channel's threads go with it.
      drop_threads(function(thread) return thread.parent_id == id end)
    elseif kind == 'thread' then
      table.insert(threads, id)
    end
  elseif key and mode == '*' then
    redis.call('DEL', key)
  end
end
redis.call('HSET', KEYS[1], 'pe', pe, 'ps', ps)
for k = 1, #KEYS do
  if redis.call('EXISTS', KEYS[k]) == 1 then redis.call('PEXPIRE', KEYS[k], tonumber(ARGV[3])) end
end
return {channels, threads}
",
    )
});

/// The hashes of a guild's projection, in the order of the script's keys.
const KINDS: [&str; 8] = [
    "meta", "channels", "roles", "members", "threads", "emojis", "stickers", "voice",
];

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

/// The stored entry that an event changes only in part.
#[derive(Default)]
struct Kept {
    channel: Option<GuildChannel>,
    thread: Option<Thread>,
    member: Option<GuildMember>,
}

/// What was read, with an entry that cannot be decoded taken as missing: the
/// event replaces it.
fn readable<T>(read: Result<Option<T>, StoreError>) -> Result<Option<T>, StoreError> {
    match read {
        Err(error) if error.kind() == StoreErrorKind::Corrupt => Ok(None),
        read => read,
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
/// | guild metadata (without channels, members, roles, emojis and stickers) | `GUILD_CREATE`, `GUILD_UPDATE` | `<prefix>proj:{g<id>}:meta`, field `guild` |
/// | guild channels (not threads) | `GUILD_CREATE`, `CHANNEL_*`, `CHANNEL_PINS_UPDATE` (time of the last pin) | `<prefix>proj:{g<id>}:channels` |
/// | roles | `GUILD_CREATE`, `GUILD_UPDATE`, `GUILD_ROLE_*` | `<prefix>proj:{g<id>}:roles` |
/// | custom emojis | `GUILD_CREATE`, `GUILD_UPDATE`, `GUILD_EMOJIS_UPDATE` | `<prefix>proj:{g<id>}:emojis` |
/// | custom stickers | `GUILD_CREATE`, `GUILD_UPDATE`, `GUILD_STICKERS_UPDATE` | `<prefix>proj:{g<id>}:stickers` |
/// | members, up to a limit per guild (off by default) | `GUILD_CREATE`, `GUILD_MEMBER_*`, `GUILD_MEMBERS_CHUNK` | `<prefix>proj:{g<id>}:members` |
/// | voice states of users in a voice channel (off by default) | `GUILD_CREATE`, `VOICE_STATE_UPDATE` | `<prefix>proj:{g<id>}:voice` |
/// | active threads, and archived ones the writer saw archived | `GUILD_CREATE`, `THREAD_*`, `THREAD_LIST_SYNC`, `THREAD_MEMBERS_UPDATE` (member count), `CHANNEL_PINS_UPDATE` (time of the last pin) | `<prefix>proj:{g<id>}:threads` |
/// | channel → guild index | channel writes | `<prefix>proj:channels` |
/// | thread → guild index | thread writes | `<prefix>proj:threads` |
///
/// Values are Discord's JSON, as the model types serialize it, so other
/// languages can read them too. A guild's keys share a hash tag (Redis
/// Cluster); each event is applied by one Lua script, atomically.
///
/// Threads follow the same rules as the local cache: `THREAD_LIST_SYNC`
/// replaces the active threads of the parent channels it names (of the
/// whole guild when it names none) and keeps archived ones; deleting a
/// channel deletes its threads. Threads are kept without the bot's own
/// thread member (`member`), which says nothing to other processes.
///
/// # Consistency
///
/// - Each guild stores the position of the last event applied to it; an
///   event at an older position is ignored, so a writer that replays
///   events after a restart, or a second writer during a shard handover,
///   never moves a guild back. Positions are the cache's
///   [`EventPosition`]s: broker stream entry IDs in a gateway proxy.
/// - Readers see each event's writes all at once, but a projection lags
///   its writer by a round trip. Use it where a slightly old answer is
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
/// removed. Voice states are not kept unless
/// [`voice_states`](Self::voice_states) turns them on: they change with
/// every mute and move, so each costs a write. The channel and thread
/// indexes hold one field per channel or
/// thread and are cleaned when channels, threads and guilds are deleted
/// and when a read finds a field pointing to a guild that no longer has
/// the channel or thread.
///
/// # Reading
///
/// [`guild`](Self::guild), [`channel`](Self::channel),
/// [`thread`](Self::thread), [`role`](Self::role),
/// [`emoji`](Self::emoji), [`sticker`](Self::sticker),
/// [`member`](Self::member) and [`voice_state`](Self::voice_state), or
/// the same through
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
    voice_states: bool,
    /// Guilds whose write failed: deleted once Redis answers again.
    dirty: Mutex<HashSet<GuildId>>,
}

impl RedisCacheProjection {
    /// The projection in `store` (under its prefix), with the default
    /// lifetime ([`DEFAULT_PROJECTION_TTL`]), no members and no voice
    /// states.
    pub fn new(store: RedisStore) -> Self {
        Self {
            store,
            ttl: DEFAULT_PROJECTION_TTL,
            members: 0,
            voice_states: false,
            dirty: Mutex::new(HashSet::new()),
        }
    }

    /// How long a guild's projection lives after its last write; at least
    /// a minute, at most about a hundred years. Only the writer's setting
    /// matters.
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

    /// Whether to keep the voice states of users in voice channels
    /// (default `false`). A guild with active voice channels sends a
    /// `VOICE_STATE_UPDATE` for every join, move, mute and deafen, and
    /// each becomes a write. Only the writer's setting matters.
    #[must_use]
    pub fn voice_states(mut self, keep: bool) -> Self {
        self.voice_states = keep;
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
        if let Err(error) = self.clean_dirty().await {
            self.missed(events);
            return Err(error);
        }
        for (index, (event, position)) in events.iter().enumerate() {
            if let Err(error) = self.apply_one(event, *position).await {
                self.missed(&events[index..]);
                return Err(error);
            }
        }
        Ok(())
    }

    async fn apply_one(
        &self,
        event: &DispatchEvent,
        position: EventPosition,
    ) -> Result<(), StoreError> {
        let kept = self.kept(event).await?;
        match self.ops(event, kept) {
            Some((guild, ops)) => self.write(guild, position, &ops).await,
            None => Ok(()),
        }
    }

    /// Remembers the guilds whose projection is out of date because `events`
    /// were not applied.
    fn missed(&self, events: &[(&DispatchEvent, EventPosition)]) {
        self.dirty
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(
                events
                    .iter()
                    .filter(|(event, _)| self.projects(event))
                    .filter_map(|(event, _)| event.guild_id()),
            );
    }

    /// Whether `event` changes what the projection keeps, as
    /// [`ops`](Self::ops) decides.
    fn projects(&self, event: &DispatchEvent) -> bool {
        match event {
            DispatchEvent::GuildCreate(create) => matches!(&**create, GuildCreate::Available(_)),
            DispatchEvent::GuildDelete(gone) => gone.unavailable != Some(true),
            DispatchEvent::GuildUpdate(_)
            | DispatchEvent::ChannelCreate(_)
            | DispatchEvent::ChannelUpdate(_)
            | DispatchEvent::ChannelDelete(_)
            | DispatchEvent::ChannelPinsUpdate(_)
            | DispatchEvent::ThreadCreate(_)
            | DispatchEvent::ThreadUpdate(_)
            | DispatchEvent::ThreadDelete(_)
            | DispatchEvent::ThreadListSync(_)
            | DispatchEvent::ThreadMembersUpdate(_)
            | DispatchEvent::GuildRoleCreate(_)
            | DispatchEvent::GuildRoleUpdate(_)
            | DispatchEvent::GuildRoleDelete(_)
            | DispatchEvent::GuildEmojisUpdate(_)
            | DispatchEvent::GuildStickersUpdate(_) => true,
            DispatchEvent::GuildMemberAdd(_)
            | DispatchEvent::GuildMemberUpdate(_)
            | DispatchEvent::GuildMemberRemove(_)
            | DispatchEvent::GuildMembersChunk(_) => self.keeps_members(),
            DispatchEvent::VoiceStateUpdate(_) => self.voice_states,
            _ => false,
        }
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

    /// The guild's metadata with its current roles, emojis and stickers
    /// (in no particular order); `None` when the projection does not have
    /// the guild.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn guild(&self, guild: GuildId) -> Result<Option<Guild>, StoreError> {
        type Reply = (Option<Vec<u8>>, Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<Vec<u8>>);
        let (json, roles, emojis, stickers): Reply = redis::pipe()
            .cmd("HGET")
            .arg(self.key(guild, "meta"))
            .arg("guild")
            .cmd("HVALS")
            .arg(self.key(guild, "roles"))
            .cmd("HVALS")
            .arg(self.key(guild, "emojis"))
            .cmd("HVALS")
            .arg(self.key(guild, "stickers"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let Some(mut json) = json else {
            return Ok(None);
        };
        let mut guild: Guild = parse(&mut json, "guild")?;
        guild.roles = parse_all(roles, "role")?;
        guild.emojis = parse_all(emojis, "emoji")?;
        guild.stickers = Some(parse_all(stickers, "sticker")?);
        Ok(Some(guild))
    }

    /// A guild channel (not a thread); `None` when the projection does not
    /// have it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn channel(&self, channel: ChannelId) -> Result<Option<GuildChannel>, StoreError> {
        self.indexed("channels", channel, "channel").await
    }

    /// A thread, active or archived; `None` when the projection does not
    /// have it. Its `member` (the bot's own thread member) is always
    /// `None`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn thread(&self, thread: ChannelId) -> Result<Option<Thread>, StoreError> {
        self.indexed("threads", thread, "thread").await
    }

    /// An entry of the guild hash `kind` (`channels` or `threads`) found
    /// through the index of the same name.
    async fn indexed<T: FromJson>(
        &self,
        kind: &str,
        id: ChannelId,
        what: &str,
    ) -> Result<Option<T>, StoreError> {
        let index = self.index_key(kind);
        let guild: Option<u64> = redis::cmd("HGET")
            .arg(&index)
            .arg(id.get())
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let Some(guild) = guild.and_then(GuildId::new) else {
            return Ok(None);
        };
        let json: Option<Vec<u8>> = redis::cmd("HGET")
            .arg(self.key(guild, kind))
            .arg(id.get())
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        match json {
            Some(mut json) => parse(&mut json, what).map(Some),
            None => {
                // The guild expired or no longer has the entry.
                let _: Result<i64, _> = redis::cmd("HDEL")
                    .arg(&index)
                    .arg(id.get())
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

    /// A custom emoji of `guild`; `None` when the projection does not have
    /// it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn emoji(&self, guild: GuildId, emoji: EmojiId) -> Result<Option<Emoji>, StoreError> {
        self.entry(guild, "emojis", emoji.get(), "emoji").await
    }

    /// A custom sticker of `guild`; `None` when the projection does not
    /// have it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn sticker(
        &self,
        guild: GuildId,
        sticker: StickerId,
    ) -> Result<Option<GuildSticker>, StoreError> {
        self.entry(guild, "stickers", sticker.get(), "sticker")
            .await
    }

    /// The voice state of `user` in `guild`; `None` when the user is not
    /// in a voice channel or the projection does not keep voice states
    /// (see [`voice_states`](Self::voice_states)). Its `member` is always
    /// `None`; read it with [`member`](Self::member).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when Redis cannot be reached or the data is
    /// unreadable.
    pub async fn voice_state(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> Result<Option<VoiceState>, StoreError> {
        self.entry(guild, "voice", user.get(), "voice state").await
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

    /// The key of `kind` (one of [`KINDS`]) of `guild`.
    fn key(&self, guild: GuildId, kind: &str) -> String {
        format!("{}proj:{{g{}}}:{kind}", self.store.prefix(), guild.get())
    }

    /// The key of the index from channel or thread IDs to guild IDs,
    /// `kind` being `channels` or `threads`.
    fn index_key(&self, kind: &str) -> String {
        format!("{}proj:{kind}", self.store.prefix())
    }

    /// Deletes the projections of guilds that missed an event.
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
        for kind in KINDS {
            invocation.key(self.key(guild, kind));
        }
        invocation
            .arg(position.epoch)
            .arg(position.seq)
            .arg(script_ttl(self.ttl))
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
        let [channels, threads]: [Value; 2] = removed
            .try_into()
            .map_err(|_| corrupt("projection write"))?;
        let mut pipe = redis::pipe();
        for (kind, removed, set) in [
            ("channels", channels, "channel"),
            ("threads", threads, "thread"),
        ] {
            let index = self.index_key(kind);
            for id in reply::array(removed, "projection write")? {
                pipe.cmd("HDEL")
                    .arg(&index)
                    .arg(reply::text(id, "projection write")?)
                    .ignore();
            }
            for op in ops.iter().filter(|op| op.name == set) {
                pipe.cmd("HSET")
                    .arg(&index)
                    .arg(op.id)
                    .arg(guild.get())
                    .ignore();
            }
            pipe.cmd("PEXPIRE")
                .arg(&index)
                .arg(script_ttl(self.ttl))
                .ignore();
        }
        let () = pipe
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Deletes a guild's projection with its position, so the next event
    /// written for it starts afresh.
    async fn force_reset(&self, guild: GuildId) -> Result<(), StoreError> {
        let (channels, threads): (Vec<String>, Vec<String>) = redis::pipe()
            .cmd("HKEYS")
            .arg(self.key(guild, "channels"))
            .cmd("HKEYS")
            .arg(self.key(guild, "threads"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        let mut pipe = redis::pipe();
        pipe.cmd("DEL");
        for kind in KINDS {
            pipe.arg(self.key(guild, kind));
        }
        pipe.ignore();
        for (kind, ids) in [("channels", channels), ("threads", threads)] {
            if !ids.is_empty() {
                pipe.cmd("HDEL").arg(self.index_key(kind)).arg(ids).ignore();
            }
        }
        let () = pipe
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Reads the stored entry that `event` changes only in part.
    async fn kept(&self, event: &DispatchEvent) -> Result<Kept, StoreError> {
        let mut kept = Kept::default();
        match event {
            DispatchEvent::ThreadMembersUpdate(update) => {
                let id = update.id.get();
                kept.thread = readable(self.entry(update.guild_id, "threads", id, "thread").await)?;
            }
            DispatchEvent::ChannelPinsUpdate(pins) => {
                // Pins of a direct message channel have no guild.
                if let Some(guild) = pins.guild_id {
                    let id = pins.channel_id.get();
                    kept.channel = readable(self.entry(guild, "channels", id, "channel").await)?;
                    if kept.channel.is_none() {
                        kept.thread = readable(self.entry(guild, "threads", id, "thread").await)?;
                    }
                }
            }
            // discord: developers/events/gateway-events.mdx, "Guild Member
            // Update": `joined_at` may be null and `deaf`, `mute`, `pending`
            // may be missing (`flags` too, in discord-api-types).
            DispatchEvent::GuildMemberUpdate(update)
                if self.keeps_members()
                    && (update.joined_at.is_none()
                        || update.deaf.is_none()
                        || update.mute.is_none()
                        || update.pending.is_none()
                        || update.flags.is_none()) =>
            {
                kept.member = readable(self.member(update.guild_id, update.user.id).await)?;
            }
            _ => {}
        }
        Ok(kept)
    }

    /// The guild and the operations `event` means for the projection, given
    /// the entry it changes in part ([`kept`](Self::kept)); `None` for events
    /// that change nothing the projection keeps.
    fn ops(&self, event: &DispatchEvent, kept: Kept) -> Option<(GuildId, Vec<Op>)> {
        let members = self.keeps_members();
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
                for thread in &available.threads {
                    ops.push(Op::new("thread", thread.id.get(), thread_json(thread)?));
                }
                if self.voice_states {
                    for state in &available.voice_states {
                        push_voice_state(&mut ops, state)?;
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
            DispatchEvent::ThreadCreate(create) => {
                let thread = Thread::from(&**create);
                ops.push(Op::new("thread", thread.id.get(), thread_json(&thread)?));
                thread.guild_id
            }
            DispatchEvent::ThreadUpdate(thread) => {
                ops.push(Op::new("thread", thread.id.get(), thread_json(thread)?));
                thread.guild_id
            }
            DispatchEvent::ThreadDelete(thread) => {
                ops.push(Op::new("thread-", thread.id.get(), Vec::new()));
                thread.guild_id
            }
            DispatchEvent::ThreadListSync(sync) => {
                // discord: developers/events/gateway-events.mdx, "Thread List
                // Sync": the active threads of `channel_ids` (of the whole
                // guild without it) are replaced; archived ones are not sent.
                let parents = match &sync.channel_ids {
                    Some(parents) => json(parents)?,
                    None => Vec::new(),
                };
                ops.push(Op::new("threads-sync", 0, parents));
                for thread in &sync.threads {
                    ops.push(Op::new("thread", thread.id.get(), thread_json(thread)?));
                }
                sync.guild_id
            }
            DispatchEvent::ThreadMembersUpdate(update) => {
                // discord: developers/events/gateway-events.mdx, "Thread
                // Members Update": carries the thread's new member count.
                let mut thread = kept.thread?;
                thread.member_count = update.member_count;
                // Only if the thread is still there when the write runs.
                ops.push(Op::new("thread?", update.id.get(), json(&thread)?));
                update.guild_id
            }
            DispatchEvent::ChannelPinsUpdate(pins) => {
                // discord: developers/events/gateway-events.mdx, "Channel Pins
                // Update": carries the time of the newest pin; the channel
                // may be a thread, as in the local cache.
                let guild = pins.guild_id?;
                let id = pins.channel_id.get();
                if let Some(mut channel) = kept.channel {
                    channel.last_pin_timestamp = pins.last_pin_timestamp;
                    ops.push(Op::new("channel?", id, json(&channel)?));
                } else {
                    let mut thread = kept.thread?;
                    thread.last_pin_timestamp = pins.last_pin_timestamp;
                    ops.push(Op::new("thread?", id, json(&thread)?));
                }
                guild
            }
            DispatchEvent::GuildRoleCreate(event) | DispatchEvent::GuildRoleUpdate(event) => {
                ops.push(Op::new("role", event.role.id.get(), json(&event.role)?));
                event.guild_id
            }
            DispatchEvent::GuildRoleDelete(event) => {
                ops.push(Op::new("role-", event.role_id.get(), Vec::new()));
                event.guild_id
            }
            DispatchEvent::GuildEmojisUpdate(event) => {
                // discord: developers/events/gateway-events.mdx, "Guild Emojis
                // Update": the guild's whole emoji list.
                push_emojis(&mut ops, &event.emojis)?;
                event.guild_id
            }
            DispatchEvent::GuildStickersUpdate(event) => {
                // discord: developers/events/gateway-events.mdx, "Guild
                // Stickers Update": the guild's whole sticker list.
                push_stickers(&mut ops, &event.stickers)?;
                event.guild_id
            }
            DispatchEvent::GuildMemberAdd(add) if members => {
                let member: GuildMember = convert(&**add)?;
                ops.push(Op::new("member", add.user.id.get(), json(&member)?));
                add.guild_id
            }
            DispatchEvent::GuildMemberUpdate(update) if members => {
                let mut update = (**update).clone();
                // What the update leaves out is as it was. Without a kept
                // member, missing flags read as false and no flags, and a
                // missing `joined_at` stays unknown, as it is for a guest.
                if let Some(kept) = &kept.member {
                    if update.joined_at.is_none() {
                        update.joined_at = kept.joined_at;
                    }
                    update.deaf.get_or_insert(kept.deaf);
                    update.mute.get_or_insert(kept.mute);
                    update.pending.get_or_insert(kept.pending);
                    update.flags.get_or_insert(kept.flags);
                }
                let member: GuildMember = convert(&update)?;
                ops.push(Op::new("member", update.user.id.get(), json(&member)?));
                update.guild_id
            }
            DispatchEvent::GuildMemberRemove(remove) if members => {
                ops.push(Op::new("member-", remove.user.id.get(), Vec::new()));
                remove.guild_id
            }
            DispatchEvent::VoiceStateUpdate(state) if self.voice_states => {
                // Voice states outside a guild (calls) have no `guild_id`.
                let guild = state.guild_id?;
                push_voice_state(&mut ops, state)?;
                guild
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

/// Writes a guild's metadata (roles, emojis and stickers apart) and
/// replaces its roles, emojis and stickers (the stickers only if the guild
/// has the list), as the local cache does.
fn push_guild(ops: &mut Vec<Op>, guild: &Guild) -> Option<()> {
    let mut metadata = guild.clone();
    metadata.roles = Vec::new();
    metadata.emojis = Vec::new();
    metadata.stickers = None;
    metadata.extra = None;
    ops.push(Op::new("guild", guild.id.get(), json(&metadata)?));
    ops.push(Op::new("role*", 0, Vec::new()));
    for role in &guild.roles {
        ops.push(Op::new("role", role.id.get(), json(role)?));
    }
    push_emojis(ops, &guild.emojis)?;
    // discord: developers/resources/guild.mdx, "Guild Structure":
    // `stickers?`; a guild without the list keeps the stored stickers.
    match &guild.stickers {
        Some(stickers) => push_stickers(ops, stickers),
        None => Some(()),
    }
}

/// Replaces a guild's emojis with `emojis`.
fn push_emojis(ops: &mut Vec<Op>, emojis: &[Emoji]) -> Option<()> {
    ops.push(Op::new("emoji*", 0, Vec::new()));
    for emoji in emojis {
        ops.push(Op::new("emoji", emoji.id.get(), json(emoji)?));
    }
    Some(())
}

/// Replaces a guild's stickers with `stickers`.
fn push_stickers(ops: &mut Vec<Op>, stickers: &[GuildSticker]) -> Option<()> {
    ops.push(Op::new("sticker*", 0, Vec::new()));
    for sticker in stickers {
        ops.push(Op::new("sticker", sticker.id.get(), json(sticker)?));
    }
    Some(())
}

/// Writes a voice state, or deletes it when the user left voice.
fn push_voice_state(ops: &mut Vec<Op>, state: &VoiceState) -> Option<()> {
    let user = state.user_id.get();
    // discord: developers/resources/voice.mdx, "Voice State Object":
    // `channel_id` is null once the user left the voice channel.
    if state.channel_id.is_none() {
        ops.push(Op::new("voice-", user, Vec::new()));
        return Some(());
    }
    // The member is kept (or not) with the members.
    let mut state = state.clone();
    state.member = None;
    ops.push(Op::new("voice", user, json(&state)?));
    Some(())
}

/// A thread as JSON, without the bot's own thread member.
fn thread_json(thread: &Thread) -> Option<Vec<u8>> {
    let mut thread = thread.clone();
    thread.member = None;
    json(&thread)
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

/// Parses stored values.
fn parse_all<T: FromJson>(values: Vec<Vec<u8>>, what: &str) -> Result<Vec<T>, StoreError> {
    values
        .into_iter()
        .map(|mut value| parse(&mut value, what))
        .collect()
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

    fn thread(
        &self,
        thread: ChannelId,
    ) -> BoxFuture<'_, Result<Option<Thread>, ExternalStoreError>> {
        Box::pin(async move {
            Self::thread(self, thread)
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

    fn emoji(
        &self,
        guild: GuildId,
        emoji: EmojiId,
    ) -> BoxFuture<'_, Result<Option<Emoji>, ExternalStoreError>> {
        Box::pin(async move {
            Self::emoji(self, guild, emoji)
                .await
                .map_err(ExternalStoreError::new)
        })
    }

    fn sticker(
        &self,
        guild: GuildId,
        sticker: StickerId,
    ) -> BoxFuture<'_, Result<Option<GuildSticker>, ExternalStoreError>> {
        Box::pin(async move {
            Self::sticker(self, guild, sticker)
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

    fn voice_state(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> BoxFuture<'_, Result<Option<VoiceState>, ExternalStoreError>> {
        Box::pin(async move {
            Self::voice_state(self, guild, user)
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
            .field("voice_states", &self.voice_states)
            .finish_non_exhaustive()
    }
}
