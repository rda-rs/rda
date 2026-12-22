//! Gateway commands a bot sends: its presence (opcode 3, also part of
//! IDENTIFY), its voice state (opcode 4) and requests for guild members
//! (opcode 8), soundboard sounds (opcode 31) and channel information
//! (opcode 43).
//!
//! The types here only describe and serialize a command and check it
//! against Discord's rules; sending goes through a shard's
//! [`ShardHandle`](super::control::ShardHandle), which counts it against
//! the connection's outgoing limit.

use std::fmt;

use bytes::Bytes;
use rda_model::gateway::{ActivityType, Intents, PresenceStatus};
use rda_model::id::{ChannelId, GuildId, UserId};
use serde_json::{Map, Value, json};

use super::outbound::{GatewayCommandError, check_size};

/// The name Discord expects on a custom status activity.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Activity Types": type 4 shows `{emoji} {state}`; the name is not shown.
const CUSTOM_STATUS_NAME: &str = "Custom Status";

/// The most user IDs one member request may name.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Request Guild Members": `user_ids` returns at most 100 members.
pub const MAX_REQUEST_USERS: usize = 100;

/// The highest `limit` a member request with a non-empty query may have.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Request Guild Members": a prefix query returns at most 100 members.
pub const MAX_QUERY_LIMIT: u32 = 100;

/// The longest nonce Discord echoes back, in bytes.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Request Guild Members": a nonce of more than 32 bytes is ignored.
pub const MAX_NONCE_LEN: usize = 32;

/// One activity shown in the bot's presence, such as "Playing chess".
///
/// Bots may only set an activity's type, name, state and stream URL; the
/// constructors cover each type Discord lets a bot use.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Activity Structure": bot users are only able to set name, state, type
// and url.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotActivity {
    kind: ActivityType,
    name: String,
    state: Option<String>,
    url: Option<String>,
}

impl BotActivity {
    fn new(kind: ActivityType, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
            state: None,
            url: None,
        }
    }

    /// Shown as "Playing `name`".
    pub fn playing(name: impl Into<String>) -> Self {
        Self::new(ActivityType::Playing, name)
    }

    /// Shown as "Streaming `name`", linking to `url`. Discord only accepts
    /// Twitch and YouTube URLs (`https://twitch.tv/...`,
    /// `https://youtube.com/...`); with any other URL the activity shows
    /// as playing.
    pub fn streaming(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            url: Some(url.into()),
            ..Self::new(ActivityType::Streaming, name)
        }
    }

    /// Shown as "Listening to `name`".
    pub fn listening(name: impl Into<String>) -> Self {
        Self::new(ActivityType::Listening, name)
    }

    /// Shown as "Watching `name`".
    pub fn watching(name: impl Into<String>) -> Self {
        Self::new(ActivityType::Watching, name)
    }

    /// Shown as "Competing in `name`".
    pub fn competing(name: impl Into<String>) -> Self {
        Self::new(ActivityType::Competing, name)
    }

    /// A custom status: `text` is shown on its own, without a verb.
    pub fn custom(text: impl Into<String>) -> Self {
        Self {
            state: Some(text.into()),
            ..Self::new(ActivityType::Custom, CUSTOM_STATUS_NAME)
        }
    }

    /// Sets the activity's state, a second line of text (for a custom
    /// status, the text itself).
    #[must_use]
    pub fn state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }

    /// The activity's type.
    pub fn kind(&self) -> ActivityType {
        self.kind
    }

    /// The activity's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn to_json(&self) -> Value {
        let mut activity = Map::new();
        activity.insert("name".to_owned(), Value::from(self.name.as_str()));
        activity.insert("type".to_owned(), Value::from(self.kind.value()));
        if let Some(state) = &self.state {
            activity.insert("state".to_owned(), Value::from(state.as_str()));
        }
        if let Some(url) = &self.url {
            activity.insert("url".to_owned(), Value::from(url.as_str()));
        }
        Value::Object(activity)
    }
}

/// The presence a bot shows: its status and activities.
///
/// Give one to the client builder to set the presence every shard
/// identifies with, or send one to running shards to change it.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::command::{BotActivity, BotPresence};
/// use rda_model::gateway::PresenceStatus;
///
/// let presence = BotPresence::new(PresenceStatus::Idle)
///     .activity(BotActivity::watching("the logs"));
/// assert_eq!(presence.activities().len(), 1);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotPresence {
    status: PresenceStatus,
    activities: Vec<BotActivity>,
    afk: bool,
    since: Option<u64>,
}

impl BotPresence {
    /// A presence with `status` and no activities.
    pub fn new(status: PresenceStatus) -> Self {
        Self {
            status,
            activities: Vec::new(),
            afk: false,
            since: None,
        }
    }

    /// Online (the green dot), with no activities.
    pub fn online() -> Self {
        Self::new(PresenceStatus::Online)
    }

    /// Idle (away; the yellow moon), with no activities.
    ///
    /// This only changes the dot users see; to tell Discord since when
    /// the bot is idle, add [`since`](Self::since).
    pub fn idle() -> Self {
        Self::new(PresenceStatus::Idle)
    }

    /// Do not disturb (the red dot), with no activities.
    pub fn dnd() -> Self {
        Self::new(PresenceStatus::Dnd)
    }

    /// Invisible: the bot is shown as offline while it stays connected and
    /// keeps working.
    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Status Types": invisible is shown as offline.
    pub fn invisible() -> Self {
        Self::new(PresenceStatus::Invisible)
    }

    /// Adds an activity. Discord shows the first one in the member list.
    ///
    /// The shortcuts [`playing`](Self::playing),
    /// [`watching`](Self::watching), [`listening`](Self::listening),
    /// [`competing`](Self::competing), [`streaming`](Self::streaming)
    /// and [`custom_status`](Self::custom_status) add the matching
    /// [`BotActivity`].
    #[must_use]
    pub fn activity(mut self, activity: BotActivity) -> Self {
        self.activities.push(activity);
        self
    }

    /// Adds the activity "Playing `name`"; see [`BotActivity::playing`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_gateway::shard::command::{BotActivity, BotPresence};
    ///
    /// let presence = BotPresence::online().playing("chess");
    /// assert_eq!(presence.activities(), [BotActivity::playing("chess")]);
    /// ```
    #[must_use]
    pub fn playing(self, name: impl Into<String>) -> Self {
        self.activity(BotActivity::playing(name))
    }

    /// Adds the activity "Watching `name`"; see [`BotActivity::watching`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_gateway::shard::command::BotPresence;
    ///
    /// let presence = BotPresence::dnd().watching("the logs");
    /// assert_eq!(presence.activities()[0].name(), "the logs");
    /// ```
    #[must_use]
    pub fn watching(self, name: impl Into<String>) -> Self {
        self.activity(BotActivity::watching(name))
    }

    /// Adds the activity "Listening to `name`"; see
    /// [`BotActivity::listening`].
    #[must_use]
    pub fn listening(self, name: impl Into<String>) -> Self {
        self.activity(BotActivity::listening(name))
    }

    /// Adds the activity "Competing in `name`"; see
    /// [`BotActivity::competing`].
    #[must_use]
    pub fn competing(self, name: impl Into<String>) -> Self {
        self.activity(BotActivity::competing(name))
    }

    /// Adds the activity "Streaming `name`" linking to `url`; see
    /// [`BotActivity::streaming`] for the URLs Discord accepts.
    #[must_use]
    pub fn streaming(self, name: impl Into<String>, url: impl Into<String>) -> Self {
        self.activity(BotActivity::streaming(name, url))
    }

    /// Adds a custom status: `text` shown on its own, without a verb; see
    /// [`BotActivity::custom`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_gateway::shard::command::BotPresence;
    ///
    /// let presence = BotPresence::idle().custom_status("Back in five minutes");
    /// assert_eq!(presence.activities().len(), 1);
    /// ```
    #[must_use]
    pub fn custom_status(self, text: impl Into<String>) -> Self {
        self.activity(BotActivity::custom(text))
    }

    /// Marks the bot as away from keyboard. Default `false`.
    #[must_use]
    pub fn afk(mut self, afk: bool) -> Self {
        self.afk = afk;
        self
    }

    /// When the bot went idle, in Unix milliseconds. Default: not idle.
    #[must_use]
    pub fn since(mut self, unix_millis: u64) -> Self {
        self.since = Some(unix_millis);
        self
    }

    /// The status.
    pub fn status(&self) -> &PresenceStatus {
        &self.status
    }

    /// The activities, in order.
    pub fn activities(&self) -> &[BotActivity] {
        &self.activities
    }

    /// The presence as the `d` of opcode 3, which is also the `presence`
    /// field of IDENTIFY.
    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Gateway Presence Update Structure": since, activities, status, afk.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "since": self.since,
            "activities": self.activities.iter().map(BotActivity::to_json).collect::<Vec<_>>(),
            "status": self.status.value(),
            "afk": self.afk,
        })
    }

    /// The serialized opcode 3 command.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] when it is larger than Discord
    /// accepts (for example many long activity names).
    pub fn payload(&self) -> Result<Bytes, GatewayCommandError> {
        // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
        // "Gateway Opcodes": 3 is Presence Update.
        encode(3, self.to_json())
    }

    /// Reads a presence back from its serialized opcode 3 command, as
    /// [`payload`](Self::payload) writes it: for a process that receives
    /// the command from elsewhere, such as a gateway process sending a
    /// worker's presence. `None` when `payload` is not a presence update.
    ///
    /// Activity fields a bot cannot set are ignored, as Discord ignores
    /// them.
    pub fn from_payload(payload: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(payload).ok()?;
        if value.get("op")?.as_u64()? != 3 {
            return None;
        }
        let data = value.get("d")?;
        let mut presence = Self::new(PresenceStatus::from_value(data.get("status")?.as_str()?));
        presence.afk = data.get("afk").and_then(Value::as_bool).unwrap_or(false);
        presence.since = data.get("since").and_then(Value::as_u64);
        let text = |activity: &Value, field: &str| {
            activity
                .get(field)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        for activity in data.get("activities")?.as_array()? {
            presence.activities.push(BotActivity {
                kind: ActivityType::from_value(activity.get("type")?.as_i64()?),
                name: text(activity, "name")?,
                state: text(activity, "state"),
                url: text(activity, "url"),
            });
        }
        Some(presence)
    }
}

impl Default for BotPresence {
    fn default() -> Self {
        Self::online()
    }
}

/// Which members a [`MemberRequest`] asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Filter {
    /// Members whose username starts with `query` (all for `""`), at most
    /// `limit` (`0`: no limit).
    Query { query: String, limit: u32 },
    /// The members with these user IDs.
    Users(Vec<UserId>),
}

/// A request for a guild's members over the gateway (opcode 8). Discord
/// answers with `GUILD_MEMBERS_CHUNK` events of up to 1,000 members each.
///
/// Make one with [`all`](Self::all), [`query`](Self::query) or
/// [`users`](Self::users), and check it with [`validate`](Self::validate)
/// before sending.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::command::MemberRequest;
/// use rda_model::gateway::Intents;
/// use rda_model::id::GuildId;
///
/// let guild = GuildId::new(1).unwrap();
/// let request = MemberRequest::query(guild, "ann", 10).nonce("lookup-1");
/// assert!(request.validate(Intents::GUILDS).is_ok());
/// assert!(MemberRequest::all(guild).validate(Intents::GUILDS).is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberRequest {
    guild_id: GuildId,
    filter: Filter,
    presences: bool,
    nonce: Option<String>,
}

impl MemberRequest {
    /// Every member of the guild. Needs the GUILD_MEMBERS intent, and
    /// Discord allows it once per guild every 30 seconds.
    pub fn all(guild_id: GuildId) -> Self {
        Self::query(guild_id, "", 0)
    }

    /// Members whose username starts with `prefix`, at most `limit` of
    /// them (1 to 100). An empty prefix asks for every member, like
    /// [`all`](Self::all), and `limit` may then be 0 for no limit.
    pub fn query(guild_id: GuildId, prefix: impl Into<String>, limit: u32) -> Self {
        Self {
            guild_id,
            filter: Filter::Query {
                query: prefix.into(),
                limit,
            },
            presences: false,
            nonce: None,
        }
    }

    /// The members with these user IDs (1 to 100). IDs that are not
    /// members come back in the chunks' `not_found`.
    pub fn users(guild_id: GuildId, users: impl IntoIterator<Item = UserId>) -> Self {
        Self {
            guild_id,
            filter: Filter::Users(users.into_iter().collect()),
            presences: false,
            nonce: None,
        }
    }

    /// Also sends the members' presences. Needs the GUILD_PRESENCES
    /// intent. Default `false`.
    #[must_use]
    pub fn presences(mut self, presences: bool) -> Self {
        self.presences = presences;
        self
    }

    /// Tags the request; Discord copies `nonce` into every chunk of the
    /// answer, which tells answers to different requests apart. At most 32
    /// bytes.
    #[must_use]
    pub fn nonce(mut self, nonce: impl Into<String>) -> Self {
        self.nonce = Some(nonce.into());
        self
    }

    /// The guild asked about.
    pub fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    /// The nonce, if one was set.
    pub fn nonce_value(&self) -> Option<&str> {
        self.nonce.as_deref()
    }

    /// Whether presences are asked for.
    pub fn wants_presences(&self) -> bool {
        self.presences
    }

    /// Whether this asks for the whole member list (an empty query without
    /// a limit), which Discord rate limits per guild.
    pub fn is_full_list(&self) -> bool {
        matches!(&self.filter, Filter::Query { query, limit: 0 } if query.is_empty())
    }

    /// Checks the request against Discord's rules for a bot with
    /// `intents`.
    ///
    /// # Errors
    ///
    /// The [`MemberRequestError`] for the first rule it breaks.
    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Request Guild Members": the intent requirements and limits.
    pub fn validate(&self, intents: Intents) -> Result<(), MemberRequestError> {
        match &self.filter {
            Filter::Users(users) if users.is_empty() => return Err(MemberRequestError::NoUsers),
            Filter::Users(users) if users.len() > MAX_REQUEST_USERS => {
                return Err(MemberRequestError::TooManyUsers { count: users.len() });
            }
            Filter::Users(_) => {}
            Filter::Query { query, .. } if query.is_empty() => {
                if !intents.contains(Intents::GUILD_MEMBERS) {
                    return Err(MemberRequestError::MissingMembersIntent);
                }
            }
            Filter::Query { limit, .. } => {
                if *limit == 0 || *limit > MAX_QUERY_LIMIT {
                    return Err(MemberRequestError::QueryLimit { limit: *limit });
                }
            }
        }
        if self.presences && !intents.contains(Intents::GUILD_PRESENCES) {
            return Err(MemberRequestError::MissingPresencesIntent);
        }
        if let Some(nonce) = &self.nonce
            && nonce.len() > MAX_NONCE_LEN
        {
            return Err(MemberRequestError::NonceTooLong { len: nonce.len() });
        }
        Ok(())
    }

    /// The serialized opcode 8 command. It is not
    /// [validated](Self::validate).
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] when it is larger than Discord
    /// accepts.
    pub fn payload(&self) -> Result<Bytes, GatewayCommandError> {
        let mut d = Map::new();
        d.insert(
            "guild_id".to_owned(),
            Value::from(self.guild_id.to_string()),
        );
        match &self.filter {
            Filter::Query { query, limit } => {
                d.insert("query".to_owned(), Value::from(query.as_str()));
                d.insert("limit".to_owned(), Value::from(*limit));
            }
            Filter::Users(users) => {
                let ids = users.iter().map(|id| Value::from(id.to_string())).collect();
                d.insert("user_ids".to_owned(), Value::Array(ids));
            }
        }
        if self.presences {
            d.insert("presences".to_owned(), Value::Bool(true));
        }
        if let Some(nonce) = &self.nonce {
            d.insert("nonce".to_owned(), Value::from(nonce.as_str()));
        }
        // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
        // "Gateway Opcodes": 8 is Request Guild Members.
        encode(8, Value::Object(d))
    }
}

/// A [`MemberRequest`] breaks one of Discord's rules; it was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MemberRequestError {
    /// [`MemberRequest::users`] was given no user IDs.
    NoUsers,
    /// More than [`MAX_REQUEST_USERS`] user IDs.
    TooManyUsers {
        /// How many were given.
        count: usize,
    },
    /// A non-empty query needs a limit from 1 to [`MAX_QUERY_LIMIT`].
    QueryLimit {
        /// The limit given.
        limit: u32,
    },
    /// Asking for every member (an empty query) needs the GUILD_MEMBERS
    /// intent.
    MissingMembersIntent,
    /// Asking for presences needs the GUILD_PRESENCES intent.
    MissingPresencesIntent,
    /// The nonce is longer than [`MAX_NONCE_LEN`] bytes.
    NonceTooLong {
        /// Its length in bytes.
        len: usize,
    },
}

impl fmt::Display for MemberRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUsers => f.write_str("the member request names no users; give at least one user ID"),
            Self::TooManyUsers { count } => write!(
                f,
                "the member request names {count} users, more than Discord's limit of {MAX_REQUEST_USERS}; split it into several requests"
            ),
            Self::QueryLimit { limit } => write!(
                f,
                "a member query needs a limit from 1 to {MAX_QUERY_LIMIT}, not {limit}; use an empty query to ask for every member"
            ),
            Self::MissingMembersIntent => f.write_str(
                "asking for every member of a guild needs the GUILD_MEMBERS intent; enable it in the Developer Portal and request it",
            ),
            Self::MissingPresencesIntent => f.write_str(
                "asking for presences needs the GUILD_PRESENCES intent; enable it in the Developer Portal and request it",
            ),
            Self::NonceTooLong { len } => write!(
                f,
                "the member request nonce is {len} bytes, more than Discord's limit of {MAX_NONCE_LEN}; Discord would ignore it"
            ),
        }
    }
}

impl std::error::Error for MemberRequestError {}

/// Serializes `{"op": op, "d": d}` and checks its size.
/// The bot's voice state in a guild (opcode 4, Update Voice State): joins,
/// moves to or leaves a voice channel.
///
/// Discord answers a join or move with a `VOICE_STATE_UPDATE` for the bot
/// and a `VOICE_SERVER_UPDATE`, which a voice backend needs to connect.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::command::VoiceStateRequest;
/// use rda_model::id::{ChannelId, GuildId};
///
/// let guild = GuildId::new(1).unwrap();
/// let join = VoiceStateRequest::join(guild, ChannelId::new(2).unwrap()).self_deaf(true);
/// assert!(join.payload().is_ok());
/// assert_eq!(VoiceStateRequest::leave(guild).channel_id(), None);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceStateRequest {
    guild_id: GuildId,
    channel_id: Option<ChannelId>,
    self_mute: bool,
    self_deaf: bool,
}

impl VoiceStateRequest {
    /// Joins `channel` of `guild`, or moves there when the bot is already
    /// in another channel of the guild. Not muted or deafened.
    pub fn join(guild_id: GuildId, channel_id: ChannelId) -> Self {
        Self {
            guild_id,
            channel_id: Some(channel_id),
            self_mute: false,
            self_deaf: false,
        }
    }

    /// Leaves voice in `guild`.
    pub fn leave(guild_id: GuildId) -> Self {
        Self {
            guild_id,
            channel_id: None,
            self_mute: false,
            self_deaf: false,
        }
    }

    /// Shows the bot as muted (it should then send no audio).
    #[must_use]
    pub fn self_mute(mut self, muted: bool) -> Self {
        self.self_mute = muted;
        self
    }

    /// Shows the bot as deafened. Music bots usually set this: it tells
    /// users the bot does not listen, and does not change what it sends.
    #[must_use]
    pub fn self_deaf(mut self, deafened: bool) -> Self {
        self.self_deaf = deafened;
        self
    }

    /// The guild.
    pub fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    /// The channel to join, or `None` to leave.
    pub fn channel_id(&self) -> Option<ChannelId> {
        self.channel_id
    }

    /// Reads a voice state back from its serialized opcode 4 command, as
    /// [`payload`](Self::payload) writes it: for a process that receives
    /// the command from elsewhere, such as a gateway process sending a
    /// worker's voice state. `None` when `payload` is not one.
    pub fn from_payload(payload: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(payload).ok()?;
        if value.get("op")?.as_u64()? != 4 {
            return None;
        }
        let data = value.get("d")?;
        let flag = |name: &str| data.get(name).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            guild_id: data.get("guild_id")?.as_str()?.parse().ok()?,
            channel_id: match data.get("channel_id")? {
                Value::Null => None,
                id => Some(id.as_str()?.parse().ok()?),
            },
            self_mute: flag("self_mute"),
            self_deaf: flag("self_deaf"),
        })
    }

    /// The serialized opcode 4 command.
    ///
    /// # Errors
    ///
    /// Never in practice: the command is far below Discord's size limit.
    /// The `Result` keeps it in line with the other commands.
    pub fn payload(&self) -> Result<Bytes, GatewayCommandError> {
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Update Voice State": guild_id, channel_id (null to disconnect),
        // self_mute, self_deaf; developers/topics/opcodes-and-status-codes.mdx:
        // opcode 4 is Voice State Update.
        encode(
            4,
            json!({
                "guild_id": self.guild_id.to_string(),
                "channel_id": self.channel_id.map(|id| id.to_string()),
                "self_mute": self.self_mute,
                "self_deaf": self.self_deaf,
            }),
        )
    }
}

/// Asks for the voice status and call start of a guild's channels (opcode
/// 43, Request Channel Info), which no other request or event of the start
/// contains. Discord answers with one `CHANNEL_INFO` event for the guild.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::command::ChannelInfoRequest;
/// use rda_model::id::GuildId;
///
/// let request = ChannelInfoRequest::new(GuildId::new(41).unwrap());
/// assert!(request.payload().is_ok());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelInfoRequest {
    guild_id: GuildId,
}

impl ChannelInfoRequest {
    /// Asks for everything Discord offers about the channels of `guild`:
    /// the voice status and when the current call started.
    pub fn new(guild_id: GuildId) -> Self {
        Self { guild_id }
    }

    /// The guild asked about.
    pub fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    /// The serialized opcode 43 command.
    ///
    /// # Errors
    ///
    /// Never in practice: the command is far below Discord's size limit.
    pub fn payload(&self) -> Result<Bytes, GatewayCommandError> {
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Request Channel Info": the fields are `status` and
        // `voice_start_time`; developers/topics/opcodes-and-status-codes.mdx:
        // opcode 43.
        encode(
            43,
            json!({
                "guild_id": self.guild_id.to_string(),
                "fields": ["status", "voice_start_time"],
            }),
        )
    }
}

/// Asks for the soundboard sounds of guilds (opcode 31, Request Soundboard
/// Sounds). Discord answers with one `SOUNDBOARD_SOUNDS` event per guild.
///
/// Cheaper than REST for many guilds: one command covers them all. For one
/// guild, listing its sounds over REST gives the answer directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundboardSoundsRequest {
    guild_ids: Vec<GuildId>,
}

impl SoundboardSoundsRequest {
    /// Asks for the sounds of `guilds`, which must all belong to the shard
    /// the request is sent on. The size limit of a gateway command allows
    /// about 180 of them.
    pub fn new(guilds: impl IntoIterator<Item = GuildId>) -> Self {
        Self {
            guild_ids: guilds.into_iter().collect(),
        }
    }

    /// The guilds asked about.
    pub fn guild_ids(&self) -> &[GuildId] {
        &self.guild_ids
    }

    /// The serialized opcode 31 command.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for too many guilds: split
    /// them over several requests.
    pub fn payload(&self) -> Result<Bytes, GatewayCommandError> {
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Request Soundboard Sounds"; opcode 31.
        let ids: Vec<String> = self.guild_ids.iter().map(ToString::to_string).collect();
        encode(31, json!({ "guild_ids": ids }))
    }
}

fn encode(op: u8, d: Value) -> Result<Bytes, GatewayCommandError> {
    let payload = json!({ "op": op, "d": d }).to_string();
    check_size(payload.as_bytes())?;
    Ok(Bytes::from(payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shard::outbound::MAX_PAYLOAD;

    fn guild() -> GuildId {
        GuildId::new(41).unwrap()
    }

    #[test]
    fn voice_states_join_and_leave() {
        let join = VoiceStateRequest::join(guild(), ChannelId::new(9).unwrap())
            .self_deaf(true)
            .self_mute(false);
        assert_eq!(
            text(&join.payload().unwrap()),
            json!({"op": 4, "d": {"guild_id": "41", "channel_id": "9", "self_mute": false, "self_deaf": true}})
        );
        let leave = VoiceStateRequest::leave(guild());
        assert_eq!(
            text(&leave.payload().unwrap())["d"]["channel_id"],
            Value::Null
        );
        assert_eq!(leave.guild_id(), guild());
        for state in [join, leave] {
            let payload = state.payload().unwrap();
            assert_eq!(VoiceStateRequest::from_payload(&payload), Some(state));
        }
        let presence = BotPresence::online().payload().unwrap();
        assert_eq!(VoiceStateRequest::from_payload(&presence), None);
    }

    #[test]
    fn channel_info_and_soundboard_requests_have_discords_shape() {
        assert_eq!(
            text(&ChannelInfoRequest::new(guild()).payload().unwrap()),
            json!({"op": 43, "d": {"guild_id": "41", "fields": ["status", "voice_start_time"]}})
        );
        let sounds = SoundboardSoundsRequest::new([guild(), GuildId::new(42).unwrap()]);
        assert_eq!(
            text(&sounds.payload().unwrap()),
            json!({"op": 31, "d": {"guild_ids": ["41", "42"]}})
        );
        let id = GuildId::new(u64::MAX - 1).unwrap();
        let fits = SoundboardSoundsRequest::new(std::iter::repeat_n(id, 175));
        assert!(fits.payload().is_ok());
        let many = SoundboardSoundsRequest::new(std::iter::repeat_n(id, 200));
        assert!(matches!(
            many.payload(),
            Err(GatewayCommandError::PayloadTooLarge { .. })
        ));
    }

    fn text(bytes: &Bytes) -> Value {
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn presences_serialize_as_opcode_3() {
        let presence = BotPresence::new(PresenceStatus::Dnd)
            .activity(BotActivity::playing("chess"))
            .activity(BotActivity::streaming(
                "a match",
                "https://twitch.tv/example",
            ))
            .activity(BotActivity::custom("Über alles erhaben"))
            .afk(true)
            .since(91_879_201);
        assert_eq!(
            text(&presence.payload().unwrap()),
            json!({"op": 3, "d": {
                "since": 91_879_201,
                "activities": [
                    {"name": "chess", "type": 0},
                    {"name": "a match", "type": 1, "url": "https://twitch.tv/example"},
                    {"name": "Custom Status", "type": 4, "state": "Über alles erhaben"},
                ],
                "status": "dnd",
                "afk": true,
            }})
        );
        assert_eq!(
            BotPresence::default().to_json(),
            json!({"since": null, "activities": [], "status": "online", "afk": false})
        );
        let huge = BotPresence::online().activity(BotActivity::playing("x".repeat(MAX_PAYLOAD)));
        assert!(matches!(
            huge.payload(),
            Err(GatewayCommandError::PayloadTooLarge { .. })
        ));
    }

    #[test]
    fn member_requests_serialize_as_opcode_8() {
        let all = MemberRequest::all(guild()).presences(true).nonce("n1");
        assert!(all.is_full_list());
        assert_eq!(
            text(&all.payload().unwrap()),
            json!({"op": 8, "d": {"guild_id": "41", "query": "", "limit": 0, "presences": true, "nonce": "n1"}})
        );
        let users = MemberRequest::users(guild(), [UserId::new(7).unwrap()]);
        assert!(!users.is_full_list());
        assert_eq!(
            text(&users.payload().unwrap()),
            json!({"op": 8, "d": {"guild_id": "41", "user_ids": ["7"]}})
        );
        assert!(!MemberRequest::query(guild(), "", 5).is_full_list());
    }

    #[test]
    fn member_requests_follow_discords_rules() {
        let members = Intents::GUILDS | Intents::GUILD_MEMBERS;
        assert_eq!(
            MemberRequest::all(guild()).validate(Intents::GUILDS),
            Err(MemberRequestError::MissingMembersIntent)
        );
        assert_eq!(MemberRequest::all(guild()).validate(members), Ok(()));
        assert_eq!(
            MemberRequest::query(guild(), "ann", 0).validate(members),
            Err(MemberRequestError::QueryLimit { limit: 0 })
        );
        assert_eq!(
            MemberRequest::query(guild(), "ann", 101).validate(members),
            Err(MemberRequestError::QueryLimit { limit: 101 })
        );
        assert_eq!(
            MemberRequest::query(guild(), "ann", 100).validate(Intents::GUILDS),
            Ok(())
        );
        assert_eq!(
            MemberRequest::users(guild(), []).validate(members),
            Err(MemberRequestError::NoUsers)
        );
        let many = (1..=101).map(|id| UserId::new(id).unwrap());
        assert_eq!(
            MemberRequest::users(guild(), many).validate(members),
            Err(MemberRequestError::TooManyUsers { count: 101 })
        );
        assert_eq!(
            MemberRequest::query(guild(), "a", 1)
                .presences(true)
                .validate(members),
            Err(MemberRequestError::MissingPresencesIntent)
        );
        assert_eq!(
            MemberRequest::query(guild(), "a", 1)
                .nonce("x".repeat(33))
                .validate(members),
            Err(MemberRequestError::NonceTooLong { len: 33 })
        );
        assert!(
            MemberRequest::query(guild(), "a", 1)
                .nonce("x".repeat(32))
                .validate(members)
                .is_ok()
        );
    }
}
