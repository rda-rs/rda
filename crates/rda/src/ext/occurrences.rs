//! Single occurrences of a recurring scheduled event, from
//! [`GuildIdExt`](super::GuildIdExt): moving, canceling and restoring them.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    GuildScheduledEventExceptionCreateRequest, GuildScheduledEventExceptionPatchRequestPartial,
};
use rda_http::client::Http;
use rda_model::id::marker::GenericMarker;
use rda_model::id::{GuildId, Id, ScheduledEventId};
use rda_model::scheduled_event::GuildScheduledEventException;
use rda_model::timestamp::Timestamp;

use crate::error::{Error, Result};

/// Which occurrence of a recurring event is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Occurrence {
    /// The one that starts at this time by the event's recurrence rule.
    /// Use it for an occurrence that was not changed yet.
    Start(Timestamp),
    /// One that was changed before, by the
    /// [ID of its exception](GuildScheduledEventException::event_exception_id).
    Changed(Id<GenericMarker>),
}

impl From<Timestamp> for Occurrence {
    fn from(start: Timestamp) -> Self {
        Self::Start(start)
    }
}

impl From<&GuildScheduledEventException> for Occurrence {
    fn from(exception: &GuildScheduledEventException) -> Self {
        Self::Changed(exception.event_exception_id)
    }
}

/// A change to one occurrence of a recurring event, from
/// [`GuildIdExt::edit_event_occurrence`](super::GuildIdExt::edit_event_occurrence);
/// await it to make it.
#[must_use = "nothing is changed until it is awaited"]
pub struct EditOccurrence {
    http: Http,
    guild: GuildId,
    event: ScheduledEventId,
    occurrence: Occurrence,
    start: Option<Timestamp>,
    end: Option<Timestamp>,
    canceled: Option<bool>,
}

impl EditOccurrence {
    pub(super) fn new(
        http: Http,
        guild: GuildId,
        event: ScheduledEventId,
        occurrence: Occurrence,
    ) -> Self {
        Self {
            http,
            guild,
            event,
            occurrence,
            start: None,
            end: None,
            canceled: None,
        }
    }

    /// Moves the start of this occurrence.
    pub fn start(mut self, start: Timestamp) -> Self {
        self.start = Some(start);
        self
    }

    /// Moves the end of this occurrence.
    pub fn end(mut self, end: Timestamp) -> Self {
        self.end = Some(end);
        self
    }

    /// Cancels this occurrence; the event's other occurrences stay.
    pub fn cancel(self) -> Self {
        self.canceled(true)
    }

    /// Whether this occurrence is canceled; `false` brings back one that
    /// was canceled before.
    pub fn canceled(mut self, canceled: bool) -> Self {
        self.canceled = Some(canceled);
        self
    }
}

impl fmt::Debug for EditOccurrence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditOccurrence")
            .field("guild", &self.guild)
            .field("event", &self.event)
            .field("occurrence", &self.occurrence)
            .field("start", &self.start)
            .field("end", &self.end)
            .field("canceled", &self.canceled)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditOccurrence {
    type Output = Result<GuildScheduledEventException>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Changes the occurrence.
    ///
    /// # Errors
    ///
    /// A user error when nothing is changed or the end is not after the
    /// start; otherwise when Discord rejects it, for example because the
    /// event has no occurrence at that time.
    // discord: discord-api-spec openapi.json,
    // `create_guild_scheduled_event_exception` and
    // `update_guild_scheduled_event_exception`. The API reference does not
    // cover them and names no permission.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.start.is_none() && self.end.is_none() && self.canceled.is_none() {
                return Err(Error::user(
                    "Nothing to change: set a start, an end or cancel the occurrence.",
                ));
            }
            if let (Some(start), Some(end)) = (self.start, self.end)
                && end <= start
            {
                return Err(Error::user("An event ends after it starts."));
            }
            let api = self.http.api();
            Ok(match self.occurrence {
                Occurrence::Start(original) => {
                    let mut body = GuildScheduledEventExceptionCreateRequest::new(original);
                    if let Some(start) = self.start {
                        body = body.scheduled_start_time(start);
                    }
                    if let Some(end) = self.end {
                        body = body.scheduled_end_time(end);
                    }
                    if let Some(canceled) = self.canceled {
                        body = body.is_canceled(canceled);
                    }
                    api.create_guild_scheduled_event_exception(self.guild, self.event, body)
                        .await?
                }
                Occurrence::Changed(exception) => {
                    let mut body = GuildScheduledEventExceptionPatchRequestPartial::new();
                    if let Some(start) = self.start {
                        body = body.scheduled_start_time(start);
                    }
                    if let Some(end) = self.end {
                        body = body.scheduled_end_time(end);
                    }
                    if let Some(canceled) = self.canceled {
                        body = body.is_canceled(canceled);
                    }
                    api.update_guild_scheduled_event_exception(
                        self.guild, self.event, exception, body,
                    )
                    .await?
                }
            })
        })
    }
}

pub(super) fn restore(
    http: Http,
    guild: GuildId,
    event: ScheduledEventId,
    exception: Id<GenericMarker>,
) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        http.api()
            .delete_guild_scheduled_event_exception(guild, event, exception)
            .await?;
        Ok(())
    })
}
