//! Requests to join a guild, from [`GuildIdExt`](super::GuildIdExt):
//! listing, approving and rejecting them.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::ActionGuildJoinRequestRequest;
use rda_http::client::Http;
use rda_model::guild::{
    GuildJoinRequest, GuildJoinRequestApplicationStatus, GuildJoinRequestsList,
};
use rda_model::id::marker::GenericMarker;
use rda_model::id::{GuildId, Id};

use crate::error::{Error, Result};

// discord: discord-api-spec openapi.json, `get_guild_join_requests`
// (`limit` 1 to 100, `status` SUBMITTED by default) and
// `action_guild_join_request` (`rejection_reason` at most 160 characters).
// The API reference does not cover these endpoints and names no permission.
const PAGE_MAX: u64 = 100;
const REJECTION_MAX: usize = 160;

/// A page of join requests, from
/// [`GuildIdExt::fetch_join_requests`](super::GuildIdExt::fetch_join_requests);
/// await it for the requests.
#[must_use = "nothing is fetched until it is awaited"]
pub struct FetchJoinRequests {
    http: Http,
    guild: GuildId,
    status: Option<GuildJoinRequestApplicationStatus>,
    limit: Option<u64>,
    before: Option<Id<GenericMarker>>,
    after: Option<Id<GenericMarker>>,
}

impl FetchJoinRequests {
    pub(super) fn new(http: Http, guild: GuildId) -> Self {
        Self {
            http,
            guild,
            status: None,
            limit: None,
            before: None,
            after: None,
        }
    }

    /// Only requests with this status. Without it, those waiting for a
    /// decision (`Submitted`).
    pub fn status(mut self, status: GuildJoinRequestApplicationStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// How many requests to return, 1 to 100.
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Only requests made before the one with this ID.
    pub fn before(mut self, request: Id<GenericMarker>) -> Self {
        self.before = Some(request);
        self
    }

    /// Only requests made after the one with this ID.
    pub fn after(mut self, request: Id<GenericMarker>) -> Self {
        self.after = Some(request);
        self
    }
}

impl fmt::Debug for FetchJoinRequests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchJoinRequests")
            .field("guild", &self.guild)
            .field("status", &self.status)
            .field("limit", &self.limit)
            .field("before", &self.before)
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for FetchJoinRequests {
    type Output = Result<GuildJoinRequestsList>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the page.
    ///
    /// # Errors
    ///
    /// A user error for a limit outside 1 to 100; otherwise when Discord
    /// rejects the request, for example because the bot lacks a permission.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self.http.api().get_guild_join_requests(self.guild);
            if let Some(limit) = self.limit {
                if !(1..=PAGE_MAX).contains(&limit) {
                    return Err(Error::user("Fetch 1 to 100 join requests at a time."));
                }
                request = request.limit(limit);
            }
            if let Some(status) = self.status {
                request = request.status(status);
            }
            if let Some(before) = self.before {
                request = request.before(before);
            }
            if let Some(after) = self.after {
                request = request.after(after);
            }
            Ok(request.await?)
        })
    }
}

pub(super) fn approve(
    http: Http,
    guild: GuildId,
    request: Id<GenericMarker>,
) -> BoxFuture<'static, Result<GuildJoinRequest>> {
    Box::pin(async move {
        let body = ActionGuildJoinRequestRequest::new()
            .action(GuildJoinRequestApplicationStatus::Approved);
        Ok(http
            .api()
            .action_guild_join_request(guild, request, body)
            .await?)
    })
}

/// The rejection of a join request, from
/// [`GuildIdExt::reject_join_request`](super::GuildIdExt::reject_join_request);
/// await it to reject it.
#[must_use = "nothing is rejected until it is awaited"]
pub struct RejectJoinRequest {
    http: Http,
    guild: GuildId,
    request: Id<GenericMarker>,
    because: Option<String>,
}

impl RejectJoinRequest {
    pub(super) fn new(http: Http, guild: GuildId, request: Id<GenericMarker>) -> Self {
        Self {
            http,
            guild,
            request,
            because: None,
        }
    }

    /// Why the request is rejected, up to 160 characters. It is saved with
    /// the request, not in the audit log.
    pub fn because(mut self, reason: impl Into<String>) -> Self {
        self.because = Some(reason.into());
        self
    }
}

impl fmt::Debug for RejectJoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RejectJoinRequest")
            .field("guild", &self.guild)
            .field("request", &self.request)
            .field("because", &self.because)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for RejectJoinRequest {
    type Output = Result<GuildJoinRequest>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Rejects the request.
    ///
    /// # Errors
    ///
    /// A user error for a reason longer than 160 characters; otherwise
    /// when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = ActionGuildJoinRequestRequest::new()
                .action(GuildJoinRequestApplicationStatus::Rejected);
            if let Some(because) = self.because {
                if because.chars().count() > REJECTION_MAX {
                    return Err(Error::user(
                        "The reason for a rejection has at most 160 characters; shorten it.",
                    ));
                }
                body = body.rejection_reason(because);
            }
            Ok(self
                .http
                .api()
                .action_guild_join_request(self.guild, self.request, body)
                .await?)
        })
    }
}
