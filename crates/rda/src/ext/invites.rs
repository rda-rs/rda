//! Invite builders from [`ChannelIdExt`](super::ChannelIdExt) and
//! [`GuildIdExt`](super::GuildIdExt): creating and deleting invites; and
//! looking an invite up with [`fetch_invite`].

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::CreateGuildInviteRequest;
use rda_http::client::Http;
use rda_model::id::{ApplicationId, ChannelId, RoleId, ScheduledEventId, UserId};
use rda_model::invite::{GuildInvite, Invite, InviteTargetType};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::utils::args::InviteCode;

use super::{AsHttp, Gate, whole_seconds};
use crate::error::{Error, Result};

/// The longest an invite may last.
const MAX_AGE: Duration = Duration::from_secs(604_800);

// discord: developers/resources/channel.mdx, "Create Channel Invite":
// `max_uses` is 0 (unlimited) to 100.
const MAX_USES: u32 = 100;
// The same section: `target_user_ids` has at most 1000 IDs.
const MAX_USERS: usize = 1000;

/// A new invite to a channel, from
/// [`ChannelIdExt::create_invite`](super::ChannelIdExt::create_invite);
/// await it for the invite (its link is `https://discord.gg/` and its
/// [`code`](GuildInvite::code)). Without settings it lasts 24 hours, can be
/// used any number of times and may be an existing invite with the same
/// settings.
#[must_use = "no invite is created until it is awaited"]
pub struct CreateInvite {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    max_age: Option<Duration>,
    max_uses: Option<u32>,
    temporary: Option<bool>,
    unique: Option<bool>,
    users: Vec<UserId>,
    roles: Vec<RoleId>,
    target: Option<Target>,
    reason: Option<String>,
}

impl CreateInvite {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            max_age: None,
            max_uses: None,
            temporary: None,
            unique: None,
            users: Vec::new(),
            roles: Vec::new(),
            target: None,
            reason: None,
        }
    }

    /// How long the invite works, in whole seconds; [`Duration::ZERO`]
    /// for an invite that never expires. Discord's default is 24 hours,
    /// and 7 days the longest; a longer time fails before sending.
    pub fn max_age(mut self, max_age: Duration) -> Self {
        self.max_age = Some(max_age);
        self
    }

    /// How many times the invite can be used, at most 100; 0 (the
    /// default) for no limit.
    pub fn max_uses(mut self, max_uses: u32) -> Self {
        self.max_uses = Some(max_uses);
        self
    }

    /// Grants only temporary membership: members who joined with the invite
    /// are kicked when they disconnect, unless they were given a role.
    pub fn temporary(self) -> Self {
        self.temporary_if(true)
    }

    /// Grants [temporary membership](Self::temporary) if `condition` is true,
    /// and a lasting one (the default) if it is false.
    pub fn temporary_if(mut self, condition: bool) -> Self {
        self.temporary = Some(condition);
        self
    }

    /// Always creates a new invite. Without this Discord may return an
    /// existing invite with the same settings; use it to hand out many
    /// one-time invites.
    pub fn unique(self) -> Self {
        self.unique_if(true)
    }

    /// Always creates a [new invite](Self::unique) if `condition` is true,
    /// and lets Discord return an existing one (the default) if it is false.
    pub fn unique_if(mut self, condition: bool) -> Self {
        self.unique = Some(condition);
        self
    }

    /// Only these users can see and accept the invite, up to 1000. Change
    /// the list later with [`invite_users`](super::invite_users), which
    /// also takes more.
    pub fn only_users(mut self, users: impl IntoIterator<Item = UserId>) -> Self {
        self.users.extend(users);
        self
    }

    /// Gives this role to everyone who joins with the invite; call it again
    /// for more roles. The bot needs the Manage Roles permission and can
    /// only give roles with permissions it has itself.
    pub fn role(mut self, role: RoleId) -> Self {
        self.roles.push(role);
        self
    }

    /// Makes an invite to a voice channel that opens the Activity
    /// `application` there, for whoever accepts it. The application must be
    /// an Activity. Overrides an earlier [`stream_of`](Self::stream_of).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, voice: rda::model::id::ChannelId, activity: rda::model::id::ApplicationId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let invite = voice.create_invite(&ctx).activity(activity).await?;
    /// ctx.reply(format!("https://discord.gg/{}", invite.code)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Create Channel Invite"
    // (target_type 2 needs target_application_id, with the EMBEDDED flag;
    // target_type 1 needs target_user_id, who must be streaming).
    pub fn activity(mut self, application: ApplicationId) -> Self {
        self.target = Some(Target::Activity(application));
        self
    }

    /// Makes an invite to a voice channel that opens the stream of `user`,
    /// who must be streaming in it. Overrides an earlier
    /// [`activity`](Self::activity).
    pub fn stream_of(mut self, user: impl Into<UserId>) -> Self {
        self.target = Some(Target::Stream(user.into()));
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

/// What an invite to a voice channel opens.
#[derive(Clone, Copy, Debug)]
enum Target {
    Activity(ApplicationId),
    Stream(UserId),
}

impl fmt::Debug for CreateInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateInvite")
            .field("channel", &self.channel)
            .field("max_age", &self.max_age)
            .field("max_uses", &self.max_uses)
            .field("temporary", &self.temporary)
            .field("unique", &self.unique)
            .field("users", &self.users.len())
            .field("roles", &self.roles)
            .field("target", &self.target)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateInvite {
    type Output = Result<GuildInvite>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the invite.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for more than 100 uses, more
    /// than 1000 users or a `max_age` over 7 days; a `MissingPermissions`
    /// user error when the preflight knows the bot lacks Create Instant
    /// Invite in the channel, or Manage Roles for an invite that gives
    /// roles; otherwise when Discord rejects it, for example for a channel
    /// that is not in a guild.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.max_uses.is_some_and(|uses| uses > MAX_USES) {
                return Err(Error::user(
                    "An invite can be limited to at most 100 uses; use 0 for no limit.",
                ));
            }
            if self.users.len() > MAX_USERS {
                return Err(Error::user(
                    "An invite is made for at most 1000 users; add the others with `invite_users`.",
                ));
            }
            // discord: developers/resources/channel.mdx, "Create Channel
            // Invite" (CREATE_INSTANT_INVITE, MANAGE_ROLES for `role_ids`,
            // X-Audit-Log-Reason).
            let mut required = Permissions::CREATE_INSTANT_INVITE;
            if !self.roles.is_empty() {
                required |= Permissions::MANAGE_ROLES;
            }
            let required = ChannelAction::Require(required);
            self.gate.channel(self.channel, required)?;
            // The route needs a JSON body, `{}` when nothing is set.
            let mut body = CreateGuildInviteRequest::new();
            if let Some(max_age) = self.max_age {
                // discord: developers/resources/channel.mdx, "Create Channel
                // Invite": between 0 and 604800 (7 days).
                if max_age > MAX_AGE {
                    return Err(Error::user(
                        "An invite lasts at most 7 days; use 0 for one that never expires.",
                    ));
                }
                body = body.max_age(whole_seconds(max_age));
            }
            if let Some(max_uses) = self.max_uses {
                body = body.max_uses(max_uses.into());
            }
            if let Some(temporary) = self.temporary {
                body = body.temporary(temporary);
            }
            if let Some(unique) = self.unique {
                body = body.unique(unique);
            }
            if !self.users.is_empty() {
                body = body.target_user_ids(self.users);
            }
            if !self.roles.is_empty() {
                body = body.role_ids(self.roles);
            }
            body = match self.target {
                Some(Target::Activity(application)) => body
                    .target_type(InviteTargetType::EmbeddedApplication)
                    .target_application_id(application),
                Some(Target::Stream(user)) => body
                    .target_type(InviteTargetType::Stream)
                    .target_user_id(user),
                None => body,
            };
            let mut request = self
                .http
                .api()
                .create_channel_invite(self.channel, body.into());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            match request.await? {
                Invite::Guild(invite) => Ok(invite),
                // A channel invite always leads to a guild.
                other => Err(Error::internal(format!(
                    "Discord answered a channel invite with a non-guild invite: {other:?}"
                ))),
            }
        })
    }
}

/// The code of `invite`, an invite code or link (see [`InviteCode::parse`]
/// for the accepted forms).
///
/// # Errors
///
/// A user error for text that is neither, so a typo fails before anything
/// is sent.
pub(super) fn invite_code(invite: &str) -> Result<InviteCode> {
    InviteCode::parse(invite).ok_or_else(|| {
        Error::user(format!(
            "`{}` is not an invite code or invite link (such as `https://discord.gg/abc`).",
            invite.trim()
        ))
    })
}

/// An invite deletion, from
/// [`GuildIdExt::delete_invite`](super::GuildIdExt::delete_invite); await
/// it for the deleted invite.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteInvite {
    http: Http,
    code: String,
    reason: Option<String>,
}

impl DeleteInvite {
    pub(super) fn new(http: Http, code: String) -> Self {
        Self {
            http,
            code,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteInvite")
            .field("code", &self.code)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteInvite {
    type Output = Result<Invite>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the invite.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for text that is not an
    /// invite code or link;
    /// otherwise when Discord rejects it, for example for an unknown code
    /// or missing permissions.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let code = invite_code(&self.code)?;
            // discord: developers/resources/invite.mdx, "Delete Invite"
            // (MANAGE_CHANNELS on its channel or MANAGE_GUILD,
            // X-Audit-Log-Reason).
            let mut request = self.http.api().invite_revoke(code.as_str());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// Looks up the invite `invite`, a code (`abc`) or a link
/// (`https://discord.gg/abc`, `https://discord.com/invite/abc`): where it
/// leads, who made it and when it expires. Any invite can be looked up,
/// even to a guild the bot is not in; it needs no permission. Ask for
/// member counts or a scheduled event on the returned [`FetchInvite`],
/// then await it.
///
/// The expiration time (`expires_at`) is always included; the
/// `with_expiration` query parameter of older API versions is no longer
/// needed.
///
/// Lower-level equivalent: [`Api::invite_resolve`](rda_http::client::Api::invite_resolve).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::ext::fetch_invite;
/// use rda::model::invite::Invite;
///
/// let invite = fetch_invite(&ctx, "https://discord.gg/abc").with_counts().await?;
/// if let Invite::Guild(invite) = invite {
///     let members = invite.approximate_member_count.unwrap_or(0);
///     println!("The invite leads to a guild of about {members} members.");
/// }
/// # Ok(()) }
/// ```
// discord: developers/resources/invite.mdx, "Get Invite" (query
// `with_counts` and `guild_scheduled_event_id`; no permission listed);
// discord-api-types rest/v10/invite.ts (`with_expiration` deprecated:
// the expiration is always returned).
pub fn fetch_invite(via: &impl AsHttp, invite: impl Into<String>) -> FetchInvite {
    FetchInvite {
        http: via.as_http().clone(),
        code: invite.into(),
        with_counts: false,
        scheduled_event: None,
    }
}

/// An invite lookup from [`fetch_invite`]; await it for the [`Invite`].
#[must_use = "nothing is fetched until it is awaited"]
pub struct FetchInvite {
    http: Http,
    code: String,
    with_counts: bool,
    scheduled_event: Option<ScheduledEventId>,
}

impl FetchInvite {
    /// Includes the approximate member and online counts of the guild
    /// the invite leads to (`approximate_member_count`,
    /// `approximate_presence_count`).
    pub fn with_counts(mut self) -> Self {
        self.with_counts = true;
        self
    }

    /// Includes the guild scheduled event `event` with the invite, as a
    /// link to the event would show it.
    pub fn scheduled_event(mut self, event: ScheduledEventId) -> Self {
        self.scheduled_event = Some(event);
        self
    }
}

impl fmt::Debug for FetchInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchInvite")
            .field("code", &self.code)
            .field("with_counts", &self.with_counts)
            .field("scheduled_event", &self.scheduled_event)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for FetchInvite {
    type Output = Result<Invite>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the invite.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for text that is not an
    /// invite code or link;
    /// otherwise when Discord rejects it: `404` (error code 10006) for an
    /// unknown or expired invite.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let code = invite_code(&self.code)?;
            let mut request = self.http.api().invite_resolve(code.as_str());
            if self.with_counts {
                request = request.with_counts(true);
            }
            if let Some(event) = self.scheduled_event {
                request = request.guild_scheduled_event_id(event);
            }
            Ok(request.await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::invite_code;

    #[test]
    fn invite_codes_are_taken_from_codes_and_links() {
        assert_eq!(invite_code("abc").unwrap().as_str(), "abc");
        assert_eq!(
            invite_code(" https://discord.gg/abc ").unwrap().as_str(),
            "abc"
        );
        assert_eq!(
            invite_code("https://discord.com/invite/abc/?event=1")
                .unwrap()
                .as_str(),
            "abc"
        );
        assert_eq!(invite_code("discord.gg/abc#top").unwrap().as_str(), "abc");
        for text in ["", "https://discord.gg/", "https://example.com/abc"] {
            let error = invite_code(text).unwrap_err();
            assert!(error.to_string().contains("not an invite code"), "{error}");
        }
    }
}
