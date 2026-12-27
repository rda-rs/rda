//! Discord permissions.
//!
//! A permission set is a bit field: each bit allows one action, such as sending
//! messages or banning members. Roles carry a set, channel overwrites allow and deny
//! sets, and interactions report the computed set of the invoking member and of the
//! bot.

use std::fmt;

mod compute;
pub mod moderation;
pub mod preflight;

pub use compute::{
    ChannelPermissions, ChannelView, GuildView, MemberView, UnknownReason, VisibleChannel,
    guild_permissions, permissions_in,
};
pub use moderation::{ModerationAction, ModerationBlock};
pub use preflight::{Preflight, RoleView};

impl Permissions {
    /// The permissions with which a member can do harm: those Discord marks
    /// as needing the bot owner's two-factor authentication in servers that
    /// require it for moderation.
    ///
    /// Check a role against it before members can give it to themselves, or
    /// before the bot gives it to everyone who joins:
    ///
    /// ```
    /// use rda_model::permissions::Permissions;
    ///
    /// let role = Permissions::SEND_MESSAGES | Permissions::BAN_MEMBERS;
    /// assert!(role.intersects(Permissions::ELEVATED));
    /// ```
    ///
    /// Timeout Members and Mention Everyone are not in Discord's
    /// list; add them with `|` where they matter to you. The set can grow in
    /// a later version, with Discord's list.
    // discord: developers/topics/permissions.mdx, "Bitwise Permission Flags",
    // the ones marked `*`.
    pub const ELEVATED: Self = Self::KICK_MEMBERS
        .union(Self::BAN_MEMBERS)
        .union(Self::ADMINISTRATOR)
        .union(Self::MANAGE_CHANNELS)
        .union(Self::MANAGE_GUILD)
        .union(Self::MANAGE_MESSAGES)
        .union(Self::MANAGE_ROLES)
        .union(Self::MANAGE_WEBHOOKS)
        .union(Self::MANAGE_GUILD_EXPRESSIONS)
        .union(Self::MANAGE_THREADS)
        .union(Self::VIEW_CREATOR_MONETIZATION_ANALYTICS);
}

// discord: developers/topics/permissions.mdx, "Bitwise Permission Flags"
bitflags::bitflags! {
    /// A set of Discord permissions.
    ///
    /// Combine flags with `|`, check them with [`contains`](Self::contains), and
    /// remove them with [`difference`](Self::difference) or `-`.
    ///
    /// Bits that RDA does not know yet are kept, not dropped: a permission Discord
    /// adds later survives a round trip through RDA unchanged, and
    /// [`bits`](Self::bits) always returns exactly what Discord sent.
    ///
    /// Discord describes permissions as a variable-length integer. Today the
    /// highest bit is 52, but the set is stored in 128 bits so that a value of 64
    /// bits or more never fails to parse.
    ///
    /// # Serialization
    ///
    /// Discord sends permissions as a decimal string (`"2048"`), so `Permissions`
    /// serializes as one. It deserializes from a string or a number.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::permissions::Permissions;
    ///
    /// let granted = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES;
    /// assert!(granted.contains(Permissions::SEND_MESSAGES));
    /// assert!(!granted.contains(Permissions::BAN_MEMBERS));
    ///
    /// // Unknown bits from a newer Discord version are preserved.
    /// let future = Permissions::from_bits_retain(1 << 70 | 0x800);
    /// assert_eq!(future.bits(), 1 << 70 | 0x800);
    /// ```
    #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
    pub struct Permissions: u128 {
        /// Allows creation of instant invites.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const CREATE_INSTANT_INVITE = 1 << 0;
        /// Allows kicking members.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const KICK_MEMBERS = 1 << 1;
        /// Allows banning members.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const BAN_MEMBERS = 1 << 2;
        /// Allows all permissions and bypasses channel permission overwrites.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const ADMINISTRATOR = 1 << 3;
        /// Allows management and editing of channels.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_CHANNELS = 1 << 4;
        /// Allows management and editing of the guild.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_GUILD = 1 << 5;
        /// Lets members add a reaction that is not yet on a message. Adding to a reaction that is already there does not need it.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const ADD_REACTIONS = 1 << 6;
        /// Allows for viewing of audit logs.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        const VIEW_AUDIT_LOG = 1 << 7;
        /// Allows for using priority speaker in a voice channel.
        ///
        /// Applies to voice channels in overwrites.
        const PRIORITY_SPEAKER = 1 << 8;
        /// Allows the user to go live.
        ///
        /// Applies to voice, stage channels in overwrites.
        const STREAM = 1 << 9;
        /// Allows guild members to view a channel, which includes reading messages in text channels and joining voice channels.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const VIEW_CHANNEL = 1 << 10;
        /// Allows for sending messages in a channel and creating threads in a forum (does not allow sending messages in threads).
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const SEND_MESSAGES = 1 << 11;
        /// Allows for sending of `/tts` messages.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const SEND_TTS_MESSAGES = 1 << 12;
        /// Allows for deletion of other users messages.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_MESSAGES = 1 << 13;
        /// Links sent by users with this permission will be auto-embedded.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const EMBED_LINKS = 1 << 14;
        /// Allows for uploading images and files.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const ATTACH_FILES = 1 << 15;
        /// Allows for reading of message history.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const READ_MESSAGE_HISTORY = 1 << 16;
        /// Allows for using the `@everyone` tag to notify all users in a channel, and the `@here` tag to notify all online users in a channel.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const MENTION_EVERYONE = 1 << 17;
        /// Allows the usage of custom emojis from other servers.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const USE_EXTERNAL_EMOJIS = 1 << 18;
        /// Allows for viewing guild insights.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        const VIEW_GUILD_INSIGHTS = 1 << 19;
        /// Allows for joining of a voice channel.
        ///
        /// Applies to voice, stage channels in overwrites.
        const CONNECT = 1 << 20;
        /// Allows for speaking in a voice channel.
        ///
        /// Applies to voice channels in overwrites.
        const SPEAK = 1 << 21;
        /// Allows for muting members in a voice channel.
        ///
        /// Applies to voice, stage channels in overwrites.
        const MUTE_MEMBERS = 1 << 22;
        /// Allows for deafening of members in a voice channel.
        ///
        /// Applies to voice channels in overwrites.
        const DEAFEN_MEMBERS = 1 << 23;
        /// Allows for moving of members between voice channels.
        ///
        /// Applies to voice, stage channels in overwrites.
        const MOVE_MEMBERS = 1 << 24;
        /// Allows for using voice-activity-detection in a voice channel.
        ///
        /// Applies to voice channels in overwrites.
        const USE_VAD = 1 << 25;
        /// Allows for modification of own nickname.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        const CHANGE_NICKNAME = 1 << 26;
        /// Allows for modification of other users nicknames.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        const MANAGE_NICKNAMES = 1 << 27;
        /// Allows management and editing of roles.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_ROLES = 1 << 28;
        /// Allows management and editing of webhooks.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_WEBHOOKS = 1 << 29;
        /// Allows for editing and deleting emojis, stickers, and soundboard sounds created by all users.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_GUILD_EXPRESSIONS = 1 << 30;
        /// Lets members run application commands: slash commands and context menu commands.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const USE_APPLICATION_COMMANDS = 1 << 31;
        /// Allows for requesting to speak in stage channels.
        ///
        /// Applies to stage channels in overwrites.
        const REQUEST_TO_SPEAK = 1 << 32;
        /// Allows for editing and deleting scheduled events created by all users.
        ///
        /// Applies to voice, stage channels in overwrites.
        const MANAGE_EVENTS = 1 << 33;
        /// Allows for deleting and archiving threads, and viewing all private threads.
        ///
        /// Applies to text channels in overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const MANAGE_THREADS = 1 << 34;
        /// Allows for creating public and announcement threads.
        ///
        /// Applies to text channels in overwrites.
        const CREATE_PUBLIC_THREADS = 1 << 35;
        /// Allows for creating private threads.
        ///
        /// Applies to text channels in overwrites.
        const CREATE_PRIVATE_THREADS = 1 << 36;
        /// Allows the usage of custom stickers from other servers.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const USE_EXTERNAL_STICKERS = 1 << 37;
        /// Allows for sending messages in threads.
        ///
        /// Applies to text channels in overwrites.
        const SEND_MESSAGES_IN_THREADS = 1 << 38;
        /// Allows for using Activities (applications with the `EMBEDDED` flag).
        ///
        /// Applies to text, voice channels in overwrites.
        const USE_EMBEDDED_ACTIVITIES = 1 << 39;
        /// Allows for timing out users to prevent them from sending or reacting to messages in chat and threads, and from speaking in voice and stage channels.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Temporarily removed while a member is timed out.
        const MODERATE_MEMBERS = 1 << 40;
        /// Allows for viewing role subscription insights.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        /// Requires the owner's two-factor authentication on guilds with the 2FA requirement.
        const VIEW_CREATOR_MONETIZATION_ANALYTICS = 1 << 41;
        /// Allows for using soundboard in a voice channel.
        ///
        /// Applies to voice channels in overwrites.
        const USE_SOUNDBOARD = 1 << 42;
        /// Lets members create emojis, stickers and soundboard sounds, and edit or delete the ones they created themselves.
        ///
        /// Guild-wide only; has no effect in channel overwrites.
        const CREATE_GUILD_EXPRESSIONS = 1 << 43;
        /// Lets members create scheduled events, and edit or delete the ones they created themselves.
        ///
        /// Applies to voice, stage channels in overwrites.
        const CREATE_EVENTS = 1 << 44;
        /// Allows the usage of custom soundboard sounds from other servers.
        ///
        /// Applies to voice channels in overwrites.
        const USE_EXTERNAL_SOUNDS = 1 << 45;
        /// Allows sending voice messages.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const SEND_VOICE_MESSAGES = 1 << 46;
        /// Allows setting voice channel status.
        ///
        /// Applies to voice channels in overwrites.
        const SET_VOICE_CHANNEL_STATUS = 1 << 48;
        /// Allows sending polls.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const SEND_POLLS = 1 << 49;
        /// Lets user-installed apps reply publicly. Without it, members can still use such apps, but their replies are ephemeral. It does not affect apps that are also installed in the server.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const USE_EXTERNAL_APPS = 1 << 50;
        /// Allows pinning and unpinning messages.
        ///
        /// Applies to text channels in overwrites.
        const PIN_MESSAGES = 1 << 51;
        /// Allows bypassing slowmode restrictions.
        ///
        /// Applies to text, voice, stage channels in overwrites.
        const BYPASS_SLOWMODE = 1 << 52;
    }
}

impl Permissions {
    /// The permissions as the 64 bits of an `i64`, for a `BIGINT` column of a
    /// database. Read them back with [`from_i64`](Self::from_i64).
    ///
    /// `None` when one of them is above the 64th bit. Discord has no such
    /// permission today, but sends permissions as text because there may be
    /// one some day; the text (`permissions.bits().to_string()`) holds any.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::permissions::Permissions;
    ///
    /// let allowed = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES;
    /// assert_eq!(allowed.to_i64(), Some(0xC00));
    /// assert_eq!(Permissions::from_i64(0xC00), allowed);
    /// ```
    pub const fn to_i64(self) -> Option<i64> {
        let bits = self.bits();
        if bits >> 64 == 0 {
            // The upper half is zero, so nothing is cut off.
            #[expect(clippy::cast_possible_truncation)]
            Some((bits as u64).cast_signed())
        } else {
            None
        }
    }

    /// The permissions whose 64 bits are `value`, as [`to_i64`](Self::to_i64)
    /// wrote them. Bits this version of RDA does not know are kept.
    pub const fn from_i64(value: i64) -> Self {
        Self::from_bits_retain(value.cast_unsigned() as u128)
    }

    /// The permissions' names as Discord's client shows them, joined by
    /// commas, for messages to people: `Manage Roles, Pin Messages`.
    ///
    /// Flags whose client name differs from the flag name use the client's
    /// (`MODERATE_MEMBERS` is "Timeout Members"). Bits this version of RDA
    /// does not know are shown in hex as `unknown permission 0x..`. An
    /// empty set shows as an empty string.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::permissions::Permissions;
    ///
    /// let missing = Permissions::MANAGE_ROLES | Permissions::PIN_MESSAGES;
    /// assert_eq!(missing.names().to_string(), "Manage Roles, Pin Messages");
    /// assert_eq!(Permissions::MODERATE_MEMBERS.names().to_string(), "Timeout Members");
    /// assert_eq!(Permissions::MANAGE_GUILD.names().to_string(), "Manage Server");
    /// ```
    pub const fn names(self) -> PermissionNames {
        PermissionNames(self)
    }
}

/// The readable names of a permission set, from [`Permissions::names`].
///
/// Formats with [`Display`](fmt::Display) only; it allocates nothing until
/// written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PermissionNames(Permissions);

impl PermissionNames {
    /// The permission set being named.
    pub const fn permissions(self) -> Permissions {
        self.0
    }
}

impl fmt::Display for PermissionNames {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        preflight::write_names(f, self.0)
    }
}

/// Shows the known flag names and any unknown bits, for example
/// `Permissions(VIEW_CHANNEL | SEND_MESSAGES | 0x1000000000000000)`.
impl fmt::Debug for Permissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Permissions(")?;
        if self.is_empty() {
            f.write_str("empty")?;
        } else {
            bitflags::parser::to_writer(self, &mut *f)?;
        }
        f.write_str(")")
    }
}

impl serde_core::Serialize for Permissions {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.bits())
    }
}

impl<'de> serde_core::Deserialize<'de> for Permissions {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PermissionsVisitor)
    }
}

/// Accepts a decimal string or a non-negative integer.
struct PermissionsVisitor;

impl serde_core::de::Visitor<'_> for PermissionsVisitor {
    type Value = Permissions;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a permission set as a decimal string or integer")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Permissions, E> {
        if let Some(bits) = crate::digits::short_decimal(value) {
            return Ok(Permissions::from_bits_retain(bits.into()));
        }
        if !value.bytes().all(|b| b.is_ascii_digit()) || value.is_empty() {
            return Err(E::custom(format_args!("`{value}` is not a permission set")));
        }
        value
            .parse()
            .map(Permissions::from_bits_retain)
            .map_err(|_| {
                E::custom(format_args!(
                    "permission set `{value}` has more than 128 bits"
                ))
            })
    }

    fn visit_u64<E: serde_core::de::Error>(self, value: u64) -> Result<Permissions, E> {
        Ok(Permissions::from_bits_retain(value.into()))
    }

    fn visit_u128<E: serde_core::de::Error>(self, value: u128) -> Result<Permissions, E> {
        Ok(Permissions::from_bits_retain(value))
    }

    fn visit_i64<E: serde_core::de::Error>(self, value: i64) -> Result<Permissions, E> {
        u128::try_from(value)
            .map(Permissions::from_bits_retain)
            .map_err(|_| E::custom("a permission set cannot be negative"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_match_discord() {
        // discord: developers/topics/permissions.mdx (spot checks across the range)
        assert_eq!(Permissions::SEND_MESSAGES.bits(), 0x800);
        assert_eq!(Permissions::ADMINISTRATOR.bits(), 0x8);
        assert_eq!(Permissions::MODERATE_MEMBERS.bits(), 1 << 40);
        assert_eq!(Permissions::BYPASS_SLOWMODE.bits(), 1 << 52);
        // Bit 47 is not assigned.
        assert!(!Permissions::all().contains(Permissions::from_bits_retain(1 << 47)));
        assert_eq!(Permissions::all().bits().count_ones(), 52);
    }

    #[test]
    fn unknown_bits_round_trip() {
        let bits: u128 = 1 << 100 | 0x800;
        let json = format!("\"{bits}\"");
        let parsed: Permissions = serde_json::from_str(&json).unwrap();
        assert!(parsed.contains(Permissions::SEND_MESSAGES));
        assert_eq!(parsed.bits(), bits);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
        assert_eq!(
            format!("{parsed:?}"),
            "Permissions(SEND_MESSAGES | 0x10000000000000000000000000)"
        );
    }

    proptest::proptest! {
        #[test]
        fn text_agrees_with_the_standard_parser(text in crate::digits::tests::NUMBER_LIKE) {
            let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            let expected = digits.then(|| text.parse::<u128>().ok()).flatten();
            let json = serde_json::to_string(&text).unwrap();
            let parsed = serde_json::from_str::<Permissions>(&json).ok();
            proptest::prop_assert_eq!(parsed.map(|permissions| permissions.bits()), expected);
        }
    }

    #[test]
    fn deserializes_numbers_and_rejects_garbage() {
        assert_eq!(
            serde_json::from_str::<Permissions>("8").unwrap(),
            Permissions::ADMINISTRATOR
        );
        assert!(serde_json::from_str::<Permissions>("\"\"").is_err());
        assert!(serde_json::from_str::<Permissions>("\"-8\"").is_err());
        assert!(serde_json::from_str::<Permissions>("-8").is_err());
        // 2^64 parses; 2^128 does not fit.
        assert!(serde_json::from_str::<Permissions>("\"18446744073709551616\"").is_ok());
        assert!(
            serde_json::from_str::<Permissions>("\"340282366920938463463374607431768211456\"")
                .is_err()
        );
        assert_eq!(format!("{:?}", Permissions::empty()), "Permissions(empty)");
    }
}
