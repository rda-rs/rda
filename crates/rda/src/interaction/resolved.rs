//! Slash command options that name a Discord object: users, server
//! members, roles, channels and attachments, read from the data Discord sends with
//! the interaction.
//!
//! An option of type USER, ROLE, MENTIONABLE, CHANNEL or ATTACHMENT carries only an
//! ID. Discord sends the object itself next to it, in the interaction's
//! `resolved` data, so reading it makes no request and needs no cache.
//! Take one of these types as a `#[command]` parameter (or read it with
//! [`Options::get`](super::command::Options::get)) to get the object
//! instead of the ID:
//!
//! | Parameter type | Option type | Value |
//! |---|---|---|
//! | [`User`] | USER | the user |
//! | [`Member`] | USER | the user and their server membership |
//! | [`GuildRole`] | ROLE | the role |
//! | [`Mentionable`] | MENTIONABLE | a user, member or role |
//! | [`ResolvedChannel`] | CHANNEL | any channel |
//! | [`TextChannel`], [`VoiceChannel`], [`Thread`], [`ForumChannel`] | CHANNEL, limited to that kind | the channel |
//! | [`Attachment`] | ATTACHMENT | the uploaded file |
//!
//! `Option<T>` of each makes the option optional. The ID types
//! ([`UserId`], [`RoleId`](rda_model::id::RoleId),
//! ...) still work when only the ID is needed.
//!
//! This data is never written to the cache: a resolved member carries
//! the permissions of the user who ran the command, which would be wrong
//! for everyone else.
//!
//! # Examples
//!
//! ```no_run
//! use rda::interaction::resolved::Member;
//! use rda::prelude::*;
//!
//! /// Shows when a member joined
//! #[command]
//! async fn joined(ctx: Ctx, member: Member) -> Result {
//!     ctx.reply(format!("{} joined on {}.", member.display_name(), member.member.joined_at))
//!         .await?;
//!     Ok(())
//! }
//! # let _ = joined;
//! ```

use rda_model::channel::{ChannelType, ThreadMetadata};
use rda_model::command::{CommandOption, OptionKind};
use rda_model::guild::{BasicGuildMember, GuildRole};
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::message::Attachment;
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;
use rda_model::user::User;

use super::command::{OptionError, SlashOption};

/// The objects Discord sent with an interaction for the IDs in its
/// options (`data.resolved`), and whether it was used in a server.
///
/// [`SlashOption::from_resolved`] receives it, so an option type can turn
/// an ID into the object it names. Use [`get`](Self::get) in your own
/// [`SlashOption`] implementations.
#[derive(Clone, Copy, Debug, Default)]
pub struct Resolved<'a> {
    data: Option<&'a RawValue>,
    in_guild: bool,
}

impl<'a> Resolved<'a> {
    /// The resolved data `data` (the interaction's `data.resolved`
    /// object, `None` if it has none) of an interaction used in a server
    /// when `in_guild` is true.
    pub fn new(data: Option<&'a RawValue>, in_guild: bool) -> Self {
        Self { data, in_guild }
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Resolved Data Structure": maps from snowflake strings to objects
    // under `users`, `members`, `roles`, `channels`, `messages` and
    // `attachments`.
    /// The raw object with ID `id` in the map `kind` (`"users"`,
    /// `"members"`, `"roles"`, `"channels"` or `"attachments"`), if
    /// Discord sent it.
    pub fn get(&self, kind: &str, id: &str) -> Option<&'a RawValue> {
        self.data?.get(kind)?.get(id)
    }

    /// Whether the interaction was used in a server (it has a
    /// `guild_id`). Outside a server there is no member data.
    pub fn in_guild(&self) -> bool {
        self.in_guild
    }

    /// The raw object of `kind` named by the option `value` (an ID
    /// string).
    pub(crate) fn named(
        &self,
        value: Option<&RawValue>,
        kind: &str,
    ) -> Result<&'a RawValue, OptionError> {
        let id = option_id(value)?;
        self.get(kind, id)
            .ok_or_else(|| OptionError::new(format!("has no resolved data in `{kind}`")))
    }
}

/// The ID string an option value holds.
pub(crate) fn option_id(value: Option<&RawValue>) -> Result<&str, OptionError> {
    value
        .ok_or_else(|| OptionError::new("is missing"))?
        .as_str()
        .ok_or_else(|| OptionError::new("is not an ID"))
}

/// Converts a resolved object into the model type its use asks for.
macro_rules! read {
    ($raw:expr) => {
        $raw.clone()
            .into_typed()
            .map_err(|error| OptionError::new(format!("could not be read: {error}")))
    };
}

/// The message a value of a type that needs resolved data gets from
/// [`SlashOption::from_value`].
const NEEDS_RESOLVED: &str = "needs the interaction's resolved data; read it with `Options::get`";

/// A user, from a USER option (or a MENTIONABLE option that names a
/// user). Works everywhere, in servers and DMs.
impl SlashOption for User {
    const KIND: OptionKind = OptionKind::User;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        read!(resolved.named(value, "users")?)
    }
}

/// A role, from a ROLE option (or a MENTIONABLE option that names a
/// role).
impl SlashOption for GuildRole {
    const KIND: OptionKind = OptionKind::Role;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        read!(resolved.named(value, "roles")?)
    }
}

/// A file the user uploaded with the command, from an ATTACHMENT option.
/// Its `url` points at Discord's CDN; download it from there.
impl SlashOption for Attachment {
    const KIND: OptionKind = OptionKind::Attachment;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        read!(resolved.named(value, "attachments")?)
    }
}

/// A server member named by a USER option: the user together with their
/// membership in the server the command was used in.
///
/// As a required option outside a server, reading it fails with the
/// user error "This only works in a server."; a user who is not (or no
/// longer) a member of the server gives a user error saying so. As
/// `Option<Member>`, both cases read as `None`, so the command can fall
/// back to the [`User`].
///
/// Discord sends the membership without `user`, `deaf` and `mute`; the
/// user comes from the resolved users instead and the other two are not
/// available here (read them from the cache or over REST when needed).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Member {
    /// The user.
    pub user: User,
    /// The membership: nickname, roles, join date, timeout and so on.
    pub member: BasicGuildMember,
    /// The member's permissions in the channel the command was used in,
    /// overwrites included; `None` if Discord did not send them.
    pub permissions: Option<Permissions>,
}

impl Member {
    /// The member's user ID.
    pub fn id(&self) -> UserId {
        self.user.id
    }

    /// The name the server shows for the member: the server nickname,
    /// otherwise the user's display name, otherwise their username.
    pub fn display_name(&self) -> &str {
        self.member
            .nick
            .as_deref()
            .or(self.user.global_name.as_deref())
            .unwrap_or(&self.user.username)
    }

    /// The member named by `id`, if `resolved` holds both its user and
    /// its membership.
    fn find(id: &str, resolved: &Resolved<'_>) -> Result<Option<Self>, OptionError> {
        let (Some(user), Some(member)) = (resolved.get("users", id), resolved.get("members", id))
        else {
            return Ok(None);
        };
        // discord: developers/resources/guild.mdx, "Guild Member Object":
        // `permissions` is sent in the interaction object (resolved
        // members included) as a string of bits.
        let permissions = member
            .get("permissions")
            .and_then(RawValue::as_str)
            .and_then(|bits| bits.parse::<u128>().ok())
            .map(Permissions::from_bits_retain);
        Ok(Some(Self {
            user: read!(user)?,
            member: read!(member)?,
            permissions,
        }))
    }
}

impl SlashOption for Member {
    const KIND: OptionKind = OptionKind::User;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        let id = option_id(value)?;
        if !resolved.in_guild() {
            return Err(OptionError::outside_guild());
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Resolved Data Structure": a member is included only for users
        // who are members of the server; its user is always included too.
        Self::find(id, resolved)?
            .ok_or_else(|| OptionError::unavailable("is not a member of this server."))
    }
}

/// What a MENTIONABLE option named: a user (with their membership when
/// the command was used in a server and they are a member) or a role.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Mentionable {
    /// A user who is not a member of the server, or any user outside a
    /// server.
    User(User),
    /// A member of the server the command was used in.
    Member(Box<Member>),
    /// A role.
    Role(GuildRole),
}

impl SlashOption for Mentionable {
    const KIND: OptionKind = OptionKind::Mentionable;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        let id = option_id(value)?;
        if let Some(member) = Member::find(id, resolved)? {
            return Ok(Self::Member(Box::new(member)));
        }
        if let Some(user) = resolved.get("users", id) {
            return read!(user).map(Self::User);
        }
        match resolved.get("roles", id) {
            Some(role) => read!(role).map(Self::Role),
            None => Err(OptionError::new("has no resolved user or role")),
        }
    }
}

/// A channel named by a CHANNEL option, as Discord sends it with the
/// interaction: a partial channel with the fields below, and the
/// permissions the user who ran the command has in it.
///
/// Discord offers every channel type for a parameter of this type. Take
/// [`TextChannel`], [`VoiceChannel`], [`Thread`] or [`ForumChannel`]
/// instead to offer only that kind, or limit the types with
/// `#[option(channel_types = [..])]`.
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
    /// The permissions of the user who ran the command in this channel,
    /// overwrites included.
    pub permissions: Option<Permissions>,
    /// The channel's topic.
    pub topic: Option<String>,
    /// Whether the channel is age-restricted.
    pub nsfw: bool,
    /// The channel's sorting position in its category.
    pub position: Option<i64>,
    /// The slowmode delay in seconds (0 or `None`: none).
    pub rate_limit_per_user: Option<i64>,
    /// The channel's flags, as bits.
    pub flags: i64,
    /// The ID of the last message sent in the channel.
    pub last_message_id: Option<MessageId>,
    /// For a thread: whether it is archived or locked, and when it
    /// archives.
    pub thread_metadata: Option<ThreadMetadata>,
    /// The object as Discord sent it, for fields not listed here.
    pub raw: RawValue,
}

impl ResolvedChannel {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Resolved Data Structure": partial channels have only `id`, `name`,
    // `type`, `permissions`, `app_permissions`, `last_message_id`,
    // `last_pin_timestamp`, `nsfw`, `parent_id`, `guild_id`, `flags`,
    // `rate_limit_per_user`, `topic`, `position`, and for threads
    // `thread_metadata`.
    fn read(raw: &RawValue) -> Result<Self, OptionError> {
        fn id<M>(raw: &RawValue, key: &str) -> Option<rda_model::id::Id<M>> {
            raw.get(key)?.as_str()?.parse().ok()
        }
        let text = |key: &str| raw.get(key).and_then(RawValue::as_str).map(str::to_owned);
        let number = |key: &str| raw.get(key).and_then(RawValue::as_i64);
        let thread_metadata = match raw.get("thread_metadata") {
            Some(metadata) if !metadata.is_null() => Some(read!(metadata)?),
            _ => None,
        };
        Ok(Self {
            id: id(raw, "id").ok_or_else(|| OptionError::new("has a channel without an ID"))?,
            kind: ChannelType::from_value(number("type").unwrap_or(-1)),
            name: text("name").unwrap_or_default(),
            guild_id: id(raw, "guild_id"),
            parent_id: id(raw, "parent_id"),
            permissions: text("permissions")
                .and_then(|bits| bits.parse::<u128>().ok())
                .map(Permissions::from_bits_retain),
            topic: text("topic"),
            nsfw: matches!(raw.get("nsfw"), Some(RawValue::Bool(true))),
            position: number("position"),
            rate_limit_per_user: number("rate_limit_per_user"),
            flags: number("flags").unwrap_or(0),
            last_message_id: id(raw, "last_message_id"),
            thread_metadata,
            raw: raw.clone(),
        })
    }
}

impl SlashOption for ResolvedChannel {
    const KIND: OptionKind = OptionKind::Channel;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        Self::read(resolved.named(value, "channels")?)
    }
}

macro_rules! channel_kind {
    ($(
        $(#[$doc:meta])*
        $name:ident: $what:literal => [$($kind:ident),+];
    )*) => {$(
        $(#[$doc])*
        ///
        /// It derefs to the [`ResolvedChannel`].
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name(pub ResolvedChannel);

        impl $name {
            /// The channel types Discord offers for this parameter.
            pub const TYPES: &[ChannelType] = &[$(ChannelType::$kind),+];

            /// The channel.
            pub fn into_inner(self) -> ResolvedChannel {
                self.0
            }
        }

        impl std::ops::Deref for $name {
            type Target = ResolvedChannel;

            fn deref(&self) -> &ResolvedChannel {
                &self.0
            }
        }

        impl SlashOption for $name {
            const KIND: OptionKind = OptionKind::Channel;

            fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
                Err(OptionError::new(NEEDS_RESOLVED))
            }

            /// Fails with a mismatch if Discord sent another channel type:
            /// the registered command's `channel_types` are out of date.
            fn from_resolved(
                value: Option<&RawValue>,
                resolved: &Resolved<'_>,
            ) -> Result<Self, OptionError> {
                let channel = ResolvedChannel::from_resolved(value, resolved)?;
                if Self::TYPES.contains(&channel.kind) {
                    Ok(Self(channel))
                } else {
                    Err(OptionError::new(concat!("is not ", $what)))
                }
            }

            /// A channel option limited to [`TYPES`](Self::TYPES).
            fn option(name: &str, description: &str) -> CommandOption {
                channel_option(name, description, Self::TYPES)
            }
        }
    )*};
}

/// A required channel option offering only `types`.
fn channel_option(name: &str, description: &str, types: &[ChannelType]) -> CommandOption {
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Structure": `channel_types` restricts
    // the channels shown, as channel type numbers.
    #[expect(
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation,
        reason = "types are 0-16"
    )]
    let types = types.iter().map(|kind| kind.value() as u16);
    CommandOption::new(OptionKind::Channel, name, description)
        .required()
        .channel_types(types)
}

// discord: developers/resources/channel.mdx, "Channel Types".
channel_kind! {
    /// A text channel named by a CHANNEL option: a server text or
    /// announcement channel.
    TextChannel: "a text channel" => [GuildText, GuildAnnouncement];
    /// A voice channel named by a CHANNEL option: a voice or stage
    /// channel, both of which a bot can join.
    VoiceChannel: "a voice channel" => [GuildVoice, GuildStageVoice];
    /// A thread named by a CHANNEL option: a public, private or
    /// announcement thread.
    Thread: "a thread" => [PublicThread, PrivateThread, AnnouncementThread];
    /// A forum named by a CHANNEL option: a forum or media channel, whose
    /// posts are threads.
    ForumChannel: "a forum channel" => [GuildForum, GuildMedia];
}

/// Checks an uploaded file against the file types its option allows:
/// what `#[option(types = ["image", ".zip"])]` runs for an [`Attachment`]
/// parameter. Call it yourself for commands built without the macro,
/// with the types given to
/// [`CommandOption::file_types`](rda_model::command::CommandOption::file_types).
///
/// Discord already filters the file picker by `types`, but only by the
/// file name's extension and only in clients that know the filter, so
/// the bot checks again:
///
/// - a dot-prefixed extension (`.zip`) matches the end of the file name,
///   ignoring case;
/// - a group (`image`, `video`, `audio`) matches the media type Discord
///   detected for the file (`content_type`, such as `image/png`). Discord
///   documents the extensions of each group as subject to change, so they
///   are not listed here.
///
/// An empty `types` allows every file.
///
/// # Errors
///
/// A user [`Error`](crate::Error) naming the option `name` and the
/// allowed types ("`file` must be an image or a .zip file.") when the
/// file matches none of them.
pub fn check_file_types(name: &str, attachment: &Attachment, types: &[&str]) -> crate::Result<()> {
    if types.is_empty() || types.iter().any(|kind| file_type_matches(attachment, kind)) {
        return Ok(());
    }
    let mut allowed: Vec<String> = types
        .iter()
        .map(|kind| match *kind {
            "image" => "an image".to_owned(),
            "video" => "a video".to_owned(),
            "audio" => "an audio file".to_owned(),
            extension => format!("a {} file", extension.to_ascii_lowercase()),
        })
        .collect();
    let last = allowed.pop().unwrap_or_default();
    let list = if allowed.is_empty() {
        last
    } else {
        format!("{} or {last}", allowed.join(", "))
    };
    let mut error = OptionError::invalid(format!("must be {list}."));
    error.name = name.to_owned();
    Err(crate::Error::user(error.to_string()))
}

// discord: developers/reference.mdx, "File Type Filtering": extensions
// are case-insensitive; groups are `image`, `video` and `audio`.
fn file_type_matches(attachment: &Attachment, kind: &str) -> bool {
    if kind.starts_with('.') {
        let filename = attachment.filename.to_ascii_lowercase();
        return filename.ends_with(&kind.to_ascii_lowercase()) && filename.len() > kind.len();
    }
    attachment
        .content_type
        .as_deref()
        .and_then(|media| media.split('/').next())
        .is_some_and(|group| group.eq_ignore_ascii_case(kind))
}

/// The parameter types `#[option(types = [..])]` works on.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`types` only works on `Attachment` and `Option<Attachment>` options, not `{Self}`",
    label = "not an attachment option"
)]
pub trait FileTypes {
    /// Runs [`check_file_types`] on the file, if there is one.
    ///
    /// # Errors
    ///
    /// As for [`check_file_types`].
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()>;
}

impl FileTypes for Attachment {
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()> {
        check_file_types(name, self, types)
    }
}

impl FileTypes for Option<Attachment> {
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()> {
        self.as_ref()
            .map_or(Ok(()), |file| check_file_types(name, file, types))
    }
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson;

    use super::*;
    use crate::interaction::command::OptionErrorKind;

    fn raw(json: &str) -> RawValue {
        RawValue::from_json(&mut json.as_bytes().to_vec()).unwrap()
    }

    const USER: &str = r#"{"id": "42", "username": "ada", "discriminator": "0",
        "global_name": "Ada", "avatar": null}"#;
    const MEMBER: &str = r#"{"nick": "Countess", "roles": ["7"], "joined_at":
        "2026-01-01T00:00:00Z", "flags": 0, "pending": false, "permissions": "8"}"#;
    const ROLE: &str = r#"{"id": "7", "name": "Moderators", "color": 0, "colors":
        {"primary_color": 0}, "hoist": false, "position": 1, "permissions": "4",
        "managed": false, "mentionable": true, "flags": 0}"#;
    const FILE: &str = r#"{"id": "9", "filename": "report.pdf", "size": 1024,
        "url": "https://cdn.example/report.pdf", "proxy_url": "https://media.example/report.pdf",
        "content_type": "application/pdf"}"#;

    fn data(with_member: bool) -> RawValue {
        let members = if with_member {
            format!(r#""members": {{"42": {MEMBER}}},"#)
        } else {
            String::new()
        };
        raw(&format!(
            r#"{{"users": {{"42": {USER}}}, {members} "roles": {{"7": {ROLE}}},
            "attachments": {{"9": {FILE}}}}}"#
        ))
    }

    fn id(id: &str) -> RawValue {
        RawValue::String(id.into())
    }

    #[test]
    fn users_roles_and_attachments_come_from_the_resolved_data() {
        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let user = User::from_resolved(Some(&id("42")), &resolved).unwrap();
        assert_eq!(user.username.as_str(), "ada");
        let role = GuildRole::from_resolved(Some(&id("7")), &resolved).unwrap();
        assert_eq!(role.name.as_str(), "Moderators");
        let file = Attachment::from_resolved(Some(&id("9")), &resolved).unwrap();
        assert_eq!(file.filename.as_str(), "report.pdf");
        let missing = User::from_resolved(Some(&id("43")), &resolved).unwrap_err();
        assert_eq!(missing.kind, OptionErrorKind::Mismatch);
        let without = User::from_value(Some(&id("42"))).unwrap_err();
        assert!(without.what.contains("resolved data"));
    }

    #[test]
    fn a_member_merges_the_user_and_the_membership() {
        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let member = Member::from_resolved(Some(&id("42")), &resolved).unwrap();
        assert_eq!(member.id().get(), 42);
        assert_eq!(member.display_name(), "Countess");
        assert_eq!(member.member.roles.len(), 1);
        assert_eq!(member.permissions, Some(Permissions::ADMINISTRATOR));
    }

    #[test]
    fn a_member_is_absent_outside_a_server_or_for_non_members() {
        let data = data(true);
        let in_dm = Resolved::new(Some(&data), false);
        let error = Member::from_resolved(Some(&id("42")), &in_dm).unwrap_err();
        assert_eq!(error.kind, OptionErrorKind::OutsideGuild);
        assert_eq!(
            Option::<Member>::from_resolved(Some(&id("42")), &in_dm).unwrap(),
            None
        );

        let data = super::tests::data(false);
        let left = Resolved::new(Some(&data), true);
        let error = Member::from_resolved(Some(&id("42")), &left).unwrap_err();
        assert_eq!(error.kind, OptionErrorKind::Unavailable);
        assert_eq!(
            Option::<Member>::from_resolved(Some(&id("42")), &left).unwrap(),
            None
        );
    }

    #[test]
    fn a_mentionable_is_a_member_a_user_or_a_role() {
        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let member = Mentionable::from_resolved(Some(&id("42")), &resolved).unwrap();
        assert!(matches!(member, Mentionable::Member(_)));
        let role = Mentionable::from_resolved(Some(&id("7")), &resolved).unwrap();
        assert!(matches!(role, Mentionable::Role(role) if role.name.as_str() == "Moderators"));
        let data = super::tests::data(false);
        let no_member = Resolved::new(Some(&data), true);
        let user = Mentionable::from_resolved(Some(&id("42")), &no_member).unwrap();
        assert!(matches!(user, Mentionable::User(_)));
    }

    #[test]
    fn channels_are_read_from_the_partial_channel() {
        let data = raw(r#"{"channels": {
            "5": {"id": "5", "name": "general", "type": 0, "guild_id": "1",
                "permissions": "1024", "nsfw": false, "parent_id": null, "flags": 0,
                "rate_limit_per_user": 0, "topic": "Talk here", "position": 2,
                "last_message_id": null},
            "6": {"id": "6", "name": "Question", "type": 11, "guild_id": "1",
                "parent_id": "5", "permissions": "1024", "flags": 0,
                "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                    "archive_timestamp": "2026-01-01T00:00:00Z", "locked": true}}}}"#);
        let resolved = Resolved::new(Some(&data), true);
        let channel = ResolvedChannel::from_resolved(Some(&id("5")), &resolved).unwrap();
        assert_eq!(channel.name, "general");
        assert_eq!(channel.kind, ChannelType::GuildText);
        assert_eq!(channel.topic.as_deref(), Some("Talk here"));
        assert_eq!(channel.permissions, Some(Permissions::VIEW_CHANNEL));
        assert!(channel.thread_metadata.is_none());

        let text = TextChannel::from_resolved(Some(&id("5")), &resolved).unwrap();
        assert_eq!(text.id, channel.id);
        let error = VoiceChannel::from_resolved(Some(&id("5")), &resolved).unwrap_err();
        assert_eq!(error.kind, OptionErrorKind::Mismatch);
        assert_eq!(error.what, "is not a voice channel");

        let thread = Thread::from_resolved(Some(&id("6")), &resolved).unwrap();
        assert_eq!(thread.parent_id.map(|id| id.get()), Some(5));
        assert!(thread.thread_metadata.as_ref().unwrap().locked);
    }

    #[test]
    fn channel_kinds_limit_the_offered_channel_types() {
        use rda_model::command::CommandSpec;

        let types = |option: CommandOption| {
            CommandSpec::slash("x", "x")
                .option(option)
                .normalized()
                .as_value()
                .pointer("/options/0/channel_types")
                .map(ToString::to_string)
                .unwrap_or_default()
        };
        assert_eq!(types(TextChannel::option("to", "Where")), "[0,5]");
        assert_eq!(types(VoiceChannel::option("to", "Where")), "[2,13]");
        assert_eq!(types(Thread::option("to", "Where")), "[11,12,10]");
        assert_eq!(
            types(Option::<ForumChannel>::option("to", "Where")),
            "[15,16]"
        );
        // No limit: the empty list is left out.
        assert_eq!(types(ResolvedChannel::option("to", "Where")), "");
    }

    #[test]
    fn file_types_match_extensions_and_media_groups() {
        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let file = Attachment::from_resolved(Some(&id("9")), &resolved).unwrap();
        assert!(check_file_types("file", &file, &[]).is_ok());
        assert!(check_file_types("file", &file, &[".PDF"]).is_ok());
        assert!(check_file_types("file", &file, &["image", ".pdf"]).is_ok());
        let error = check_file_types("file", &file, &["image", "video", ".zip"]).unwrap_err();
        assert!(error.is_user());
        assert_eq!(
            error.to_string(),
            "`file` must be an image, a video or a .zip file."
        );
        let mut picture = file.clone();
        picture.content_type = Some("image/png".into());
        assert!(check_file_types("file", &picture, &["image"]).is_ok());
        assert!(
            None::<Attachment>
                .check_file_types("file", &["image"])
                .is_ok()
        );
    }
}
