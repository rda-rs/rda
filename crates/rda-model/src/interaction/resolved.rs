//! The objects Discord sends with an interaction for the IDs it carries
//! (`data.resolved`), and [`Parsed`], an entry that may not have been read.

use std::collections::BTreeMap;

use super::read::{Field, Fields, Reader, enum_value};
use crate::channel::{ChannelType, Thread, ThreadMetadata};
use crate::decode::DecodeReport;
use crate::flags::ChannelFlags;
use crate::guild::GuildChannel;
use crate::guild::{BasicGuildMember, GuildRole};
use crate::id::{AttachmentId, ChannelId, GuildId, MessageId, RoleId, UserId};
use crate::message::{Attachment, Message};
use crate::permissions::Permissions;
use crate::raw::RawValue;
use crate::timestamp::Timestamp;
use crate::user::User;

/// A part of an incoming interaction that RDA reads on its own: the value,
/// or the JSON Discord sent when this version of RDA could not read it.
///
/// Interactions are read in two stages. The first reads only what routing
/// needs (the ID, type, token and command name or custom ID) and must
/// succeed; the second reads the rest one part at a time. A part that does
/// not have the shape RDA expects (because Discord changed it, or RDA has a
/// bug) becomes [`Unparsed`](Self::Unparsed) and the rest of the
/// interaction is still read, so the handler runs and can answer in time.
///
/// # Examples
///
/// ```
/// use rda_model::interaction::{Parsed, ResolvedData};
/// use rda_model::raw::RawValue;
///
/// let raw: RawValue = serde_json::from_str(
///     r#"{"users": {"42": {"id": "42", "username": "ada", "discriminator": "0"},
///                   "43": {"id": "43", "username": 5}}}"#,
/// )
/// .unwrap();
/// let resolved = ResolvedData::from_raw(raw);
/// let ada = resolved.users.get(&"42".parse().unwrap()).unwrap();
/// assert_eq!(ada.value().unwrap().username, "ada");
/// let odd = resolved.users.get(&"43".parse().unwrap()).unwrap();
/// assert!(odd.is_unparsed());
/// assert_eq!(resolved.unparsed_entries(), 1);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub enum Parsed<T> {
    /// The part, read.
    Value(T),
    /// The part as Discord sent it, because it could not be read.
    Unparsed(RawValue),
}

impl<T> Parsed<T> {
    /// The value, if it was read.
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unparsed(_) => None,
        }
    }

    /// The value, if it was read.
    pub fn into_value(self) -> Option<T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Unparsed(_) => None,
        }
    }

    /// The JSON Discord sent, if the part could not be read.
    pub fn unparsed(&self) -> Option<&RawValue> {
        match self {
            Self::Value(_) => None,
            Self::Unparsed(raw) => Some(raw),
        }
    }

    /// Whether the part could not be read.
    pub fn is_unparsed(&self) -> bool {
        matches!(self, Self::Unparsed(_))
    }
}

/// A server member as Discord sends it with an interaction: the
/// membership without `user`, `deaf` and `mute`, plus the member's
/// permissions in the interaction's channel.
///
/// The user is in [`ResolvedData::users`] under the same ID.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ResolvedMember {
    /// The membership: nickname, roles, join date, timeout and so on.
    pub member: BasicGuildMember,
    /// The member's permissions in the channel the interaction came from,
    /// overwrites included; `None` if Discord did not send them.
    pub permissions: Option<Permissions>,
}

impl ResolvedMember {
    // discord: developers/resources/guild.mdx, "Guild Member Object":
    // `permissions` is sent in the interaction object (resolved members
    // included) as a string of bits.
    fn read(reader: &mut Reader, raw: &RawValue) -> Parsed<Self> {
        let permissions = raw.get("permissions");
        match reader.entry::<BasicGuildMember>(raw, "ResolvedMember") {
            Parsed::Value(member) => Parsed::Value(Self {
                member,
                permissions: reader.permissions(Field::new(
                    "ResolvedMember",
                    "permissions",
                    permissions,
                )),
            }),
            Parsed::Unparsed(raw) => Parsed::Unparsed(raw),
        }
    }
}

/// A channel as Discord sends it with an interaction: a partial channel
/// with the fields below, and the permissions of the user who used the
/// interaction in it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ResolvedChannel {
    /// The channel's ID.
    pub id: ChannelId,
    /// The channel's type.
    pub kind: ChannelType,
    /// The channel's name (empty if Discord sent none).
    pub name: String,
    /// The server the channel belongs to, if any.
    pub guild_id: Option<GuildId>,
    /// The category of a channel, or the channel a thread was started in.
    pub parent_id: Option<ChannelId>,
    /// The permissions of the user who used the interaction in this
    /// channel, overwrites included.
    pub permissions: Option<Permissions>,
    /// The app's permissions in this channel.
    pub app_permissions: Option<Permissions>,
    /// The channel's topic.
    pub topic: Option<String>,
    /// Whether the channel is age-restricted.
    pub nsfw: bool,
    /// The channel's sorting position in its category.
    pub position: Option<i64>,
    /// The slowmode delay in seconds (0 or `None`: none).
    pub rate_limit_per_user: Option<i64>,
    /// The channel's flags.
    pub flags: ChannelFlags,
    /// The ID of the last message sent in the channel.
    pub last_message_id: Option<MessageId>,
    /// When the last message was pinned.
    pub last_pin_timestamp: Option<Timestamp>,
    /// For a thread: whether it is archived or locked, and when it
    /// archives.
    pub thread_metadata: Option<ThreadMetadata>,
}

impl ResolvedChannel {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Resolved Data Structure": partial channels have only `id`, `name`,
    // `type`, `permissions`, `app_permissions`, `last_message_id`,
    // `last_pin_timestamp`, `nsfw`, `parent_id`, `guild_id`, `flags`,
    // `rate_limit_per_user`, `topic`, `position`, and for threads
    // `thread_metadata`.
    fn read(reader: &mut Reader, raw: &RawValue) -> Parsed<Self> {
        // Without an ID and a type the entry is no channel at all.
        let id = raw.get("id").and_then(RawValue::as_str);
        let kind = raw.get("type").and_then(RawValue::as_i64);
        let (Some(id), Some(kind)) = (id.and_then(|id| id.parse().ok()), kind) else {
            return reader.unparsed(raw, "ResolvedChannel");
        };
        let Some(fields) = Fields::of(raw, "ResolvedChannel") else {
            return reader.unparsed(raw, "ResolvedChannel");
        };
        let r = reader;
        Parsed::Value(Self {
            id,
            kind: enum_value!(r, ChannelType, kind),
            name: r.string(fields.take("name")).unwrap_or_default(),
            guild_id: r.id(fields.take("guild_id")),
            parent_id: r.id(fields.take("parent_id")),
            permissions: r.permissions(fields.take("permissions")),
            app_permissions: r.permissions(fields.take("app_permissions")),
            topic: r.string(fields.take("topic")),
            nsfw: r.bool(fields.take("nsfw")).unwrap_or(false),
            position: r.int(fields.take("position")),
            rate_limit_per_user: r.int(fields.take("rate_limit_per_user")),
            flags: r.int(fields.take("flags")).unwrap_or(0).into(),
            last_message_id: r.id(fields.take("last_message_id")),
            last_pin_timestamp: r.typed(fields.take("last_pin_timestamp")),
            thread_metadata: r.typed(fields.take("thread_metadata")),
        })
    }

    /// The partial channel Discord would send for `channel`: its fields
    /// that the resolved form has, without permissions (set
    /// [`permissions`](Self::permissions) and
    /// [`app_permissions`](Self::app_permissions) when known). For
    /// channels named some other way than by an interaction, such as in
    /// the text of a prefix command, so both read as the same type.
    pub fn from_guild_channel(channel: &GuildChannel) -> Self {
        Self {
            id: channel.id,
            kind: channel.kind,
            name: channel.name.to_string(),
            guild_id: Some(channel.guild_id),
            parent_id: channel.parent_id,
            permissions: None,
            app_permissions: None,
            topic: channel.topic.as_ref().map(ToString::to_string),
            nsfw: channel.nsfw.unwrap_or(false),
            position: Some(channel.position),
            rate_limit_per_user: channel.rate_limit_per_user,
            flags: channel.flags,
            last_message_id: channel.last_message_id,
            last_pin_timestamp: channel.last_pin_timestamp,
            thread_metadata: None,
        }
    }

    /// The partial channel Discord would send for `thread`; see
    /// [`from_guild_channel`](Self::from_guild_channel).
    pub fn from_thread(thread: &Thread) -> Self {
        Self {
            id: thread.id,
            kind: thread.kind,
            name: thread.name.to_string(),
            guild_id: Some(thread.guild_id),
            parent_id: thread.parent_id,
            permissions: None,
            app_permissions: None,
            topic: None,
            nsfw: false,
            position: None,
            rate_limit_per_user: thread.rate_limit_per_user,
            flags: thread.flags,
            last_message_id: thread.last_message_id,
            last_pin_timestamp: thread.last_pin_timestamp,
            thread_metadata: Some(thread.thread_metadata.clone()),
        }
    }
}

/// The objects Discord sends with an interaction for the IDs in its
/// options, selected values or uploaded files (`data.resolved`), each
/// keyed by its ID.
///
/// Every entry is read on its own: one Discord changed or RDA cannot read
/// becomes [`Parsed::Unparsed`] and the others are still there. A map is
/// empty when Discord sent none.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct ResolvedData {
    /// The server the interaction was used in, for reading the members of
    /// that server. Discord sends it outside this data, so it is `None` until
    /// [`InteractionData::with_guild_id`](super::InteractionData::with_guild_id)
    /// sets it, as `rda` does for every interaction. `None` in a direct
    /// message.
    pub guild_id: Option<GuildId>,
    /// Users, by ID.
    pub users: BTreeMap<UserId, Parsed<User>>,
    /// Server members, by user ID; only in servers, and only for users who
    /// are members. Each member's user is in [`users`](Self::users).
    pub members: BTreeMap<UserId, Parsed<ResolvedMember>>,
    /// Roles, by ID.
    pub roles: BTreeMap<RoleId, Parsed<GuildRole>>,
    /// Channels, by ID.
    pub channels: BTreeMap<ChannelId, Parsed<ResolvedChannel>>,
    /// Messages, by ID: the target of a message command.
    pub messages: BTreeMap<MessageId, Parsed<Message>>,
    /// Attachments, by ID: files of an ATTACHMENT option or a file upload.
    pub attachments: BTreeMap<AttachmentId, Parsed<Attachment>>,
}

impl ResolvedData {
    /// Reads `data.resolved` of an interaction, entry by entry.
    ///
    /// Never fails: an entry that cannot be read is kept as
    /// [`Parsed::Unparsed`]; an entry whose key is not an ID, or a map
    /// that is not an object, is left out. Anything other than an object
    /// gives empty maps.
    pub fn from_raw(raw: RawValue) -> Self {
        Self::from_raw_reported(raw, &mut DecodeReport::new())
    }

    /// Reads `data.resolved` like [`from_raw`](Self::from_raw) and adds
    /// what the read tolerated to `report`: entries kept as
    /// [`Parsed::Unparsed`] or left out count as a dropped element of
    /// their type (`User`, `ResolvedMember`, `GuildRole`,
    /// `ResolvedChannel`, `Message`, `Attachment`), and what the parsers of
    /// the users, members, roles, messages and attachments tolerate is
    /// counted too (see [`decode`](crate::decode)).
    pub fn from_raw_reported(raw: RawValue, report: &mut DecodeReport) -> Self {
        let mut reader = Reader::default();
        let resolved = Self::read(
            &mut reader,
            Field::new("Interaction", "resolved", Some(&raw)),
        );
        reader.finish(report);
        resolved
    }

    /// Reads `field`, counting what could not be read in `reader`.
    pub(super) fn read(reader: &mut Reader, field: Field<'_>) -> Self {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Resolved Data Structure": maps from snowflake strings to
        // objects under `users`, `members`, `roles`, `channels`,
        // `messages` and `attachments`; all optional.
        let fields = match field.value() {
            None => return Self::default(),
            Some(raw) => match Fields::of(raw, "ResolvedData") {
                Some(fields) => fields,
                None => {
                    reader.skip(&field);
                    return Self::default();
                }
            },
        };
        Self {
            guild_id: None,
            users: reader.entries(fields.take("users"), "User"),
            members: reader.map(
                fields.take("members"),
                "ResolvedMember",
                ResolvedMember::read,
            ),
            roles: reader.entries(fields.take("roles"), "GuildRole"),
            channels: reader.map(
                fields.take("channels"),
                "ResolvedChannel",
                ResolvedChannel::read,
            ),
            messages: reader.entries(fields.take("messages"), "Message"),
            attachments: reader.entries(fields.take("attachments"), "Attachment"),
        }
    }

    /// The number of entries that could not be read.
    pub fn unparsed_entries(&self) -> usize {
        fn count<K, T>(map: &BTreeMap<K, Parsed<T>>) -> usize {
            map.values().filter(|entry| entry.is_unparsed()).count()
        }
        count(&self.users)
            + count(&self.members)
            + count(&self.roles)
            + count(&self.channels)
            + count(&self.messages)
            + count(&self.attachments)
    }

    /// Whether Discord sent no objects.
    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
            && self.members.is_empty()
            && self.roles.is_empty()
            && self.channels.is_empty()
            && self.messages.is_empty()
            && self.attachments.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Degradation;

    fn raw(json: &str) -> RawValue {
        serde_json::from_str(json).unwrap()
    }

    /// Reads `value` as the `resolved` field of command data.
    fn read(reader: &mut Reader, value: Option<RawValue>) -> ResolvedData {
        ResolvedData::read(
            reader,
            Field::new("CommandData", "resolved", value.as_ref()),
        )
    }

    // The shapes follow the examples in developers/interactions/
    // application-commands.mdx ("Example Interaction" of a USER option)
    // and the partial channel and member rules of "Resolved Data
    // Structure".
    const RESOLVED: &str = r#"{
        "users": {"53908232506183680": {"id": "53908232506183680", "username": "mason",
            "avatar": "a_d5efa99b3eeaa7dd43acca82f5692432", "discriminator": "1337",
            "public_flags": 131141}},
        "members": {"53908232506183680": {"avatar": null, "communication_disabled_until": null,
            "deaf": false, "flags": 0, "joined_at": "2017-03-13T19:19:14.040000+00:00",
            "mute": false, "nick": null, "pending": false, "permissions": "246997699136",
            "premium_since": null, "roles": ["290926798626357999"]}},
        "roles": {"290926798626357999": {"id": "290926798626357999", "name": "Mods",
            "color": 0, "colors": {"primary_color": 0, "secondary_color": null,
            "tertiary_color": null}, "hoist": false, "icon": null, "unicode_emoji": null,
            "position": 3, "permissions": "8", "managed": false, "mentionable": true,
            "flags": 0}},
        "channels": {"41771983423143937": {"id": "41771983423143937", "name": "general",
            "type": 0, "permissions": "2147483647", "guild_id": "41771983423143936",
            "parent_id": null, "nsfw": false, "rate_limit_per_user": 0, "flags": 0,
            "topic": "Talk here", "position": 1, "last_message_id": null}},
        "attachments": {"1101911213248512000": {"id": "1101911213248512000",
            "filename": "notes.txt", "size": 12, "url": "https://cdn.discordapp.com/x",
            "proxy_url": "https://media.discordapp.net/x", "content_type": "text/plain"}}
    }"#;

    #[test]
    fn reads_every_kind_of_entry() {
        let mut reader = Reader::default();
        let resolved = read(&mut reader, Some(raw(RESOLVED)));
        assert_eq!(reader.unparsed, 0);
        assert_eq!(resolved.unparsed_entries(), 0);
        let user_id: UserId = "53908232506183680".parse().unwrap();
        assert_eq!(resolved.users[&user_id].value().unwrap().username, "mason");
        let member = resolved.members[&user_id].value().unwrap();
        assert_eq!(
            member.permissions,
            Some(Permissions::from_bits_retain(246_997_699_136))
        );
        assert_eq!(member.member.roles.len(), 1);
        let role = resolved.roles.values().next().unwrap().value().unwrap();
        assert_eq!(role.name, "Mods");
        let channel = resolved.channels.values().next().unwrap().value().unwrap();
        assert_eq!(channel.name, "general");
        assert_eq!(channel.kind, ChannelType::GuildText);
        assert_eq!(channel.topic.as_deref(), Some("Talk here"));
        assert_eq!(channel.parent_id, None);
        let file = resolved.attachments.values().next().unwrap();
        assert_eq!(file.value().unwrap().filename, "notes.txt");
        assert!(resolved.messages.is_empty());
        assert!(!resolved.is_empty());
    }

    #[test]
    fn a_guest_member_is_read_without_a_join_time() {
        // discord: developers/resources/guild.mdx, "Guild Member
        // Structure": `joined_at` is `?ISO8601 timestamp`, `null` for a
        // member invited as a guest.
        let guest = RESOLVED.replace(
            r#""joined_at": "2017-03-13T19:19:14.040000+00:00""#,
            r#""joined_at": null"#,
        );
        assert_ne!(guest, RESOLVED);
        let mut reader = Reader::default();
        let resolved = read(&mut reader, Some(raw(&guest)));
        assert_eq!(reader.unparsed, 0);
        let user_id: UserId = "53908232506183680".parse().unwrap();
        let member = resolved.members[&user_id].value().unwrap();
        assert_eq!(member.member.joined_at, None);
    }

    #[test]
    fn a_member_is_read_without_pending() {
        // discord: developers/resources/guild.mdx, "Guild Member
        // Structure": `pending?`, left out outside GUILD_ events.
        let member = RESOLVED.replace(r#""pending": false, "#, "");
        assert_ne!(member, RESOLVED);
        let mut reader = Reader::default();
        let resolved = read(&mut reader, Some(raw(&member)));
        assert_eq!(reader.unparsed, 0);
        let user_id: UserId = "53908232506183680".parse().unwrap();
        let member = resolved.members[&user_id].value().unwrap();
        assert_eq!(member.member.pending, None);
    }

    #[test]
    fn a_malformed_entry_is_kept_raw_and_the_rest_is_read() {
        let mut reader = Reader::default();
        let resolved = read(
            &mut reader,
            Some(raw(r#"{
                "users": {"1": {"id": "1", "username": "ada", "discriminator": "0"},
                          "2": {"id": "2", "username": ["ada"]}, "not-an-id": {}},
                "messages": {"3": {"id": "3", "content": 7}},
                "channels": {"4": {"name": "no id"},
                             "5": {"id": "5", "type": 0, "position": "first"}},
                "roles": []
            }"#)),
        );
        // `users.2`, `users.not-an-id`, `messages.3`, `channels.4`,
        // `channels.5.position` and `roles`.
        let mut report = DecodeReport::new();
        assert_eq!(reader.finish(&mut report), 6);
        let dropped = |type_name| Degradation::DroppedElement { type_name };
        let missing = |type_name, field| Degradation::MissingField { type_name, field };
        assert_eq!(report.count(dropped("User")), 2);
        assert_eq!(report.count(dropped("Message")), 1);
        assert_eq!(report.count(dropped("ResolvedChannel")), 1);
        assert_eq!(report.count(missing("ResolvedChannel", "position")), 1);
        assert_eq!(report.count(missing("ResolvedData", "roles")), 1);
        assert_eq!(report.total(), 6, "{report:?}");
        assert_eq!(resolved.unparsed_entries(), 3);
        assert!(resolved.users[&"1".parse().unwrap()].value().is_some());
        let odd = &resolved.users[&"2".parse().unwrap()];
        assert!(odd.unparsed().unwrap().get("username").is_some());
        assert!(resolved.messages[&"3".parse().unwrap()].is_unparsed());
        assert!(resolved.channels[&"4".parse().unwrap()].is_unparsed());
        let channel = resolved.channels[&"5".parse().unwrap()].value().unwrap();
        assert_eq!(channel.position, None);
        assert!(resolved.roles.is_empty());
    }

    #[test]
    fn anything_but_an_object_reads_as_empty() {
        let mut reader = Reader::default();
        assert!(read(&mut reader, Some(RawValue::Int(1))).is_empty());
        assert_eq!(reader.unparsed, 1);
        assert!(read(&mut reader, None).is_empty());
        assert_eq!(reader.unparsed, 1);
    }
}
