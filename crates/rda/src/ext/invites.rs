//! Invite builders from [`ChannelIdExt`](super::ChannelIdExt) and
//! [`GuildIdExt`](super::GuildIdExt): creating and deleting invites.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::CreateGuildInviteRequest;
use rda_http::client::Http;
use rda_model::id::ChannelId;
use rda_model::invite::{GuildInvite, Invite};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::Gate;
use crate::error::{Error, Result};

// discord: developers/resources/channel.mdx, "Create Channel Invite":
// `max_uses` is 0 (unlimited) to 100.
const MAX_USES: u32 = 100;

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
            reason: None,
        }
    }

    /// How long the invite works, in whole seconds; [`Duration::ZERO`]
    /// for an invite that never expires. Discord's default is 24 hours,
    /// and its documentation gives 7 days as the longest.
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

    /// Whether the invite grants only temporary membership: members who
    /// joined with it are kicked when they disconnect, unless they were
    /// given a role.
    pub fn temporary(mut self, temporary: bool) -> Self {
        self.temporary = Some(temporary);
        self
    }

    /// Whether to always create a new invite. Without it Discord may
    /// return an existing invite with the same settings; set it when
    /// handing out many one-time invites.
    pub fn unique(mut self, unique: bool) -> Self {
        self.unique = Some(unique);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateInvite")
            .field("channel", &self.channel)
            .field("max_age", &self.max_age)
            .field("max_uses", &self.max_uses)
            .field("temporary", &self.temporary)
            .field("unique", &self.unique)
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
    /// A user error, before anything is sent, for more than 100 uses; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Create Instant Invite in the channel; otherwise when Discord rejects
    /// it, for example for a `max_age` that is too long or a channel that
    /// is not in a guild.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.max_uses.is_some_and(|uses| uses > MAX_USES) {
                return Err(Error::user(
                    "An invite can be limited to at most 100 uses; use 0 for no limit.",
                ));
            }
            // discord: developers/resources/channel.mdx, "Create Channel
            // Invite" (CREATE_INSTANT_INVITE, X-Audit-Log-Reason).
            let required = ChannelAction::Require(Permissions::CREATE_INSTANT_INVITE);
            self.gate.channel(self.channel, required)?;
            // The route needs a JSON body, `{}` when nothing is set.
            let mut body = CreateGuildInviteRequest::new();
            if let Some(max_age) = self.max_age {
                body = body.max_age(i64::try_from(max_age.as_secs()).unwrap_or(i64::MAX));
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

/// The code of `invite`, an invite code or link (such as
/// `https://discord.gg/abc`): for a link, the last part of its path, up
/// to a `?` or `#`; empty for a link without a path.
fn invite_code(invite: &str) -> &str {
    let invite = invite.trim();
    let invite = invite.split(['?', '#']).next().unwrap_or_default();
    let invite = invite
        .strip_prefix("https://")
        .or_else(|| invite.strip_prefix("http://"))
        .unwrap_or(invite);
    match invite.split_once('/') {
        // `host/path`: the code is the path's last part.
        Some((_, path)) => path
            .rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or_default(),
        None => invite,
    }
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
    /// A user error, before anything is sent, for an empty code or link;
    /// otherwise when Discord rejects it, for example for an unknown code
    /// or missing permissions.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let code = invite_code(&self.code);
            if code.is_empty() {
                return Err(Error::user("An invite code cannot be empty."));
            }
            // discord: developers/resources/invite.mdx, "Delete Invite"
            // (MANAGE_CHANNELS on its channel or MANAGE_GUILD,
            // X-Audit-Log-Reason).
            let mut request = self.http.api().invite_revoke(code);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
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
        assert_eq!(invite_code("abc"), "abc");
        assert_eq!(invite_code(" https://discord.gg/abc "), "abc");
        assert_eq!(
            invite_code("https://discord.com/invite/abc/?event=1"),
            "abc"
        );
        assert_eq!(invite_code("discord.gg/abc#top"), "abc");
        assert_eq!(invite_code(""), "");
        assert_eq!(invite_code("https://discord.gg/"), "");
    }
}
