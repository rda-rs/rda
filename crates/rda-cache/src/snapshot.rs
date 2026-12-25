//! Cache snapshots: the cached guilds of a shard written to bytes at
//! shutdown and loaded at the next start, so a bot that resumes its
//! gateway session after a restart has a complete cache at once (a resumed
//! session does not send `GUILD_CREATE` again).
//!
//! [`Cache::snapshot`] takes the *cut*: it copies the `Arc`s of one shard's
//! guilds, holding each lock only briefly. [`CacheSnapshot::encode`] then
//! serializes and compresses them without any lock, so it can run on a
//! blocking thread. [`Cache::restore`] checks and decodes a snapshot fully
//! before it changes the cache: a damaged or incompatible snapshot is
//! refused as a whole and never loaded in part.
//!
//! # What a snapshot contains
//!
//! Per guild: its state and applied event position, the guild metadata,
//! roles, channels (obfuscated ones with only their reliable fields),
//! emojis, stickers, stage instances, scheduled events, soundboard sounds,
//! auto moderation rules and integrations; its active threads and which of
//! them the bot joined; its cached members with their users; and its voice
//! states. Also the bot's user ID.
//!
//! Left out: presences and messages (personal data that is not needed to
//! resume and goes stale fast), bans, invites, thread members, DM
//! channels, entitlements and subscriptions. They refill from live events.
//! Custom models ([`CacheModel`](crate::CacheModel)) are user types the
//! cache cannot serialize: a cache that keeps them refuses to restore a
//! snapshot ([`SnapshotError::CustomModels`]).
//!
//! # Format
//!
//! A 36-byte header (magic `RDACACHE`, format version, codec, scope, shard
//! and shard count or partition and partition count, body length and an
//! FNV-1a checksum of the stored body) followed by
//! the body, LZ4-compressed when larger than 512 bytes. Model values are
//! stored as JSON in Discord's shape, read back by the same parser as
//! gateway events. An unknown version, a wrong checksum or any decode error
//! refuses the snapshot.
//!
//! # Partition snapshots
//!
//! A gateway process that publishes events to a broker serves the guilds of
//! one broker partition to the worker that takes the partition over
//! ([`Cache::snapshot_partition`], [`Cache::restore_partition`]). Which
//! guilds belong to a partition is the broker's business, so the caller
//! passes the selection. Each guild keeps its applied event position, which
//! a broker sets to the event's position in the partition's stream: the
//! worker then applies only the events the snapshot does not contain
//! already ([`apply_at`](Cache::apply_at)).

mod format;

use std::sync::Arc;

use rda_model::channel::{ChannelType, StageInstance, Thread};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildRole, GuildSticker, SoundboardSound};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::image_hash::ImageHash;
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;
use rda_model::voice::VoiceState;

use self::format::{Reader, Writer};
use crate::apply::{automod_rule_ids, integration_ids, scheduled_event_ids};
use crate::guild::{CachedChannel, GuildCache, GuildCacheState, GuildStructure, ObfuscatedChannel};
use crate::member::CachedMember;
use crate::{Cache, EventPosition};

/// Why a snapshot was refused. Nothing of it was loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SnapshotError {
    /// Not a snapshot, or one in a format, version or codec this version of
    /// RDA does not read.
    UnknownFormat(String),
    /// The snapshot belongs to another shard or shard count.
    WrongShard {
        /// The shard it was written for.
        shard: u32,
        /// The shard count it was written for.
        total: u32,
    },
    /// The partition snapshot belongs to another partition or partition
    /// count.
    WrongPartition {
        /// The partition it was written for.
        partition: u32,
        /// The partition count it was written for.
        partitions: u32,
    },
    /// The checksum does not match: the snapshot is damaged.
    Checksum,
    /// The snapshot could not be decoded.
    Corrupt(String),
    /// The cache keeps custom member models
    /// ([`CachePolicy::member_model`](crate::CachePolicy::member_model)),
    /// which snapshots do not contain. Restoring would leave the models
    /// empty, and a resumed session never refills them; start a fresh
    /// session instead, whose `GUILD_CREATE`s fill them.
    CustomModels,
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownFormat(what) => {
                write!(f, "the cache snapshot has an unknown format: {what}")
            }
            Self::WrongShard { shard, total } => {
                write!(f, "the cache snapshot belongs to shard {shard} of {total}")
            }
            Self::WrongPartition {
                partition,
                partitions,
            } => write!(
                f,
                "the cache snapshot belongs to partition {partition} of {partitions}"
            ),
            Self::Checksum => f.write_str("the cache snapshot is damaged (checksum mismatch)"),
            Self::Corrupt(what) => write!(f, "the cache snapshot is corrupt: {what}"),
            Self::CustomModels => f.write_str(
                "the cache keeps custom member models, which snapshots do not contain; \
                 start a fresh gateway session instead of restoring the snapshot",
            ),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// One guild of a cut, copied out of the cache.
#[derive(Debug)]
struct GuildCut {
    state: GuildCacheState,
    applied: Option<EventPosition>,
    member_count: Option<u64>,
    structure: Arc<GuildStructure>,
    threads: Vec<Arc<Thread>>,
    joined: Vec<ChannelId>,
    members: Vec<Arc<CachedMember>>,
    voice_states: Vec<Arc<VoiceState>>,
}

/// The cached guilds of one shard at one moment, taken with
/// [`Cache::snapshot`] and turned into bytes with [`encode`](Self::encode).
///
/// It only holds `Arc`s to the cached values, so it is cheap to take and
/// does not block the cache while it is encoded.
#[derive(Debug)]
pub struct CacheSnapshot {
    /// [`format::SCOPE_SHARD`] or [`format::SCOPE_PARTITION`].
    scope: u8,
    /// The shard, or the partition.
    shard: u32,
    /// The shard count, or the partition count.
    total: u32,
    current_user: u64,
    guilds: Vec<GuildCut>,
}

/// What [`Cache::restore`] loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RestoreReport {
    /// Guilds loaded.
    pub guilds: usize,
    /// Members loaded, over all guilds.
    pub members: usize,
    /// The highest event position any loaded guild had applied, if any.
    pub applied: Option<EventPosition>,
}

impl Cache {
    /// Takes a snapshot of the guilds of shard `shard` of `total` (by
    /// Discord's sharding formula), copying `Arc`s only.
    ///
    /// Take it on the shard's processing task, or after it stopped, so no
    /// event is half applied: each guild is then consistent with its
    /// applied event position.
    pub fn snapshot(&self, shard: u32, total: u32) -> CacheSnapshot {
        let total_u64 = u64::from(total.max(1));
        let guilds = self
            .guilds
            .pin()
            .iter()
            // discord: developers/events/gateway.mdx, "Sharding"
            .filter(|(id, _)| (id.get() >> 22) % total_u64 == u64::from(shard))
            .map(|(_, cache)| cut(cache))
            .collect();
        CacheSnapshot {
            scope: format::SCOPE_SHARD,
            shard,
            total,
            current_user: self.current_user_id().map_or(0, UserId::get),
            guilds,
        }
    }

    /// Takes a snapshot of the cached guilds that `include` selects, as
    /// partition `partition` of `partitions` of an event broker, copying
    /// `Arc`s only. Restore it with
    /// [`restore_partition`](Self::restore_partition).
    ///
    /// Unlike [`snapshot`](Self::snapshot), it may be taken while events
    /// are applied: each guild is copied as one consistent unit together
    /// with its applied event position, so whatever is applied after the
    /// copy has a later position and is applied again by the receiver.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    ///
    /// let cache = Cache::new();
    /// // Every guild with an even ID, as partition 0 of 2.
    /// let snapshot = cache.snapshot_partition(0, 2, |guild| guild.get() % 2 == 0);
    /// let restored = Cache::new();
    /// let report = restored.restore_partition(&snapshot.encode(), 0, 2)?;
    /// assert_eq!(report.guilds, 0);
    /// # Ok::<(), rda_cache::snapshot::SnapshotError>(())
    /// ```
    pub fn snapshot_partition(
        &self,
        partition: u32,
        partitions: u32,
        include: impl Fn(GuildId) -> bool,
    ) -> CacheSnapshot {
        let guilds = self
            .guilds
            .pin()
            .iter()
            .filter(|(id, _)| include(**id))
            .map(|(_, cache)| cut(cache))
            .collect();
        CacheSnapshot {
            scope: format::SCOPE_PARTITION,
            shard: partition,
            total: partitions,
            current_user: self.current_user_id().map_or(0, UserId::get),
            guilds,
        }
    }

    /// Loads `bytes`, a snapshot of shard `shard` of `total`, into the
    /// cache: each guild in it replaces the cached one with the same ID,
    /// keeping its applied event position, so events replayed after a
    /// resume that the snapshot already contains are recognized as repeats
    /// ([`apply_at`](Self::apply_at)).
    ///
    /// Call it before the shard's events are applied.
    ///
    /// # Errors
    ///
    /// [`SnapshotError`] when the snapshot is damaged, has an unknown format
    /// or belongs to another shard, and [`SnapshotError::CustomModels`] when
    /// the cache keeps custom models. The cache is unchanged then.
    pub fn restore(
        &self,
        bytes: &[u8],
        shard: u32,
        total: u32,
    ) -> Result<RestoreReport, SnapshotError> {
        self.check_models()?;
        let body = format::open(bytes, format::SCOPE_SHARD, shard, total)?;
        let decoded = decode(&body)?;
        self.shard_total.store(
            u64::from(total.max(1)),
            std::sync::atomic::Ordering::Release,
        );
        Ok(self.load(decoded))
    }

    /// Loads `bytes`, a snapshot of partition `partition` of `partitions`
    /// taken with [`snapshot_partition`](Self::snapshot_partition): each
    /// guild in it replaces the cached one with the same ID, keeping its
    /// applied event position, as [`restore`](Self::restore) does. Guilds
    /// the cache has that the snapshot lacks are left alone; remove them
    /// first with [`remove_guilds`](Self::remove_guilds) if they may be
    /// stale.
    ///
    /// # Errors
    ///
    /// [`SnapshotError`] when the snapshot is damaged, has an unknown format,
    /// is a shard snapshot or belongs to another partition, and
    /// [`SnapshotError::CustomModels`] when the cache keeps custom models.
    /// The cache is unchanged then.
    pub fn restore_partition(
        &self,
        bytes: &[u8],
        partition: u32,
        partitions: u32,
    ) -> Result<RestoreReport, SnapshotError> {
        self.check_models()?;
        let body = format::open(bytes, format::SCOPE_PARTITION, partition, partitions)?;
        let decoded = decode(&body)?;
        Ok(self.load(decoded))
    }

    /// Refuses a restore into a cache with custom models.
    fn check_models(&self) -> Result<(), SnapshotError> {
        if self.policy.member_models.is_empty() {
            Ok(())
        } else {
            Err(SnapshotError::CustomModels)
        }
    }

    /// Removes every cached guild that `remove` selects, with its members,
    /// threads, voice states and cached messages; returns how many were
    /// removed. No events are produced.
    ///
    /// For a worker of an event broker that stops receiving a partition:
    /// the partition's guilds would go stale.
    pub fn remove_guilds(&self, remove: impl Fn(GuildId) -> bool) -> usize {
        let guilds = self.guilds.pin();
        let mut removed = 0;
        for id in guilds.keys() {
            if remove(*id)
                && let Some(cache) = guilds.remove(id)
            {
                self.release_members(cache);
                self.forget_guild_messages(*id);
                removed += 1;
            }
        }
        removed
    }

    /// Puts the decoded guilds into the cache.
    fn load(&self, decoded: Decoded) -> RestoreReport {
        let _added = crate::preflight::AddsChannels(self);
        let mut report = RestoreReport::default();
        if decoded.current_user != 0 {
            self.current_user
                .store(decoded.current_user, std::sync::atomic::Ordering::Release);
        }
        let users: hashbrown::HashMap<UserId, User> = decoded
            .users
            .into_iter()
            .map(|user| (user.id, user))
            .collect();
        for mut guild in decoded.guilds {
            // The cache that took the snapshot may have kept more.
            self.policy.leave_out(&mut guild.structure);
            report.guilds += 1;
            report.members += guild.members.len();
            report.applied = report.applied.max(guild.applied);
            let cache = self.new_guild_entry(guild.structure, guild.state);
            if let Some(applied) = guild.applied {
                cache.set_applied(applied);
            }
            cache.set_member_count(guild.member_count);
            {
                let mut threads = cache.threads.write();
                for thread in guild.threads {
                    threads.threads.insert(thread.id, Arc::new(thread));
                }
                threads.joined.extend(guild.joined);
            }
            {
                let mut members = cache.members.write();
                for (member, user_id) in guild.members {
                    let Some(user) = users.get(&user_id) else {
                        continue;
                    };
                    let entry = crate::user::acquire(&self.users, user);
                    members.insert(user_id, Arc::new(member.with_user(entry)));
                }
            }
            cache.voice_states.write().extend(
                guild
                    .voice_states
                    .into_iter()
                    .map(|state| (state.user_id, Arc::new(state))),
            );
            if let Some(previous) = self.guilds.pin().insert(cache.id(), cache) {
                self.release_members(previous);
            }
        }
        report
    }
}

fn cut(cache: &GuildCache) -> GuildCut {
    let (threads, joined) = {
        let threads = cache.threads.read();
        (
            threads.threads.values().cloned().collect(),
            threads.joined.iter().copied().collect(),
        )
    };
    GuildCut {
        state: cache.state(),
        member_count: cache.member_count(),
        applied: cache.applied(),
        structure: cache.structure(),
        threads,
        joined,
        members: cache.members.read().values().cloned().collect(),
        voice_states: cache.voice_states.read().values().cloned().collect(),
    }
}

impl CacheSnapshot {
    /// How many guilds the snapshot holds.
    pub fn guild_count(&self) -> usize {
        self.guilds.len()
    }

    /// Serializes and compresses the snapshot. Holds no lock; it may take a
    /// while for a large cache, so run it on a blocking thread.
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Writer::default();
        body.u64(self.current_user);
        body.len(self.guilds.len());
        let mut users: hashbrown::HashMap<UserId, Arc<User>> = hashbrown::HashMap::new();
        for guild in &self.guilds {
            encode_guild(&mut body, guild);
            for member in &guild.members {
                users.entry(member.user_id).or_insert_with(|| member.user());
            }
        }
        body.len(users.len());
        for user in users.values() {
            body.json(&**user);
        }
        format::seal(&body.0, self.scope, self.shard, self.total)
    }
}

fn state_code(state: GuildCacheState) -> u8 {
    match state {
        GuildCacheState::Loading => 0,
        GuildCacheState::Ready => 1,
        GuildCacheState::Stale => 2,
        GuildCacheState::Suspect => 3,
        GuildCacheState::Partial => 5,
        _ => 4,
    }
}

fn state_from(code: u8) -> GuildCacheState {
    match code {
        0 => GuildCacheState::Loading,
        1 => GuildCacheState::Ready,
        2 => GuildCacheState::Stale,
        3 => GuildCacheState::Suspect,
        5 => GuildCacheState::Partial,
        _ => GuildCacheState::Unavailable,
    }
}

/// Writes every value of `values` as JSON, after their count.
fn json_list<'a, T: rda_model::json::Serialize + 'a>(
    body: &mut Writer,
    values: impl ExactSizeIterator<Item = &'a Arc<T>>,
) {
    body.len(values.len());
    for value in values {
        body.json(&**value);
    }
}

/// The key before the member count, which ends a guild's JSON. Versions of RDA
/// that do not know the key skip it, so the format stays the same.
const MEMBER_COUNT: &str = ",\"member_count\":";

/// The JSON of `guild` with its member count.
fn with_member_count(guild: &Guild, count: Option<u64>) -> Vec<u8> {
    // A model value always serializes, as in `Writer::json`.
    let mut json = rda_model::json::to_vec(guild).unwrap_or_default();
    if let Some(count) = count
        && json.pop_if(|last| *last == b'}').is_some()
    {
        json.extend_from_slice(format!("{MEMBER_COUNT}{count}}}").as_bytes());
    }
    json
}

/// The JSON that [`with_member_count`] got, and the count.
fn without_member_count(json: &[u8]) -> (std::borrow::Cow<'_, [u8]>, Option<u64>) {
    let split = std::str::from_utf8(json).ok().and_then(|text| {
        let (guild, count) = text.strip_suffix('}')?.rsplit_once(MEMBER_COUNT)?;
        Some((guild, count.parse().ok()?))
    });
    match split {
        Some((guild, count)) => (format!("{guild}}}").into_bytes().into(), Some(count)),
        None => (json.into(), None),
    }
}

fn encode_guild(body: &mut Writer, guild: &GuildCut) {
    let structure = &guild.structure;
    body.u64(structure.id.get());
    body.u8(state_code(guild.state));
    match guild.applied {
        Some(position) => {
            body.u8(1);
            body.u64(position.epoch);
            body.u64(position.seq);
        }
        None => body.u8(0),
    }
    match structure.guild.as_deref() {
        Some(metadata) => {
            body.u8(1);
            body.bytes(&with_member_count(metadata, guild.member_count));
        }
        None => body.u8(0),
    }
    json_list(body, structure.roles.values());
    body.len(structure.channels.len());
    for channel in structure.channels.values() {
        match channel {
            CachedChannel::Visible(channel) => {
                body.u8(0);
                body.json(&**channel);
            }
            CachedChannel::Obfuscated(channel) => {
                body.u8(1);
                body.u64(channel.id.get());
                body.json(&channel.kind);
                body.i64(channel.position);
                body.u64(channel.parent_id.map_or(0, ChannelId::get));
            }
        }
    }
    json_list(body, structure.emojis.values());
    json_list(body, structure.stickers.values());
    json_list(body, structure.stage_instances.values());
    json_list(body, structure.scheduled_events.values());
    json_list(body, structure.soundboard_sounds.values());
    json_list(body, structure.automod_rules.values());
    json_list(body, structure.integrations.values());
    json_list(body, guild.threads.iter());
    body.len(guild.joined.len());
    for id in &guild.joined {
        body.u64(id.get());
    }
    body.len(guild.members.len());
    for member in &guild.members {
        encode_member(body, member);
    }
    json_list(body, guild.voice_states.iter());
}

fn encode_member(body: &mut Writer, member: &CachedMember) {
    body.u64(member.user_id.get());
    match &member.nick {
        Some(nick) => {
            body.u8(1);
            body.bytes(nick.as_bytes());
        }
        None => body.u8(0),
    }
    body.opt_json(member.avatar.as_ref());
    body.len(member.roles.len());
    for role in &member.roles {
        body.u64(role.get());
    }
    body.opt_json(member.joined_at.as_ref());
    body.opt_json(member.premium_since.as_ref());
    body.opt_json(member.communication_disabled_until.as_ref());
    body.u8(u8::from(member.pending));
    body.u8(u8::from(member.deaf));
    body.u8(u8::from(member.mute));
    body.i64(member.flags);
}

/// A decoded guild, not yet in the cache.
struct DecodedGuild {
    state: GuildCacheState,
    applied: Option<EventPosition>,
    member_count: Option<u64>,
    structure: GuildStructure,
    threads: Vec<Thread>,
    joined: Vec<ChannelId>,
    /// Members without their user, and the user's ID.
    members: Vec<(MemberFields, UserId)>,
    voice_states: Vec<VoiceState>,
}

struct Decoded {
    current_user: u64,
    guilds: Vec<DecodedGuild>,
    users: Vec<User>,
}

fn id<T>(raw: u64) -> Result<rda_model::id::Id<T>, SnapshotError> {
    rda_model::id::Id::new(raw).ok_or_else(|| SnapshotError::Corrupt("an ID is zero".into()))
}

fn decode(body: &[u8]) -> Result<Decoded, SnapshotError> {
    let mut reader = Reader::new(body);
    let current_user = reader.u64()?;
    let count = reader.len()?;
    let mut guilds = Vec::with_capacity(format::capacity(count));
    for _ in 0..count {
        guilds.push(decode_guild(&mut reader)?);
    }
    let count = reader.len()?;
    let mut users = Vec::with_capacity(format::capacity(count));
    for _ in 0..count {
        users.push(reader.json::<User>()?);
    }
    if !reader.is_empty() {
        return Err(SnapshotError::Corrupt(
            "unexpected bytes after the end".into(),
        ));
    }
    Ok(Decoded {
        current_user,
        guilds,
        users,
    })
}

/// Reads a counted list of JSON values into a map by `key`.
fn json_map<K: std::hash::Hash + Eq, T: rda_model::json::DeserializeOwned>(
    reader: &mut Reader<'_>,
    key: impl Fn(&T) -> Option<K>,
) -> Result<std::collections::HashMap<K, Arc<T>>, SnapshotError> {
    let count = reader.len()?;
    let mut map = std::collections::HashMap::with_capacity(format::capacity(count));
    for _ in 0..count {
        let value: T = reader.json()?;
        // Only values the cache could key were cached, so all have one.
        if let Some(key) = key(&value) {
            map.insert(key, Arc::new(value));
        }
    }
    Ok(map)
}

fn decode_guild(reader: &mut Reader<'_>) -> Result<DecodedGuild, SnapshotError> {
    let mut structure = GuildStructure::empty(id(reader.u64()?)?);
    let state = state_from(reader.u8()?);
    let applied = match reader.u8()? {
        0 => None,
        _ => Some(EventPosition::new(reader.u64()?, reader.u64()?)),
    };
    let mut member_count = None;
    if reader.u8()? != 0 {
        let (guild, count) = without_member_count(reader.bytes()?);
        member_count = count;
        structure.guild = Some(Arc::new(format::from_json::<Guild>(&guild)?));
    }
    structure.roles = json_map(reader, |role: &GuildRole| Some(role.id))?;
    let count = reader.len()?;
    for _ in 0..count {
        let channel = match reader.u8()? {
            0 => CachedChannel::Visible(Arc::new(reader.json::<GuildChannel>()?)),
            _ => CachedChannel::Obfuscated(ObfuscatedChannel {
                id: id(reader.u64()?)?,
                kind: reader.json::<ChannelType>()?,
                position: reader.i64()?,
                parent_id: ChannelId::new(reader.u64()?),
            }),
        };
        structure.channels.insert(channel.id(), channel);
    }
    structure.emojis = json_map(reader, |emoji: &Emoji| Some(emoji.id))?;
    structure.stickers = json_map(reader, |sticker: &GuildSticker| Some(sticker.id))?;
    structure.stage_instances = json_map(reader, |stage: &StageInstance| Some(stage.id))?;
    structure.scheduled_events =
        json_map(reader, |event| scheduled_event_ids(event).map(|(_, id)| id))?;
    structure.soundboard_sounds = json_map(reader, |sound: &SoundboardSound| Some(sound.sound_id))?;
    structure.automod_rules = json_map(reader, |rule| automod_rule_ids(rule).map(|(_, id)| id))?;
    structure.integrations = json_map(reader, |integration| {
        integration_ids(integration).map(|(_, id)| id)
    })?;
    let count = reader.len()?;
    let threads = (0..count)
        .map(|_| reader.json::<Thread>())
        .collect::<Result<_, _>>()?;
    let count = reader.len()?;
    let joined = (0..count)
        .map(|_| reader.u64().and_then(id))
        .collect::<Result<_, _>>()?;
    let count = reader.len()?;
    let members = (0..count)
        .map(|_| decode_member(reader))
        .collect::<Result<_, _>>()?;
    let count = reader.len()?;
    let voice_states = (0..count)
        .map(|_| reader.json::<VoiceState>())
        .collect::<Result<_, _>>()?;
    Ok(DecodedGuild {
        state,
        applied,
        member_count,
        structure,
        threads,
        joined,
        members,
        voice_states,
    })
}

/// The fields of a [`CachedMember`] apart from its shared user entry.
struct MemberFields {
    nick: Option<Str>,
    avatar: Option<ImageHash>,
    roles: Box<[RoleId]>,
    joined_at: Option<Timestamp>,
    premium_since: Option<Timestamp>,
    communication_disabled_until: Option<Timestamp>,
    pending: bool,
    deaf: bool,
    mute: bool,
    flags: i64,
}

impl MemberFields {
    fn with_user(self, user: Arc<crate::user::UserEntry>) -> CachedMember {
        CachedMember {
            user_id: user.user().id,
            nick: self.nick,
            avatar: self.avatar,
            roles: self.roles,
            joined_at: self.joined_at,
            premium_since: self.premium_since,
            communication_disabled_until: self.communication_disabled_until,
            pending: self.pending,
            deaf: self.deaf,
            mute: self.mute,
            flags: self.flags,
            user,
        }
    }
}

fn decode_member(reader: &mut Reader<'_>) -> Result<(MemberFields, UserId), SnapshotError> {
    let user_id = id(reader.u64()?)?;
    let nick = match reader.u8()? {
        0 => None,
        _ => Some(Str::from(std::str::from_utf8(reader.bytes()?).map_err(
            |_| SnapshotError::Corrupt("a nickname is not UTF-8".into()),
        )?)),
    };
    let avatar = reader.opt_json()?;
    let count = reader.len()?;
    let roles = (0..count)
        .map(|_| reader.u64().and_then(id))
        .collect::<Result<_, _>>()?;
    Ok((
        MemberFields {
            nick,
            avatar,
            roles,
            joined_at: reader.opt_json()?,
            premium_since: reader.opt_json()?,
            communication_disabled_until: reader.opt_json()?,
            pending: reader.bool()?,
            deaf: reader.bool()?,
            mute: reader.bool()?,
            flags: reader.i64()?,
        },
        user_id,
    ))
}

#[cfg(test)]
mod tests;
