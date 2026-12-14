//! Slash command options that name a Discord object: users, server
//! members, roles and attachments, read from the data Discord sends with
//! the interaction.
//!
//! An option of type USER, ROLE, MENTIONABLE or ATTACHMENT carries only an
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

use rda_model::command::OptionKind;
use rda_model::guild::{BasicGuildMember, GuildRole};
use rda_model::id::UserId;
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
}
