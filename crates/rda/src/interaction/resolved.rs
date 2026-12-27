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
//! | [`UserOrMember`] | USER | the user, with the server membership if they have one |
//! | [`GuildRole`] | ROLE | the role |
//! | [`Mentionable`] | MENTIONABLE | a user, member or role |
//! | [`ResolvedChannel`] | CHANNEL | any channel |
//! | [`TextChannel`], [`VoiceChannel`], [`Thread`], [`ForumChannel`], [`CategoryChannel`] | CHANNEL, limited to that kind | the channel |
//! | [`Attachment`] | ATTACHMENT | the uploaded file |
//!
//! `Option<T>` of each makes the option optional. The ID types
//! ([`UserId`], [`RoleId`],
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
//!     // A member invited as a guest has no join time.
//!     let reply = match member.member.joined_at {
//!         Some(date) => format!("{} joined on {date}.", member.display_name()),
//!         None => format!("{} is a guest.", member.display_name()),
//!     };
//!     ctx.reply(reply).await?;
//!     Ok(())
//! }
//! # let _ = joined;
//! ```

use std::collections::BTreeMap;

use rda_http::builders::embed::EmbedAuthor;
use rda_model::cdn::CdnUrl;
use rda_model::channel::ChannelType;
use rda_model::command::{CommandOption, OptionKind};
use rda_model::guild::{BasicGuildMember, GuildRole};
use rda_model::id::{AttachmentId, ChannelId, GuildId, Id, MessageId, RoleId, UserId};
pub use rda_model::interaction::ResolvedChannel;
use rda_model::interaction::{Parsed, ResolvedData, ResolvedMember, SelectValue, SelectValueError};
use rda_model::message::{Attachment, Message};
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;
use rda_model::user::User;

use super::command::{OptionError, SlashOption};

/// The objects Discord sent with an interaction for the IDs in its
/// options (`data.resolved`), and whether it was used in a server.
///
/// [`SlashOption::from_resolved`] receives it, so an option type can turn
/// an ID into the object it names. Use the lookups ([`user`](Self::user),
/// [`role`](Self::role), ...) in your own [`SlashOption`]
/// implementations. An entry RDA could not read is
/// [`Parsed::Unparsed`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Resolved<'a> {
    data: Option<&'a ResolvedData>,
    in_guild: bool,
}

impl<'a> Resolved<'a> {
    /// The resolved data `data` (the interaction's `data.resolved`, `None`
    /// if it has none) of an interaction used in a server when `in_guild`
    /// is true.
    pub fn new(data: Option<&'a ResolvedData>, in_guild: bool) -> Self {
        Self { data, in_guild }
    }

    /// All resolved objects, if Discord sent any.
    pub fn data(&self) -> Option<&'a ResolvedData> {
        self.data
    }

    /// The user with ID `id`, if Discord sent it.
    pub fn user(&self, id: UserId) -> Option<&'a Parsed<User>> {
        self.data?.users.get(&id)
    }

    /// The server membership of the user with ID `id`, if Discord sent it.
    pub fn member(&self, id: UserId) -> Option<&'a Parsed<ResolvedMember>> {
        self.data?.members.get(&id)
    }

    /// The role with ID `id`, if Discord sent it.
    pub fn role(&self, id: RoleId) -> Option<&'a Parsed<GuildRole>> {
        self.data?.roles.get(&id)
    }

    /// The channel with ID `id`, if Discord sent it.
    pub fn channel(&self, id: ChannelId) -> Option<&'a Parsed<ResolvedChannel>> {
        self.data?.channels.get(&id)
    }

    /// The message with ID `id`, if Discord sent it.
    pub fn message(&self, id: MessageId) -> Option<&'a Parsed<Message>> {
        self.data?.messages.get(&id)
    }

    /// The attachment with ID `id`, if Discord sent it.
    pub fn attachment(&self, id: AttachmentId) -> Option<&'a Parsed<Attachment>> {
        self.data?.attachments.get(&id)
    }

    /// Whether the interaction was used in a server (it has a
    /// `guild_id`). Outside a server there is no member data.
    pub fn in_guild(&self) -> bool {
        self.in_guild
    }
}

/// The ID string an option value holds.
pub(crate) fn option_id(value: Option<&RawValue>) -> Result<&str, OptionError> {
    value
        .ok_or_else(|| OptionError::new("is missing"))?
        .as_str()
        .ok_or_else(|| OptionError::new("is not an ID"))
}

/// The ID an option value holds, typed.
fn typed_id<M>(value: Option<&RawValue>) -> Result<Id<M>, OptionError> {
    option_id(value)?
        .parse()
        .map_err(|_| OptionError::new("is not an ID"))
}

/// A copy of a resolved entry, or why it cannot be used.
fn read<T: Clone>(entry: Option<&Parsed<T>>, kind: &str) -> Result<T, OptionError> {
    match entry {
        Some(Parsed::Value(value)) => Ok(value.clone()),
        Some(Parsed::Unparsed(_)) => Err(OptionError::new(format!(
            "could not be read from the resolved `{kind}`"
        ))),
        None => Err(OptionError::new(format!(
            "has no resolved data in `{kind}`"
        ))),
    }
}

/// The entry of `map` the option `value` names.
fn named<M, T: Clone>(
    map: Option<&BTreeMap<Id<M>, Parsed<T>>>,
    value: Option<&RawValue>,
    kind: &str,
) -> Result<T, OptionError> {
    let id = typed_id(value)?;
    read(map.and_then(|map| map.get(&id)), kind)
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
        named(resolved.data.map(|data| &data.users), value, "users")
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
        named(resolved.data.map(|data| &data.roles), value, "roles")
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
        named(
            resolved.data.map(|data| &data.attachments),
            value,
            "attachments",
        )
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

/// Reads the membership and the user; the inherent methods of the same
/// names give the same answers.
impl rda_model::guild::MemberData for Member {
    fn id(&self) -> UserId {
        self.user.id
    }

    fn roles(&self) -> &[RoleId] {
        &self.member.roles
    }

    fn nick(&self) -> Option<&str> {
        self.member.nick.as_deref()
    }

    fn joined_at(&self) -> Option<rda_model::timestamp::Timestamp> {
        self.member.joined_at
    }

    fn communication_disabled_until(&self) -> Option<rda_model::timestamp::Timestamp> {
        self.member.communication_disabled_until
    }

    fn display_name(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(Member::display_name(self))
    }

    fn avatar(&self) -> Option<&rda_model::image_hash::ImageHash> {
        self.member.avatar.as_ref()
    }

    fn display_avatar_url(&self, guild: GuildId) -> CdnUrl {
        Member::display_avatar_url(self, guild)
    }

    fn premium_since(&self) -> Option<rda_model::timestamp::Timestamp> {
        self.member.premium_since
    }

    fn is_pending(&self) -> bool {
        self.member.pending.unwrap_or_default()
    }
}

impl rda_model::format::Mentionable for Member {
    fn to_mention(&self) -> rda_model::format::Mention {
        self.mention()
    }
}

impl Member {
    /// The member's user ID.
    pub fn id(&self) -> UserId {
        self.user.id
    }

    /// The member's mention, `<@id>`. Discord shows it with the member's
    /// server nickname.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::resolved::Member;
    /// use rda::prelude::*;
    ///
    /// /// Thanks a member
    /// #[command(guild_only)]
    /// async fn thank(ctx: Ctx, #[option(desc = "Who helped")] member: Member) -> Result {
    ///     ctx.reply(format!("Thank you, {}!", member.mention())).await?;
    ///     Ok(())
    /// }
    /// # let _ = thank;
    /// ```
    pub fn mention(&self) -> rda_model::format::Mention {
        self.user.id.mention()
    }

    /// The IDs of the member's roles, in no particular order. The
    /// `@everyone` role, which every member has, is not listed.
    pub fn roles(&self) -> &[RoleId] {
        &self.member.roles
    }

    /// Whether the member has role `role`. Always `false` for the
    /// `@everyone` role ([`GuildId::everyone_role`](rda_model::id::GuildId::everyone_role)),
    /// which Discord never lists although every member has it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// const VERIFIED: RoleId = RoleId::new(41771983423143937).unwrap();
    ///
    /// /// Says whether you are verified
    /// #[command(guild_only)]
    /// async fn verified(ctx: Ctx) -> Result {
    ///     let member = ctx.member()?;
    ///     let answer = if member.has_role(VERIFIED) { "Yes." } else { "Not yet." };
    ///     ctx.reply(answer).await?;
    ///     Ok(())
    /// }
    /// # let _ = verified;
    /// ```
    pub fn has_role(&self, role: RoleId) -> bool {
        self.member.roles.contains(&role)
    }

    /// Whether the member has all of `permissions` in the channel the
    /// interaction came from, overwrites included. Administrator counts
    /// as every permission.
    ///
    /// Reads [`permissions`](Self::permissions), which Discord sends only
    /// for members of an interaction: the member who used it
    /// ([`Ctx::member`](super::ctx::Ctx::member)) and members named by its
    /// options. When they are missing (a member of a prefix command, or
    /// one built by hand), the answer is `false`; check the permissions
    /// from the cache or over REST instead.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::resolved::Member;
    /// use rda::prelude::*;
    ///
    /// /// Tells whether a member can manage messages here
    /// #[command(guild_only)]
    /// async fn can_moderate(ctx: Ctx, member: Member) -> Result {
    ///     let can = member.has_permission(Permissions::MANAGE_MESSAGES);
    ///     ctx.reply(format!("{}: {can}", member.display_name())).await?;
    ///     Ok(())
    /// }
    /// # let _ = can_moderate;
    /// ```
    pub fn has_permission(&self, permissions: Permissions) -> bool {
        // discord: developers/topics/permissions.mdx, "Bitwise Permission
        // Flags": ADMINISTRATOR "allows all permissions and bypasses
        // channel permission overwrites".
        self.permissions.is_some_and(|granted| {
            granted.contains(Permissions::ADMINISTRATOR) || granted.contains(permissions)
        })
    }

    /// Whether the member is timed out at `now`: their timeout
    /// (`communication_disabled_until`) ends after it. A timed out member
    /// cannot send messages, react or speak until then.
    ///
    /// Pass the current time from the client's clock, usually
    /// `ctx.now()` (a [`Wall`](rda_base::time::Wall) time works too), so
    /// tests can control it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::resolved::Member;
    /// use rda::prelude::*;
    ///
    /// /// Tells whether a member is timed out
    /// #[command(guild_only)]
    /// async fn muted(ctx: Ctx, member: Member) -> Result {
    ///     let answer = if member.is_timed_out(ctx.now()) { "timed out" } else { "free" };
    ///     ctx.reply(format!("{} is {answer}.", member.display_name())).await?;
    ///     Ok(())
    /// }
    /// # let _ = muted;
    /// ```
    pub fn is_timed_out(&self, now: impl Into<rda_base::time::Wall>) -> bool {
        let now = now.into();
        self.member
            .communication_disabled_until
            .is_some_and(|until| until.as_unix_millis() > now.as_unix_millis())
    }

    /// The URL of the member's avatar in guild `guild`, or `None` if they
    /// have not set a server-specific avatar (see
    /// [`display_avatar_url`](Self::display_avatar_url)).
    ///
    /// The guild ID is a parameter because the member object does not
    /// carry it; pass the interaction's
    /// ([`Ctx::guild_id`](super::ctx::Ctx::guild_id)).
    pub fn avatar_url(&self, guild: GuildId) -> Option<CdnUrl> {
        let hash = self.member.avatar.as_ref()?;
        Some(CdnUrl::guild_member_avatar(guild, self.user.id, hash))
    }

    /// The URL of the avatar Discord shows for the member in guild
    /// `guild`: their server avatar, else their user avatar, else their
    /// default avatar.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::resolved::Member;
    /// use rda::prelude::*;
    ///
    /// /// Shows a member's avatar
    /// #[command(guild_only)]
    /// async fn avatar(ctx: Ctx, member: Member) -> Result {
    ///     let url = member.display_avatar_url(ctx.guild_id()?).size(512);
    ///     ctx.reply(url.to_string()).await?;
    ///     Ok(())
    /// }
    /// # let _ = avatar;
    /// ```
    pub fn display_avatar_url(&self, guild: GuildId) -> CdnUrl {
        self.avatar_url(guild)
            .unwrap_or_else(|| self.user.display_avatar_url())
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

    /// The member as the author of an embed in guild `guild`: their
    /// [`display_name`](Self::display_name) with their
    /// [`display_avatar_url`](Self::display_avatar_url) (server avatar
    /// first) as the icon, and no link.
    ///
    /// The plain conversion (`EmbedAuthor::from(&member)`, or passing
    /// `&member` to [`Embed::author`](rda_http::builders::Embed::author))
    /// cannot show a server avatar, because the member does not carry its
    /// guild ID; use this method when the member may have one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::resolved::Member;
    /// use rda::prelude::*;
    ///
    /// /// Quotes what a member said
    /// #[command(guild_only)]
    /// async fn quote(
    ///     ctx: Ctx,
    ///     #[option(desc = "Who said it")] member: Member,
    ///     #[option(desc = "What they said")] text: String,
    /// ) -> Result {
    ///     let author = member.embed_author(ctx.guild_id()?);
    ///     ctx.reply(Embed::new().author(author).description(text)).await?;
    ///     Ok(())
    /// }
    /// # let _ = quote;
    /// ```
    pub fn embed_author(&self, guild: GuildId) -> EmbedAuthor {
        EmbedAuthor::new(self.display_name().to_owned()).icon(self.display_avatar_url(guild))
    }

    /// The member named by `id`, if `resolved` holds both its user and
    /// its membership.
    pub(super) fn find(id: UserId, resolved: &Resolved<'_>) -> Result<Option<Self>, OptionError> {
        let (Some(user), Some(member)) = (resolved.user(id), resolved.member(id)) else {
            return Ok(None);
        };
        let member = read(Some(member), "members")?;
        Ok(Some(Self {
            user: read(Some(user), "users")?,
            member: member.member,
            permissions: member.permissions,
        }))
    }
}

/// The member as the author of an embed: their
/// [`display_name`](Member::display_name) (server nickname first) with
/// their user avatar, or default avatar, as the icon, and no link.
///
/// A server avatar is not used, since the member does not carry its
/// guild ID; [`Member::embed_author`] takes the guild and uses it.
///
/// # Examples
///
/// ```
/// use rda::builders::Embed;
/// use rda::interaction::resolved::Member;
///
/// fn welcome(member: &Member) -> Embed {
///     Embed::new().author(member).description("Welcome aboard!")
/// }
/// # let _ = welcome;
/// ```
impl From<&Member> for EmbedAuthor {
    fn from(member: &Member) -> Self {
        EmbedAuthor::new(member.display_name().to_owned()).icon(member.user.display_avatar_url())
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
        let id = typed_id(value)?;
        if !resolved.in_guild() {
            return Err(OptionError::outside_guild());
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Resolved Data Structure": a member is included only for users
        // who are members of the server; its user is always included too.
        Self::find(id, resolved)?.ok_or_else(|| {
            OptionError::unavailable("is not a member of this server.")
                .translated(crate::texts::OPTION_NOT_A_MEMBER)
        })
    }
}

/// The chosen member of a user select. A user who is not in the server is a
/// user error ("This user is not in this server.").
impl SelectValue for Member {
    fn from_select(value: &str, resolved: &ResolvedData) -> Result<Self, SelectValueError> {
        let id = value.parse().map_err(|_| SelectValueError::Invalid)?;
        Self::find(id, &Resolved::new(Some(resolved), true))
            .map_err(|_| SelectValueError::Unresolved)?
            .ok_or(SelectValueError::NotAMember)
    }
}

/// The chosen user of a user select, with their membership if they have one.
impl SelectValue for UserOrMember {
    fn from_select(value: &str, resolved: &ResolvedData) -> Result<Self, SelectValueError> {
        match Member::from_select(value, resolved) {
            Ok(member) => Ok(member.into()),
            Err(SelectValueError::NotAMember) => User::from_select(value, resolved).map(Self::user),
            Err(error) => Err(error),
        }
    }
}

/// The chosen user, member or role of a mentionable select.
impl SelectValue for Mentionable {
    fn from_select(value: &str, resolved: &ResolvedData) -> Result<Self, SelectValueError> {
        if let Ok(role) = GuildRole::from_select(value, resolved) {
            return Ok(Self::Role(role));
        }
        let chosen = UserOrMember::from_select(value, resolved)?;
        Ok(match chosen.member {
            Some(member) => Self::Member(Box::new(member)),
            None => Self::User(chosen.user),
        })
    }
}

/// A user named by a USER option, with their membership when they have one:
/// for a command such as `/ban` or `/whois`, which takes people who are not
/// in the server and wants the roles of those who are.
///
/// [`User`] alone does not say whether the user is a member, and
/// [`Member`] refuses everyone who is not one. In a prefix command it is a
/// mention, an ID of any user, or the name of a member.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// /// Shows when someone joined
/// #[command]
/// async fn joined(ctx: Ctx, #[option(desc = "Who")] user: UserOrMember) -> Result {
///     let since = user.member.as_ref().and_then(|member| member.joined_at());
///     let text = match since {
///         Some(since) => format!("{} joined {}.", user.mention(), since.relative()),
///         None => format!("{} is not in this server.", user.mention()),
///     };
///     ctx.reply(text).await?;
///     Ok(())
/// }
/// # let _ = joined;
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct UserOrMember {
    /// The user.
    pub user: User,
    /// Their membership of the server the command was used in; `None` for
    /// a user who is not in it, and outside a server.
    pub member: Option<Member>,
}

impl UserOrMember {
    /// `user`, who is not a member.
    pub(super) fn user(user: User) -> Self {
        Self { user, member: None }
    }

    /// The user's ID.
    pub fn id(&self) -> UserId {
        self.user.id
    }

    /// The user's mention, `<@id>`.
    pub fn mention(&self) -> rda_model::format::Mention {
        self.user.mention()
    }

    /// The name to show: a member's name in the server, else the user's
    /// display name, else their username.
    pub fn display_name(&self) -> &str {
        match &self.member {
            Some(member) => member.display_name(),
            None => self.user.display_name(),
        }
    }
}

impl From<Member> for UserOrMember {
    fn from(member: Member) -> Self {
        Self {
            user: member.user.clone(),
            member: Some(member),
        }
    }
}

impl SlashOption for UserOrMember {
    const KIND: OptionKind = OptionKind::User;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        let id = typed_id(value)?;
        if let Some(member) = Member::find(id, resolved)? {
            return Ok(member.into());
        }
        read(resolved.user(id), "users").map(Self::user)
    }
}

/// What a MENTIONABLE option named: a user (with their membership when
/// the command was used in a server and they are a member) or a role.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
// Matched right where it is read, never kept in a list, so a `Box` would
// only stand in the way.
#[allow(clippy::large_enum_variant)]
pub enum Mentionable {
    /// A user who is not a member of the server, or any user outside a
    /// server.
    User(User),
    /// A member of the server the command was used in.
    Member(Box<Member>),
    /// A role.
    Role(GuildRole),
}

impl Mentionable {
    /// The mention of the user, member or role: `<@id>` for a user or
    /// member, `<@&id>` for a role.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::resolved::Mentionable;
    /// use rda::prelude::*;
    ///
    /// /// Mentions a user or role in the reply
    /// #[command(guild_only)]
    /// async fn notify(ctx: Ctx, #[option(desc = "Who to notify")] target: Mentionable) -> Result {
    ///     ctx.reply(format!("{} has been notified.", target.mention())).await?;
    ///     Ok(())
    /// }
    /// # let _ = notify;
    /// ```
    pub fn mention(&self) -> rda_model::format::Mention {
        match self {
            Self::User(user) => user.mention(),
            Self::Member(member) => member.mention(),
            Self::Role(role) => role.mention(),
        }
    }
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
        let id: UserId = typed_id(value)?;
        if let Some(member) = Member::find(id, resolved)? {
            return Ok(Self::Member(Box::new(member)));
        }
        if let Some(user) = resolved.user(id) {
            return read(Some(user), "users").map(Self::User);
        }
        match resolved.role(id.cast()) {
            Some(role) => read(Some(role), "roles").map(Self::Role),
            None => Err(OptionError::new("has no resolved user or role")),
        }
    }
}

/// A channel named by a CHANNEL option, as Discord sends it with the
/// interaction: a partial channel, and the permissions the user who ran
/// the command has in it (see [`ResolvedChannel`]).
///
/// Discord offers every channel type for a parameter of this type. Take
/// [`TextChannel`], [`VoiceChannel`], [`Thread`] or [`ForumChannel`]
/// instead to offer only that kind, or limit the types with
/// `#[option(channel_types = [..])]`. Those four types set their channel
/// types themselves, so `#[command]` rejects `channel_types` on them.
impl SlashOption for ResolvedChannel {
    const KIND: OptionKind = OptionKind::Channel;

    fn from_value(_: Option<&RawValue>) -> Result<Self, OptionError> {
        Err(OptionError::new(NEEDS_RESOLVED))
    }

    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        named(resolved.data.map(|data| &data.channels), value, "channels")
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

        /// The chosen channel of a channel select, which should offer only
        /// [`TYPES`](Self::TYPES).
        impl SelectValue for $name {
            fn from_select(
                value: &str,
                resolved: &ResolvedData,
            ) -> Result<Self, SelectValueError> {
                let channel = ResolvedChannel::from_select(value, resolved)?;
                if Self::TYPES.contains(&channel.kind) {
                    Ok(Self(channel))
                } else {
                    Err(SelectValueError::Invalid)
                }
            }
        }
    )*};
}

/// A required channel option offering only `types`.
fn channel_option(name: &str, description: &str, types: &[ChannelType]) -> CommandOption {
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Structure": `channel_types` restricts
    // the channels shown.
    CommandOption::new(OptionKind::Channel, name, description)
        .required()
        .channel_types(types.iter().copied())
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
    /// A category named by a CHANNEL option: a group of channels, such as
    /// the one new tickets or temporary voice channels go into.
    CategoryChannel: "a category" => [GuildCategory];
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
    Err(crate::Error::user_text_with(
        crate::texts::OPTION_FILE_TYPE,
        &format!("`{name}` must be {list}."),
        vec![
            ("option", crate::texts::Value::Text(name.to_owned())),
            ("types", crate::texts::Value::Text(types.join(", "))),
        ],
    ))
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

/// The option types `#[option(types = [..])]` works on: [`Attachment`] and
/// `Option<Attachment>`.
///
/// The `types` list (file extensions such as `".png"`, or the groups
/// `"image"`, `"video"` and `"audio"`) is checked with
/// [`check_file_types`] before the command runs. The trait is sealed, so
/// it cannot be implemented outside this crate.
#[diagnostic::on_unimplemented(
    message = "`types` only works on `Attachment` and `Option<Attachment>` options, not `{Self}`",
    label = "not an attachment option"
)]
pub trait FileTypes: sealed::FileTypesImpl {}

/// The internal half of [`FileTypes`]: a public trait in a private
/// module, so other crates can only reach it through generated code.
pub(crate) mod sealed {
    /// Checks an option's file against a `types` list.
    #[diagnostic::on_unimplemented(
        message = "file types are for `Attachment`, `Option<Attachment>` and `Vec<Attachment>`, not `{Self}`",
        label = "not a file"
    )]
    pub trait FileTypesImpl {
        /// Runs `check_file_types` on the file, if there is one.
        ///
        /// # Errors
        ///
        /// As for `check_file_types`.
        fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()>;
    }
}

impl FileTypes for Attachment {}

impl sealed::FileTypesImpl for Attachment {
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()> {
        check_file_types(name, self, types)
    }
}

impl FileTypes for Vec<Attachment> {}

impl sealed::FileTypesImpl for Vec<Attachment> {
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()> {
        self.iter()
            .try_for_each(|file| check_file_types(name, file, types))
    }
}

impl FileTypes for Option<Attachment> {}

impl sealed::FileTypesImpl for Option<Attachment> {
    fn check_file_types(&self, name: &str, types: &[&str]) -> crate::Result<()> {
        self.as_ref()
            .map_or(Ok(()), |file| check_file_types(name, file, types))
    }
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson;

    use super::sealed::FileTypesImpl as _;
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

    fn data(with_member: bool) -> ResolvedData {
        let members = if with_member {
            format!(r#""members": {{"42": {MEMBER}}},"#)
        } else {
            String::new()
        };
        ResolvedData::from_raw(raw(&format!(
            r#"{{"users": {{"42": {USER}}}, {members} "roles": {{"7": {ROLE}}},
            "attachments": {{"9": {FILE}}}}}"#
        )))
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
    fn member_helpers_read_roles_permissions_timeout_and_avatar() {
        use rda_base::time::Wall;

        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let mut member = Member::from_resolved(Some(&id("42")), &resolved).unwrap();
        let (seven, eight) = (RoleId::new(7).unwrap(), RoleId::new(8).unwrap());
        assert_eq!(member.roles(), [seven]);
        assert!(member.has_role(seven) && !member.has_role(eight));
        // Administrator grants everything.
        assert!(member.has_permission(Permissions::BAN_MEMBERS | Permissions::MANAGE_ROLES));
        member.permissions = Some(Permissions::KICK_MEMBERS | Permissions::SEND_MESSAGES);
        assert!(member.has_permission(Permissions::KICK_MEMBERS));
        assert!(!member.has_permission(Permissions::KICK_MEMBERS | Permissions::BAN_MEMBERS));
        member.permissions = None;
        assert!(
            !member.has_permission(Permissions::empty()),
            "unknown permissions"
        );

        let until = rda_model::timestamp::Timestamp::from_unix_millis(10_000).unwrap();
        assert!(!member.is_timed_out(Wall::from_unix_millis(0)));
        member.member.communication_disabled_until = Some(until);
        assert!(member.is_timed_out(Wall::from_unix_millis(9_999)));
        // A context's `now()` is a `Timestamp`.
        let now = rda_model::timestamp::Timestamp::from_unix_millis(9_999).unwrap();
        assert!(member.is_timed_out(now));
        assert!(rda_model::guild::MemberData::is_timed_out(&member, now));
        assert!(
            !member.is_timed_out(Wall::from_unix_millis(10_000)),
            "ended"
        );

        let guild = GuildId::new(5).unwrap();
        assert!(member.avatar_url(guild).is_none());
        assert_eq!(
            member.display_avatar_url(guild).to_string(),
            member.user.display_avatar_url().to_string()
        );
        member.member.avatar = Some(rda_model::image_hash::ImageHash::parse("a1b2c3"));
        assert!(
            member
                .display_avatar_url(guild)
                .to_string()
                .contains("/guilds/5/users/42/avatars/a1b2c3")
        );
    }

    #[test]
    fn a_member_converts_into_an_embed_author() {
        use rda_http::api::RichEmbedAuthor;

        let data = data(true);
        let resolved = Resolved::new(Some(&data), true);
        let mut member = Member::from_resolved(Some(&id("42")), &resolved).unwrap();
        let json =
            |author: EmbedAuthor| serde_json::to_value(RichEmbedAuthor::from(author)).unwrap();

        let author = json(EmbedAuthor::from(&member));
        assert_eq!(author["name"], "Countess");
        assert_eq!(
            author["icon_url"],
            member.user.display_avatar_url().to_string()
        );
        assert!(author.get("url").is_none());

        // Without a nickname the user's display name is shown.
        member.member.nick = None;
        assert_eq!(json(EmbedAuthor::from(&member))["name"], "Ada");

        // With the guild, a server avatar wins.
        let guild = GuildId::new(5).unwrap();
        member.member.avatar = Some(rda_model::image_hash::ImageHash::parse("a1b2c3"));
        let author = json(member.embed_author(guild));
        assert_eq!(author["name"], "Ada");
        assert!(
            author["icon_url"]
                .as_str()
                .unwrap()
                .contains("/guilds/5/users/42/avatars/a1b2c3")
        );
        assert!(
            !json(EmbedAuthor::from(&member))["icon_url"]
                .as_str()
                .unwrap()
                .contains("/guilds/")
        );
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
        let data = ResolvedData::from_raw(raw(r#"{"channels": {
            "5": {"id": "5", "name": "general", "type": 0, "guild_id": "1",
                "permissions": "1024", "nsfw": false, "parent_id": null, "flags": 0,
                "rate_limit_per_user": 0, "topic": "Talk here", "position": 2,
                "last_message_id": null},
            "6": {"id": "6", "name": "Question", "type": 11, "guild_id": "1",
                "parent_id": "5", "permissions": "1024", "flags": 0,
                "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                    "archive_timestamp": "2026-01-01T00:00:00Z", "locked": true}}}}"#));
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
        // Normalized form sorts the set.
        assert_eq!(types(Thread::option("to", "Where")), "[10,11,12]");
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
