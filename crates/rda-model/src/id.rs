//! Snowflake IDs.
//!
//! Every Discord resource is identified by a snowflake: a 64-bit number whose top
//! 42 bits are the creation time in milliseconds since the Discord epoch (the first
//! second of 2015). RDA wraps them in [`Id<Marker>`](Id), where the marker type
//! says what kind of resource the ID belongs to. A [`UserId`] and a [`GuildId`] are
//! therefore different types, and passing one where the other is expected is a
//! compile error.
//!
//! IDs compare and sort by value, which is chronological order of creation.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::{NonZeroU32, NonZeroU64};
use std::str::FromStr;

use rda_base::time::Wall;

use crate::timestamp::Timestamp;

/// The Discord epoch, 2015-01-01T00:00:00Z, in Unix milliseconds.
// discord: developers/reference.mdx, "Snowflake ID Format Structure"
pub const DISCORD_EPOCH_MILLIS: i64 = 1_420_070_400_000;

/// The number of low bits of a snowflake that are not part of the timestamp.
// discord: developers/reference.mdx, "Snowflake ID Format Structure" (bits 21..0)
const TIMESTAMP_SHIFT: u32 = 22;

/// The mask of the low bits below the timestamp: worker ID, process ID and
/// increment together.
const NON_TIMESTAMP_MASK: u64 = (1 << TIMESTAMP_SHIFT) - 1;

/// A Discord snowflake ID for a resource of kind `Marker`.
///
/// The marker is a zero-sized type from [`marker`] that only exists at compile
/// time; `Id<UserMarker>` and `Id<GuildMarker>` have the same layout (a
/// [`NonZeroU64`], so `Option<Id<_>>` is also 8 bytes) but are different types.
/// Use the aliases such as [`UserId`] and [`ChannelId`] in your code.
///
/// # Serialization
///
/// Discord sends IDs as strings, so `Id` serializes as a decimal string. It
/// deserializes from a string or from a JSON number, because Discord echoes IDs
/// back as numbers in a few cases. Zero is rejected; fields where Discord sends
/// `"0"` to mean "none" are modelled as `Option<Id<_>>` with a dedicated adapter.
///
/// Reading either form needs a format that says what comes next, as JSON,
/// MessagePack and CBOR do. Formats that do not, such as postcard and bincode,
/// write an ID but cannot read it; in types you save with one of them, use
/// [`as_u64`] for the field.
///
/// # Examples
///
/// ```
/// use rda_model::id::UserId;
///
/// let id: UserId = "80351110224678912".parse().unwrap();
/// assert_eq!(id.get(), 80351110224678912);
/// assert_eq!(id.to_string(), "80351110224678912");
/// // The creation time is encoded in the ID.
/// assert_eq!(id.created_at().as_unix_millis(), 1_439_227_597_529);
/// ```
#[repr(transparent)]
pub struct Id<Marker> {
    value: NonZeroU64,
    // `fn(Marker) -> Marker` keeps `Id` `Send + Sync + Copy` and invariant over the
    // marker, whatever the marker type is.
    marker: PhantomData<fn(Marker) -> Marker>,
}

impl<Marker> Id<Marker> {
    /// Creates an ID from its numeric value, or `None` if `value` is zero.
    pub const fn new(value: u64) -> Option<Self> {
        match NonZeroU64::new(value) {
            Some(value) => Some(Self::from_nonzero(value)),
            None => None,
        }
    }

    /// Creates an ID from a non-zero value.
    pub const fn from_nonzero(value: NonZeroU64) -> Self {
        Self {
            value,
            marker: PhantomData,
        }
    }

    /// The numeric value.
    pub const fn get(self) -> u64 {
        self.value.get()
    }

    /// The numeric value as a [`NonZeroU64`].
    pub const fn into_nonzero(self) -> NonZeroU64 {
        self.value
    }

    /// The ID as an `i64` with the same 64 bits, for a database: SQL has no
    /// unsigned 64-bit type, so IDs are stored as `BIGINT`. Read it back with
    /// [`from_i64`](Self::from_i64).
    ///
    /// Every ID Discord gives out before the year 2084 is a positive `i64`,
    /// so the database sorts IDs as Rust does. Larger values become negative
    /// and still read back as the same ID.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::id::UserId;
    ///
    /// let user = UserId::new(80351110224678912).unwrap();
    /// assert_eq!(user.to_i64(), 80351110224678912);
    /// assert_eq!(UserId::from_i64(user.to_i64()), Some(user));
    /// ```
    pub const fn to_i64(self) -> i64 {
        self.get().cast_signed()
    }

    /// The ID whose 64 bits are `value`, as [`to_i64`](Self::to_i64) wrote
    /// them; `None` for zero, which is no ID.
    ///
    /// `TryFrom<i64>` does the same with an error instead of `None`, for use
    /// with `?`.
    pub const fn from_i64(value: i64) -> Option<Self> {
        Self::new(value.cast_unsigned())
    }

    /// Reinterprets the ID as another kind of ID with the same value.
    ///
    /// Some Discord resources share IDs: a guild's `@everyone` role has the
    /// guild's ID, and a thread started from a message has the message's ID. Use
    /// this for such cases; for anything else a cast is a bug.
    pub const fn cast<Other>(self) -> Id<Other> {
        Id::from_nonzero(self.value)
    }

    /// When the resource was created, from the timestamp bits of the ID: the
    /// [`Timestamp`] to show in a message or to compare with a context's
    /// `now()`, such as for the age of an account.
    ///
    /// The time comes from Discord's clock, so it may differ slightly from the
    /// local clock. [`created_at`](Self::created_at) gives the same moment as
    /// a [`Wall`] time.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::id::UserId;
    ///
    /// let user = UserId::new(80351110224678912).unwrap();
    /// assert_eq!(user.created().to_string(), "2015-08-10T17:26:37.529+00:00");
    /// assert_eq!(user.created().relative().to_string(), "<t:1439227597:R>");
    /// ```
    pub const fn created(self) -> Timestamp {
        match Timestamp::from_wall(self.created_at()) {
            Some(created) => created,
            // Not reached: the 42 bits end in the year 2154.
            None => Timestamp::MAX,
        }
    }

    /// The time the resource was created, from the timestamp bits of the ID,
    /// as a [`Wall`] time; [`created`](Self::created) gives a [`Timestamp`].
    ///
    /// The time comes from Discord's clock, so it may differ slightly from the
    /// local clock.
    pub const fn created_at(self) -> Wall {
        // The shifted value has at most 42 bits, so it always fits in an i64.
        Wall::from_unix_millis((self.value.get() >> TIMESTAMP_SHIFT) as i64 + DISCORD_EPOCH_MILLIS)
    }

    /// The smallest ID that could have been created at `time`, for paginating by
    /// time with `before`/`after` parameters.
    ///
    /// Returns `None` for times at or before the Discord epoch (where the ID would
    /// be zero) and for times too far in the future to fit in 42 bits.
    ///
    /// `time` is a [`Wall`] time or a
    /// [`Timestamp`], such as a context's
    /// `now()`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::Wall;
    /// use rda_model::id::MessageId;
    ///
    /// let time = Wall::from_unix_millis(1_439_227_597_529);
    /// let id = MessageId::from_created_at(time).unwrap();
    /// assert_eq!(id.created_at(), time);
    /// ```
    pub fn from_created_at(time: impl Into<Wall>) -> Option<Self> {
        let time = time.into();
        // discord: developers/reference.mdx, "(timestamp_ms - DISCORD_EPOCH) << 22"
        let since_epoch =
            u64::try_from(time.as_unix_millis().checked_sub(DISCORD_EPOCH_MILLIS)?).ok()?;
        if since_epoch >> (64 - TIMESTAMP_SHIFT) != 0 {
            return None;
        }
        Self::new(since_epoch << TIMESTAMP_SHIFT)
    }

    /// The largest ID that could have been created at `time` (within the same
    /// millisecond), the counterpart of [`from_created_at`](Self::from_created_at).
    ///
    /// Use it as a `before` bound to include everything created during that
    /// millisecond, or as an `after` bound to exclude it: `after` with this ID
    /// returns only resources created strictly later than `time`.
    ///
    /// Returns `None` for times before the Discord epoch and for times too far
    /// in the future to fit in 42 bits. At exactly the Discord epoch the result
    /// is the ID made of only the low bits (`4194303`).
    ///
    /// `time` is a [`Wall`] time or a
    /// [`Timestamp`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::Wall;
    /// use rda_model::id::MessageId;
    ///
    /// let time = Wall::from_unix_millis(1_439_227_597_529);
    /// let first = MessageId::from_created_at(time).unwrap();
    /// let last = MessageId::max_from_created_at(time).unwrap();
    /// assert_eq!(last.created_at(), time);
    /// assert_eq!(last.get() - first.get(), (1 << 22) - 1);
    /// ```
    pub fn max_from_created_at(time: impl Into<Wall>) -> Option<Self> {
        let time = time.into();
        let since_epoch =
            u64::try_from(time.as_unix_millis().checked_sub(DISCORD_EPOCH_MILLIS)?).ok()?;
        if since_epoch >> (64 - TIMESTAMP_SHIFT) != 0 {
            return None;
        }
        Self::new(since_epoch << TIMESTAMP_SHIFT | NON_TIMESTAMP_MASK)
    }

    /// The internal worker ID encoded in the snowflake (5 bits, `0..=31`).
    ///
    /// Together with [`process_id`](Self::process_id) it names the Discord
    /// machine and process that generated the ID. It carries no meaning for
    /// bots beyond debugging and uniqueness.
    pub const fn worker_id(self) -> u8 {
        // discord: developers/reference.mdx, "Snowflake ID Format Structure"
        // (worker ID: `(snowflake & 0x3E0000) >> 17`)
        ((self.value.get() & 0x3E_0000) >> 17) as u8
    }

    /// The internal process ID encoded in the snowflake (5 bits, `0..=31`).
    pub const fn process_id(self) -> u8 {
        // discord: developers/reference.mdx, "Snowflake ID Format Structure"
        // (process ID: `(snowflake & 0x1F000) >> 12`)
        ((self.value.get() & 0x1_F000) >> 12) as u8
    }

    /// The increment encoded in the snowflake (12 bits, `0..=4095`): a counter
    /// the generating process bumps for every ID it creates, which keeps IDs
    /// made in the same millisecond unique.
    pub const fn increment(self) -> u16 {
        // discord: developers/reference.mdx, "Snowflake ID Format Structure"
        // (increment: `snowflake & 0xFFF`)
        (self.value.get() & 0xFFF) as u16
    }
}

impl Id<GuildMarker> {
    /// The index of the gateway shard that receives this guild's events when
    /// the bot runs `shard_count` shards in total.
    ///
    /// Discord assigns guilds to shards by the timestamp bits of the guild ID,
    /// so the result is stable for a given shard count.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroU32;
    ///
    /// use rda_model::id::GuildId;
    ///
    /// let guild = GuildId::new(41771983423143937).unwrap();
    /// let shards = NonZeroU32::new(16).unwrap();
    /// assert!(guild.shard_id(shards) < 16);
    /// assert_eq!(guild.shard_id(NonZeroU32::MIN), 0);
    /// ```
    pub const fn shard_id(self, shard_count: NonZeroU32) -> u32 {
        // discord: developers/events/gateway.mdx, "Sharding Formula"
        // (`shard_id = (guild_id >> 22) % num_shards`)
        // The remainder is smaller than `shard_count`, so it fits in a u32.
        ((self.value.get() >> TIMESTAMP_SHIFT) % shard_count.get() as u64) as u32
    }

    /// The ID of the guild's `@everyone` role, which every member has
    /// without it being listed in their roles. It is the guild's own ID.
    ///
    /// Use it to recognise `@everyone` in a role list or a role option
    /// (it cannot be given to or taken from anyone), and as the target of
    /// a channel's permission overwrite for everyone.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::id::{GuildId, RoleId};
    ///
    /// let guild = GuildId::new(41771983423143937).unwrap();
    /// assert_eq!(guild.everyone_role(), RoleId::new(41771983423143937).unwrap());
    /// ```
    // discord: developers/topics/permissions.mdx, "Role Object" (the
    // @everyone role has the same ID as the guild).
    pub const fn everyone_role(self) -> Id<RoleMarker> {
        self.cast()
    }
}

// The traits below are implemented by hand: deriving them would require the
// marker type to implement them too.

impl<Marker> Clone for Id<Marker> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Marker> Copy for Id<Marker> {}

impl<Marker> PartialEq for Id<Marker> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<Marker> Eq for Id<Marker> {}

impl<Marker> PartialOrd for Id<Marker> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Orders by value, which is the order of creation.
impl<Marker> Ord for Id<Marker> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.value.cmp(&other.value)
    }
}

impl<Marker> Hash for Id<Marker> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

/// Shows the marker name and the value, for example `Id<UserMarker>(80351110224678912)`.
impl<Marker> fmt::Debug for Id<Marker> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = std::any::type_name::<Marker>();
        let short = name.rsplit("::").next().unwrap_or(name);
        write!(f, "Id<{short}>({})", self.value)
    }
}

/// Writes the decimal value.
impl<Marker> fmt::Display for Id<Marker> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.value, f)
    }
}

impl<Marker> From<Id<Marker>> for u64 {
    fn from(id: Id<Marker>) -> Self {
        id.get()
    }
}

/// The same 64 bits, for a database; see [`Id::to_i64`].
impl<Marker> From<Id<Marker>> for i64 {
    fn from(id: Id<Marker>) -> Self {
        id.to_i64()
    }
}

/// Fails for zero, which is no ID.
impl<Marker> TryFrom<u64> for Id<Marker> {
    type Error = ParseIdError;

    fn try_from(value: u64) -> Result<Self, ParseIdError> {
        Self::new(value).ok_or(ParseIdError { zero: true })
    }
}

/// Reads what [`Id::to_i64`] wrote; fails for zero, which is no ID.
impl<Marker> TryFrom<i64> for Id<Marker> {
    type Error = ParseIdError;

    fn try_from(value: i64) -> Result<Self, ParseIdError> {
        Self::from_i64(value).ok_or(ParseIdError { zero: true })
    }
}

impl<Marker> From<NonZeroU64> for Id<Marker> {
    fn from(value: NonZeroU64) -> Self {
        Self::from_nonzero(value)
    }
}

/// The error returned when a string or number is not a valid snowflake ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIdError {
    zero: bool,
}

impl fmt::Display for ParseIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.zero {
            f.write_str("a Discord ID cannot be zero")
        } else {
            f.write_str("a Discord ID must be a decimal number between 1 and 18446744073709551615")
        }
    }
}

impl std::error::Error for ParseIdError {}

/// Parses a decimal ID such as `"80351110224678912"`.
impl<Marker> FromStr for Id<Marker> {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, ParseIdError> {
        parse_id(s).map(Self::from_nonzero)
    }
}

/// The non-generic part of parsing, shared by every marker type.
fn parse_id(s: &str) -> Result<NonZeroU64, ParseIdError> {
    if let Some(value) = crate::digits::short_decimal(s) {
        return NonZeroU64::new(value).ok_or(ParseIdError { zero: true });
    }
    // `u64::from_str` also accepts a leading `+`, which is not a valid ID.
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseIdError { zero: false });
    }
    let value: u64 = s.parse().map_err(|_| ParseIdError { zero: false })?;
    NonZeroU64::new(value).ok_or(ParseIdError { zero: true })
}

impl<Marker> serde_core::Serialize for Id<Marker> {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.value)
    }
}

impl<'de, Marker> serde_core::Deserialize<'de> for Id<Marker> {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(IdVisitor)
            .map(Self::from_nonzero)
    }
}

/// Accepts a decimal string or a non-negative integer.
struct IdVisitor;

impl serde_core::de::Visitor<'_> for IdVisitor {
    type Value = NonZeroU64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a Discord ID (a non-zero integer or decimal string)")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<NonZeroU64, E> {
        parse_id(value).map_err(E::custom)
    }

    fn visit_u64<E: serde_core::de::Error>(self, value: u64) -> Result<NonZeroU64, E> {
        NonZeroU64::new(value).ok_or_else(|| E::custom(ParseIdError { zero: true }))
    }

    fn visit_i64<E: serde_core::de::Error>(self, value: i64) -> Result<NonZeroU64, E> {
        match u64::try_from(value) {
            Ok(value) => self.visit_u64(value),
            Err(_) => Err(E::custom(ParseIdError { zero: false })),
        }
    }
}

pub mod as_u64 {
    //! Saves an [`Id`] as a plain `u64`, for `#[serde(with = "..")]`.
    //!
    //! An [`Id`] is written as text and read from text or a number, which
    //! formats that do not describe their content (postcard, bincode) cannot
    //! do. With this module the field is a number in both directions; for an
    //! `Option<Id<_>>` use [`as_u64::option`](self::option).
    //!
    //! Do not use it for JSON that JavaScript reads: IDs are larger than the
    //! numbers it holds exactly.
    //!
    //! ```ignore
    //! use rda::model::id::{ChannelId, UserId};
    //!
    //! #[derive(serde::Serialize, serde::Deserialize)]
    //! struct Entry {
    //!     #[serde(with = "rda::model::id::as_u64")]
    //!     user: UserId,
    //!     #[serde(with = "rda::model::id::as_u64::option")]
    //!     channel: Option<ChannelId>,
    //! }
    //! ```

    use serde_core::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    use super::Id;

    /// Writes `id` as a `u64`.
    ///
    /// # Errors
    ///
    /// The serializer's error.
    pub fn serialize<M, S: Serializer>(id: &Id<M>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(id.get())
    }

    /// Reads an ID from a `u64`.
    ///
    /// # Errors
    ///
    /// The deserializer's error, and an error for zero.
    pub fn deserialize<'de, M, D: Deserializer<'de>>(deserializer: D) -> Result<Id<M>, D::Error> {
        Id::try_from(u64::deserialize(deserializer)?).map_err(D::Error::custom)
    }

    pub mod option {
        //! The same for an `Option<Id<_>>`.

        use serde_core::{Deserialize as _, Deserializer, Serialize as _, Serializer, de::Error};

        use super::Id;

        /// Writes `id` as an optional `u64`.
        ///
        /// # Errors
        ///
        /// The serializer's error.
        pub fn serialize<M, S: Serializer>(
            id: &Option<Id<M>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            id.map(Id::get).serialize(serializer)
        }

        /// Reads an ID from an optional `u64`.
        ///
        /// # Errors
        ///
        /// The deserializer's error, and an error for zero.
        pub fn deserialize<'de, M, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Id<M>>, D::Error> {
            Option::<u64>::deserialize(deserializer)?
                .map(Id::try_from)
                .transpose()
                .map_err(D::Error::custom)
        }
    }
}

pub mod marker {
    //! Marker types for [`Id`](super::Id).
    //!
    //! Markers are never constructed; they only distinguish ID types at compile
    //! time. The full set is generated from Discord's schema; these are the
    //! resources the core library refers to directly.

    macro_rules! markers {
        ($($(#[$doc:meta])* $name:ident;)*) => {
            $(
                $(#[$doc])*
                #[derive(Debug)]
                #[non_exhaustive]
                pub struct $name;
            )*
        };
    }

    markers! {
        /// An application (a bot or an OAuth2 app).
        ApplicationMarker;
        /// A file attached to a message.
        AttachmentMarker;
        /// An audit log entry.
        AuditLogEntryMarker;
        /// An auto moderation rule.
        AutoModerationRuleMarker;
        /// A channel, including threads and DMs.
        ChannelMarker;
        /// An application command.
        CommandMarker;
        /// A custom emoji.
        EmojiMarker;
        /// An entitlement (something a user or guild owns).
        EntitlementMarker;
        /// An ID of no particular kind, for values whose kind depends on context.
        GenericMarker;
        /// A guild (server).
        GuildMarker;
        /// A guild integration.
        IntegrationMarker;
        /// An interaction.
        InteractionMarker;
        /// A request to join a guild.
        JoinRequestMarker;
        /// A lobby.
        LobbyMarker;
        /// A message.
        MessageMarker;
        /// A question of a guild's onboarding.
        OnboardingPromptMarker;
        /// An answer to a question of a guild's onboarding.
        OnboardingPromptOptionMarker;
        /// A role.
        RoleMarker;
        /// A guild scheduled event.
        ScheduledEventMarker;
        /// A changed or canceled occurrence of a recurring scheduled event.
        ScheduledEventExceptionMarker;
        /// A SKU (a purchasable item).
        SkuMarker;
        /// A soundboard sound.
        SoundboardSoundMarker;
        /// A stage instance.
        StageInstanceMarker;
        /// A sticker.
        StickerMarker;
        /// A sticker pack.
        StickerPackMarker;
        /// A subscription.
        SubscriptionMarker;
        /// A forum or media channel tag.
        TagMarker;
        /// A developer team.
        TeamMarker;
        /// A user.
        UserMarker;
        /// A webhook.
        WebhookMarker;
    }
}

use marker::*;

/// The ID of an application.
pub type ApplicationId = Id<ApplicationMarker>;
/// The ID of a message attachment.
pub type AttachmentId = Id<AttachmentMarker>;
/// The ID of an audit log entry.
pub type AuditLogEntryId = Id<AuditLogEntryMarker>;
/// The ID of an auto moderation rule.
pub type AutoModerationRuleId = Id<AutoModerationRuleMarker>;
/// The ID of a channel or thread.
pub type ChannelId = Id<ChannelMarker>;
/// The ID of an application command.
pub type CommandId = Id<CommandMarker>;
/// The ID of a custom emoji.
pub type EmojiId = Id<EmojiMarker>;
/// The ID of an entitlement.
pub type EntitlementId = Id<EntitlementMarker>;
/// An ID whose kind depends on context.
pub type GenericId = Id<GenericMarker>;
/// The ID of a guild.
pub type GuildId = Id<GuildMarker>;
/// The ID of a guild integration.
pub type IntegrationId = Id<IntegrationMarker>;
/// The ID of an interaction.
pub type InteractionId = Id<InteractionMarker>;
/// The ID of a request to join a guild.
pub type JoinRequestId = Id<JoinRequestMarker>;
/// The ID of a lobby.
pub type LobbyId = Id<LobbyMarker>;
/// The ID of a message.
pub type MessageId = Id<MessageMarker>;
/// The ID of a question of a guild's onboarding.
pub type OnboardingPromptId = Id<OnboardingPromptMarker>;
/// The ID of an answer to a question of a guild's onboarding.
pub type OnboardingPromptOptionId = Id<OnboardingPromptOptionMarker>;
/// The ID of a role.
pub type RoleId = Id<RoleMarker>;
/// The ID of a guild scheduled event.
pub type ScheduledEventId = Id<ScheduledEventMarker>;
/// The ID of a changed or canceled occurrence of a recurring scheduled
/// event.
pub type ScheduledEventExceptionId = Id<ScheduledEventExceptionMarker>;
/// The ID of a SKU.
pub type SkuId = Id<SkuMarker>;
/// The ID of a soundboard sound.
pub type SoundboardSoundId = Id<SoundboardSoundMarker>;
/// The ID of a stage instance.
pub type StageInstanceId = Id<StageInstanceMarker>;
/// The ID of a sticker.
pub type StickerId = Id<StickerMarker>;
/// The ID of a sticker pack.
pub type StickerPackId = Id<StickerPackMarker>;
/// The ID of a subscription.
pub type SubscriptionId = Id<SubscriptionMarker>;
/// The ID of a forum or media channel tag.
pub type TagId = Id<TagMarker>;
/// The ID of a developer team.
pub type TeamId = Id<TeamMarker>;
/// The ID of a user.
pub type UserId = Id<UserMarker>;
/// The ID of a webhook.
pub type WebhookId = Id<WebhookMarker>;

/// An ID of a known kind, or its bare number, for functions that tests call.
///
/// A test may write `bot.click("vote", 900)` as well as pass the
/// [`MessageId`] of a message the bot sent. Code that runs in a bot takes the
/// [`Id`] itself: there a bare number is a mistake waiting to happen.
///
/// # Examples
///
/// ```
/// use rda_model::id::marker::UserMarker;
/// use rda_model::id::{ToId, UserId};
///
/// fn act_as(user: impl ToId<UserMarker>) -> UserId {
///     user.to_id()
/// }
///
/// assert_eq!(act_as(42), act_as(UserId::new(42).unwrap()));
/// ```
pub trait ToId<Marker> {
    /// The ID.
    ///
    /// # Panics
    ///
    /// For the number 0, which is no ID.
    fn to_id(self) -> Id<Marker>;
}

impl<Marker> ToId<Marker> for u64 {
    #[track_caller]
    fn to_id(self) -> Id<Marker> {
        match Id::new(self) {
            Some(id) => id,
            None => panic!("0 is not the ID of anything"),
        }
    }
}

impl<Marker> ToId<Marker> for Id<Marker> {
    fn to_id(self) -> Id<Marker> {
        self
    }
}

impl<Marker, T: ToId<Marker> + Copy> ToId<Marker> for &T {
    #[track_caller]
    fn to_id(self) -> Id<Marker> {
        (*self).to_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_has_a_niche() {
        assert_eq!(size_of::<Option<UserId>>(), 8);
    }

    #[test]
    fn parses_and_rejects() {
        assert_eq!("1".parse::<UserId>().map(Id::get), Ok(1));
        assert!(
            "0".parse::<UserId>()
                .unwrap_err()
                .to_string()
                .contains("zero")
        );
        assert!("+1".parse::<UserId>().is_err());
        assert!("".parse::<UserId>().is_err());
        assert!("18446744073709551616".parse::<UserId>().is_err());
    }

    /// What [`parse_id`] has to agree with: the standard parser, which reads
    /// one digit after the other, for text of digits only.
    fn parse_with_the_standard_parser(text: &str) -> Result<NonZeroU64, ParseIdError> {
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ParseIdError { zero: false });
        }
        let value: u64 = text.parse().map_err(|_| ParseIdError { zero: false })?;
        NonZeroU64::new(value).ok_or(ParseIdError { zero: true })
    }

    #[test]
    fn long_and_padded_text_is_read_in_full() {
        for text in [
            "0000000000000000000",
            "00000000000000000000",
            "0000000000000000001",
            "00000000000000000001",
            "00000000000000000000000000000007",
            "9999999999999999999",
            "18446744073709551615",
            "18446744073709551616",
            "018446744073709551615",
            "99999999999999999999",
            " 1",
            "1 ",
            "-1",
            "+1",
        ] {
            assert_eq!(
                parse_id(text),
                parse_with_the_standard_parser(text),
                "{text}"
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn agrees_with_the_standard_parser(text in crate::digits::tests::NUMBER_LIKE) {
            proptest::prop_assert_eq!(parse_id(&text), parse_with_the_standard_parser(&text));
        }

        #[test]
        fn reads_what_it_writes(value in 1..=u64::MAX) {
            let id = UserId::new(value).unwrap();
            proptest::prop_assert_eq!(id.to_string().parse(), Ok(id));
        }
    }

    #[test]
    fn serde_accepts_strings_and_numbers() {
        let id: GuildId = serde_json::from_str("\"308994132968210433\"").unwrap();
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            "\"308994132968210433\""
        );
        // discord: developers/reference.mdx, "ID Serialization" (numbers are possible)
        let number: UserId = serde_json::from_str("123123").unwrap();
        assert_eq!(number.get(), 123123);
        assert!(serde_json::from_str::<UserId>("0").is_err());
        assert!(serde_json::from_str::<UserId>("-1").is_err());
        assert!(serde_json::from_str::<UserId>("\"abc\"").is_err());
    }

    #[test]
    fn database_integers_keep_every_bit() {
        for value in [1, 80_351_110_224_678_912, u64::MAX] {
            let id = UserId::new(value).unwrap();
            assert_eq!(UserId::from_i64(id.to_i64()), Some(id));
            assert_eq!(UserId::try_from(i64::from(id)), Ok(id));
            assert_eq!(UserId::try_from(value), Ok(id));
        }
        assert_eq!(UserId::from_i64(0), None);
        let zero = UserId::try_from(0_i64).unwrap_err();
        assert!(zero.to_string().contains("zero"), "{zero}");
    }

    #[test]
    fn ids_are_saved_as_numbers_on_request() {
        let id = UserId::new(7).unwrap();
        let number = as_u64::serialize(&id, serde_json::value::Serializer).unwrap();
        assert_eq!(number, serde_json::json!(7));
        assert_eq!(as_u64::deserialize(number).unwrap(), id);
        assert!(as_u64::deserialize::<marker::UserMarker, _>(serde_json::json!(0)).is_err());
        for id in [Some(id), None] {
            let saved = as_u64::option::serialize(&id, serde_json::value::Serializer).unwrap();
            assert_eq!(as_u64::option::deserialize(saved).unwrap(), id);
        }
    }

    #[test]
    fn every_id_has_a_creation_timestamp() {
        for value in [1, u64::MAX] {
            let id = UserId::new(value).unwrap();
            assert_eq!(id.created().to_wall(), id.created_at());
        }
    }

    #[test]
    fn created_at_round_trips() {
        let id = MessageId::new(175928847299117063).unwrap();
        // discord: snippets/snowflake.jsx, the worked example ID
        assert_eq!(id.created_at().as_unix_millis(), 1_462_015_105_796);
        let floor = MessageId::from_created_at(id.created_at()).unwrap();
        assert!(floor <= id && floor.created_at() == id.created_at());
        assert_eq!(
            MessageId::from_created_at(Wall::from_unix_millis(DISCORD_EPOCH_MILLIS)),
            None
        );
        assert_eq!(
            MessageId::from_created_at(Wall::from_unix_millis(i64::MAX)),
            None
        );
    }

    #[test]
    fn snowflake_fields() {
        // discord: snippets/snowflake.jsx, the worked example ID
        let id = MessageId::new(175928847299117063).unwrap();
        assert_eq!(id.worker_id(), 1);
        assert_eq!(id.process_id(), 0);
        assert_eq!(id.increment(), 7);
        let all = MessageId::new(u64::MAX).unwrap();
        assert_eq!(
            (all.worker_id(), all.process_id(), all.increment()),
            (31, 31, 4095)
        );
    }

    #[test]
    fn max_from_created_at_bounds_the_millisecond() {
        let id = MessageId::new(175928847299117063).unwrap();
        let time = id.created_at();
        let max = MessageId::max_from_created_at(time).unwrap();
        assert!(max >= id);
        assert_eq!(max.created_at(), time);
        assert_eq!(
            max.get() + 1,
            MessageId::from_created_at(Wall::from_unix_millis(time.as_unix_millis() + 1))
                .unwrap()
                .get()
        );
        assert_eq!(
            MessageId::max_from_created_at(Wall::from_unix_millis(DISCORD_EPOCH_MILLIS))
                .map(Id::get),
            Some(NON_TIMESTAMP_MASK)
        );
        assert_eq!(
            MessageId::max_from_created_at(Wall::from_unix_millis(0)),
            None
        );
        assert_eq!(
            MessageId::max_from_created_at(Wall::from_unix_millis(i64::MAX)),
            None
        );
    }

    #[test]
    fn shard_id_follows_the_formula() {
        let guild = GuildId::new(41771983423143937).unwrap();
        let count = NonZeroU32::new(16).unwrap();
        assert_eq!(
            guild.shard_id(count),
            ((41771983423143937u64 >> 22) % 16) as u32
        );
        let max = GuildId::new(u64::MAX).unwrap();
        assert!(max.shard_id(NonZeroU32::MAX) < u32::MAX);
    }

    #[test]
    fn debug_names_the_marker() {
        assert_eq!(
            format!("{:?}", UserId::new(5).unwrap()),
            "Id<UserMarker>(5)"
        );
        assert_eq!(GuildId::new(7).unwrap().cast::<RoleMarker>().get(), 7);
    }
}
