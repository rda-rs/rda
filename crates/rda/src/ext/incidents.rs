//! Pausing invites and direct messages during a raid, from
//! [`GuildIdExt::edit_incident_actions`](super::GuildIdExt::edit_incident_actions).

use std::collections::BTreeMap;
use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::GuildIncidentActionsRequest;
use rda_http::client::Http;
use rda_model::guild::GuildIncidentsData;
use rda_model::id::GuildId;
use rda_model::permissions::Permissions;
use rda_model::timestamp::Timestamp;

use super::Gate;
use crate::error::{Error, Result};

// discord: developers/resources/guild.mdx, "Modify Guild Incident Actions":
// at most 24 hours in the future.
const PAUSE_MAX: Duration = Duration::from_secs(24 * 60 * 60);

/// What happens to one of the two.
#[derive(Copy, Clone, Debug)]
enum Change {
    PauseFor(Duration),
    Resume,
}

/// A change to what a guild has paused, from
/// [`GuildIdExt::edit_incident_actions`](super::GuildIdExt::edit_incident_actions);
/// await it for what is paused afterwards. What is not named stays as it is.
#[must_use = "nothing is paused until it is awaited"]
pub struct EditIncidentActions {
    http: Http,
    gate: Gate,
    guild: GuildId,
    invites: Option<Change>,
    dms: Option<Change>,
}

impl EditIncidentActions {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            invites: None,
            dms: None,
        }
    }

    /// Lets nobody join with an invite for this long, at most 24 hours.
    pub fn pause_invites(mut self, duration: Duration) -> Self {
        self.invites = Some(Change::PauseFor(duration));
        self
    }

    /// Lets people join with invites again.
    pub fn resume_invites(mut self) -> Self {
        self.invites = Some(Change::Resume);
        self
    }

    /// Turns off direct messages between members through the guild for this
    /// long, at most 24 hours.
    pub fn pause_dms(mut self, duration: Duration) -> Self {
        self.dms = Some(Change::PauseFor(duration));
        self
    }

    /// Lets members send each other direct messages again.
    pub fn resume_dms(mut self) -> Self {
        self.dms = Some(Change::Resume);
        self
    }

    /// When a pause ends, `None` for the end of one.
    fn end(&self, change: Change) -> Result<Option<Timestamp>> {
        let Change::PauseFor(duration) = change else {
            return Ok(None);
        };
        if duration.is_zero() || duration > PAUSE_MAX {
            return Err(Error::user(
                "Invites and direct messages can be paused for up to 24 hours.",
            ));
        }
        let millis = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        let now = self.http.clock().wall().as_unix_millis();
        now.checked_add(millis)
            .and_then(Timestamp::from_unix_millis)
            .map(Some)
            .ok_or_else(|| Error::internal("the end of the pause is out of range"))
    }
}

impl fmt::Debug for EditIncidentActions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditIncidentActions")
            .field("guild", &self.guild)
            .field("invites", &self.invites)
            .field("dms", &self.dms)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditIncidentActions {
    type Output = Result<GuildIncidentsData>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change. Discord takes the state of both at once, so when
    /// only one is named, the guild is fetched first to keep the other.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when nothing is to be changed
    /// or a pause is zero or longer than 24 hours; a `MissingPermissions`
    /// user error when the preflight knows the bot lacks Manage Guild;
    /// otherwise when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.invites.is_none() && self.dms.is_none() {
                return Err(Error::user(
                    "Say what to pause or resume: invites, direct messages or both.",
                ));
            }
            let invites = self.invites.map(|change| self.end(change)).transpose()?;
            let dms = self.dms.map(|change| self.end(change)).transpose()?;
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            // Seen live (2026-12-22): a pause the body leaves out ends, which
            // the documentation does not say.
            let now = if invites.is_none() || dms.is_none() {
                let guild = self.http.api().get_guild(self.guild).await?;
                guild.incidents_data
            } else {
                None
            };
            let time = self.http.clock().wall().as_unix_millis();
            let kept = |until: Option<Timestamp>| until.filter(|t| t.as_unix_millis() > time);
            let now = now.as_ref();
            // The generated body cannot send the `null` that ends a pause.
            let body = BTreeMap::from([
                (
                    "invites_disabled_until",
                    invites.unwrap_or_else(|| kept(now?.invites_disabled_until)),
                ),
                (
                    "dms_disabled_until",
                    dms.unwrap_or_else(|| kept(now?.dms_disabled_until)),
                ),
            ]);
            let request = self
                .http
                .api()
                .update_guild_incident_actions(self.guild, GuildIncidentActionsRequest::new());
            Ok(request.json(&body).await?)
        })
    }
}
