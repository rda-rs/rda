//! Guild scheduled event builders from [`GuildIdExt`](super::GuildIdExt):
//! listing, creating, editing and deleting a guild's events.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    CreateExternalScheduledEventRequest, CreateGuildScheduledEventRequest,
    CreateStageScheduledEventRequest, CreateVoiceScheduledEventRequest, EntityMetadataExternal,
    RecurrenceRule,
};
use rda_http::client::Http;
use rda_model::id::{ChannelId, GuildId, ScheduledEventId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::raw::RawValue;
use rda_model::scheduled_event::{
    AnyScheduledEvent, GuildScheduledEventEntityType, GuildScheduledEventPrivacyLevel,
    GuildScheduledEventStatus, RecurrenceRuleFrequency,
};
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;

use super::Gate;
use super::image::image_data;
use crate::error::{Error, Result};

// discord: developers/resources/guild-scheduled-event.mdx, "Guild
// Scheduled Event Structure" (name 1-100, description 1-1000 characters)
// and "Guild Scheduled Event Entity Metadata" (location 1-100 characters).
const NAME_MAX: usize = limits::SCHEDULED_EVENT_NAME;
const DESCRIPTION_MAX: usize = limits::SCHEDULED_EVENT_DESCRIPTION;
const LOCATION_MAX: usize = limits::SCHEDULED_EVENT_LOCATION;

/// Fails with a user error when `text` is empty or longer than `max`
/// characters.
fn check_length(text: &str, max: usize, what: &str) -> Result {
    if text.is_empty() || text.chars().count() > max {
        return Err(Error::user(format!(
            "A scheduled event {what} has 1 to {max} characters; shorten it."
        )));
    }
    Ok(())
}

// discord: developers/resources/guild-scheduled-event.mdx, "Guild
// Scheduled Event Recurrence Rule - Weekday" (Monday 0 to Sunday 6) and
// "System limitations" (`by_weekday`: the sets a daily event accepts).
const DAILY_WEEKDAY_SETS: [&[i64]; 6] = [
    &[0, 1, 2, 3, 4],
    &[1, 2, 3, 4, 5],
    &[0, 1, 2, 3, 6],
    &[4, 5],
    &[5, 6],
    &[0, 6],
];

/// Fails with a user error for a recurrence rule outside the subset
/// Discord accepts from bots.
///
/// The rule's fields are private, so it is read back from its JSON form.
// discord: developers/resources/guild-scheduled-event.mdx, "Guild
// Scheduled Event Recurrence Rule Object", "System limitations". The
// prose there gives some frequency values that disagree with the
// "Frequency" table (YEARLY 0, MONTHLY 1, WEEKLY 2, DAILY 3) and its own
// examples; the table is used.
fn check_recurrence(rule: &RecurrenceRule) -> Result {
    let raw = to_raw(rule)?;
    let field = |key: &str| raw.get(key).filter(|value| !value.is_null());
    let list = |key: &str| -> Option<Vec<i64>> {
        match field(key)? {
            RawValue::Array(items) => Some(items.iter().filter_map(RawValue::as_i64).collect()),
            _ => Some(Vec::new()),
        }
    };
    let fail = |message: &str| Err(Error::user(format!("Invalid event recurrence: {message}")));
    for key in ["count", "end", "by_year_day"] {
        if field(key).is_some() {
            return fail(&format!(
                "Discord does not let bots set `{key}`; leave it out."
            ));
        }
    }
    let frequency = field("frequency")
        .and_then(RawValue::as_i64)
        .map(RecurrenceRuleFrequency::from_value);
    let weekday = list("by_weekday");
    let n_weekday = match field("by_n_weekday") {
        Some(RawValue::Array(items)) => Some(items.clone()),
        Some(_) => Some(Vec::new()),
        None => None,
    };
    let month = list("by_month");
    let month_day = list("by_month_day");
    let groups = usize::from(weekday.is_some())
        + usize::from(n_weekday.is_some())
        + usize::from(month.is_some() || month_day.is_some());
    if groups > 1 {
        return fail(
            "use only one of `by_weekday`, `by_n_weekday`, or `by_month` with `by_month_day`.",
        );
    }
    if let Some(days) = weekday {
        match frequency {
            Some(RecurrenceRuleFrequency::Daily) => {
                let mut sorted = days.clone();
                sorted.sort_unstable();
                sorted.dedup();
                if sorted.len() != days.len() || !DAILY_WEEKDAY_SETS.contains(&sorted.as_slice()) {
                    return fail(
                        "a daily event repeats on Monday to Friday, Tuesday to Saturday, \
                         Sunday to Thursday, Friday and Saturday, Saturday and Sunday, or \
                         Sunday and Monday.",
                    );
                }
            }
            Some(RecurrenceRuleFrequency::Weekly) => {
                if days.len() != 1 {
                    return fail(
                        "a weekly event repeats on exactly one weekday; for several days a \
                         week, use a daily rule.",
                    );
                }
            }
            _ => return fail("`by_weekday` is only for daily and weekly events."),
        }
    }
    if let Some(entries) = n_weekday {
        if frequency != Some(RecurrenceRuleFrequency::Monthly) {
            return fail("`by_n_weekday` is only for monthly events.");
        }
        let week = entries
            .first()
            .and_then(|entry| entry.get("n"))
            .and_then(RawValue::as_i64);
        if entries.len() != 1 || !week.is_some_and(|week| (1..=5).contains(&week)) {
            return fail(
                "a monthly event repeats on exactly one weekday of one week (1 to 5) of the \
                 month.",
            );
        }
    }
    if month.is_some() || month_day.is_some() {
        if frequency != Some(RecurrenceRuleFrequency::Yearly) {
            return fail("`by_month` and `by_month_day` are only for yearly events.");
        }
        if month.is_none_or(|month| month.len() != 1)
            || month_day.is_none_or(|days| days.len() != 1)
        {
            return fail(
                "a yearly event needs both `by_month` and `by_month_day`, with one entry each.",
            );
        }
    }
    let interval = field("interval").and_then(RawValue::as_i64).unwrap_or(1);
    let weekly = frequency == Some(RecurrenceRuleFrequency::Weekly);
    if !(interval == 1 || weekly && interval == 2) {
        return fail("the interval is 1, or 2 for a weekly event that repeats every other week.");
    }
    Ok(())
}

/// Where a scheduled event takes place: a stage or voice channel of the
/// guild, or somewhere outside Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventLocation {
    /// A stage channel. Creating the event needs Create Events, Manage
    /// Channels, Mute Members and Move Members in it.
    Stage(ChannelId),
    /// A voice channel. Creating the event needs Create Events, View
    /// Channel and Connect in it.
    Voice(ChannelId),
    /// Somewhere else, described in 1 to 100 characters: an address, a
    /// link or any other text. An external event needs an end time, and
    /// creating it needs the guild-wide Create Events permission.
    External(String),
}

impl EventLocation {
    /// An event somewhere outside the guild's channels, described by
    /// `location` (1 to 100 characters).
    pub fn external(location: impl Into<String>) -> Self {
        Self::External(location.into())
    }

    fn check(&self) -> Result {
        match self {
            Self::External(location) => check_length(location, LOCATION_MAX, "location"),
            Self::Stage(_) | Self::Voice(_) => Ok(()),
        }
    }
}

/// The guild's scheduled events, from
/// [`GuildIdExt::fetch_scheduled_events`](super::GuildIdExt::fetch_scheduled_events);
/// await it for the list.
#[must_use = "nothing is fetched until it is awaited"]
#[derive(Debug)]
pub struct FetchScheduledEvents {
    http: Http,
    guild: GuildId,
    with_user_count: bool,
}

impl FetchScheduledEvents {
    pub(super) fn new(http: Http, guild: GuildId) -> Self {
        Self {
            http,
            guild,
            with_user_count: false,
        }
    }

    /// Fills in each event's `user_count`, the number of users subscribed
    /// to it.
    pub fn with_user_count(mut self) -> Self {
        self.with_user_count = true;
        self
    }
}

impl IntoFuture for FetchScheduledEvents {
    type Output = Result<Vec<AnyScheduledEvent>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the events.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self.http.api().list_guild_scheduled_events(self.guild);
            if self.with_user_count {
                request = request.with_user_count(true);
            }
            Ok(request.await?)
        })
    }
}

/// One scheduled event, from
/// [`GuildIdExt::fetch_scheduled_event`](super::GuildIdExt::fetch_scheduled_event);
/// await it for the event.
#[must_use = "nothing is fetched until it is awaited"]
#[derive(Debug)]
pub struct FetchScheduledEvent {
    http: Http,
    guild: GuildId,
    event: ScheduledEventId,
    with_user_count: bool,
}

impl FetchScheduledEvent {
    pub(super) fn new(http: Http, guild: GuildId, event: ScheduledEventId) -> Self {
        Self {
            http,
            guild,
            event,
            with_user_count: false,
        }
    }

    /// Fills in the event's `user_count`, the number of users subscribed
    /// to it.
    pub fn with_user_count(mut self) -> Self {
        self.with_user_count = true;
        self
    }
}

impl IntoFuture for FetchScheduledEvent {
    type Output = Result<AnyScheduledEvent>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the event.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for an unknown event.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self
                .http
                .api()
                .get_guild_scheduled_event(self.guild, self.event);
            if self.with_user_count {
                request = request.with_user_count(true);
            }
            Ok(request.await?)
        })
    }
}

/// A new scheduled event, from
/// [`GuildIdExt::create_scheduled_event`](super::GuildIdExt::create_scheduled_event);
/// await it for the event. Events are only visible to guild members.
#[must_use = "no event is created until it is awaited"]
pub struct CreateScheduledEvent {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    start: Timestamp,
    location: EventLocation,
    end: Option<Timestamp>,
    description: Option<String>,
    image: Option<Vec<u8>>,
    recurrence: Option<RecurrenceRule>,
    reason: Option<String>,
}

impl CreateScheduledEvent {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        name: String,
        start: Timestamp,
        location: EventLocation,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            start,
            location,
            end: None,
            description: None,
            image: None,
            recurrence: None,
            reason: None,
        }
    }

    /// When the event is planned to end. Required for an
    /// [external](EventLocation::External) event; optional otherwise.
    pub fn end_time(mut self, end: Timestamp) -> Self {
        self.end = Some(end);
        self
    }

    /// A description of the event, 1 to 1000 characters.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// A cover image: the bytes of a PNG, JPEG, GIF, WebP or AVIF file.
    pub fn image(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.image = Some(image.into());
        self
    }

    /// Makes the event repeat. Discord accepts only a subset of
    /// recurrence rules, which awaiting the builder checks before
    /// anything is sent:
    ///
    /// - `count`, `end` and `by_year_day` cannot be set by bots;
    /// - only one of `by_weekday`, `by_n_weekday`, or `by_month` with
    ///   `by_month_day`;
    /// - a daily event takes `by_weekday` as one of the sets Monday to
    ///   Friday, Tuesday to Saturday, Sunday to Thursday, Friday and
    ///   Saturday, Saturday and Sunday, or Sunday and Monday;
    /// - a weekly event takes `by_weekday` with exactly one day;
    /// - a monthly event takes `by_n_weekday` with exactly one entry
    ///   (week 1 to 5);
    /// - a yearly event takes `by_month` and `by_month_day`, one entry
    ///   each;
    /// - the interval is 1, or 2 for a weekly event (every other week).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::http::api::RecurrenceRule;
    /// use rda::model::scheduled_event::{RecurrenceRuleFrequency, RecurrenceRuleWeekday};
    /// use rda::model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::parse("2027-01-06T18:00:00Z").unwrap();
    /// // Every other Wednesday.
    /// let rule = RecurrenceRule::new(RecurrenceRuleFrequency::Weekly, 2, start)
    ///     .by_weekday([RecurrenceRuleWeekday::Wednesday]);
    /// # let _ = rule;
    /// ```
    pub fn recurrence(mut self, rule: RecurrenceRule) -> Self {
        self.recurrence = Some(rule);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// The request body after the local checks and the preflight.
    fn body(
        self,
    ) -> Result<(
        CreateGuildScheduledEventRequest,
        Http,
        GuildId,
        Option<String>,
    )> {
        check_length(&self.name, NAME_MAX, "name")?;
        if let Some(description) = &self.description {
            check_length(description, DESCRIPTION_MAX, "description")?;
        }
        self.location.check()?;
        if let Some(rule) = &self.recurrence {
            check_recurrence(rule)?;
        }
        let image = match &self.image {
            Some(image) => Some(image_data(image, usize::MAX, "event cover image")?),
            None => None,
        };
        let privacy = GuildScheduledEventPrivacyLevel::GuildOnly;
        // discord: developers/resources/guild-scheduled-event.mdx, "Guild
        // Scheduled Event Permissions Requirements" (create permissions per
        // entity type) and "Field Requirements By Entity Type".
        macro_rules! fill {
            ($body:expr) => {{
                let mut body = $body;
                if let Some(description) = self.description {
                    body = body.description(description);
                }
                if let Some(image) = image {
                    body = body.image(image);
                }
                if let Some(rule) = self.recurrence {
                    body = body.recurrence_rule(rule);
                }
                body.into()
            }};
        }
        // An external event has an end; for the others it is optional.
        macro_rules! with_end {
            ($body:expr) => {{
                let body = $body;
                match self.end {
                    Some(end) => body.scheduled_end_time(end),
                    None => body,
                }
            }};
        }
        let body = match self.location {
            EventLocation::Stage(channel) => {
                self.gate.channel(
                    channel,
                    ChannelAction::Require(
                        Permissions::CREATE_EVENTS
                            | Permissions::MANAGE_CHANNELS
                            | Permissions::MUTE_MEMBERS
                            | Permissions::MOVE_MEMBERS,
                    ),
                )?;
                fill!(with_end!(CreateStageScheduledEventRequest::new(
                    channel, self.name, privacy, self.start,
                )))
            }
            EventLocation::Voice(channel) => {
                self.gate.channel(
                    channel,
                    ChannelAction::Require(
                        Permissions::CREATE_EVENTS
                            | Permissions::VIEW_CHANNEL
                            | Permissions::CONNECT,
                    ),
                )?;
                fill!(with_end!(CreateVoiceScheduledEventRequest::new(
                    channel, self.name, privacy, self.start,
                )))
            }
            EventLocation::External(location) => {
                let Some(end) = self.end else {
                    return Err(Error::user(
                        "An event outside Discord needs an end time; set it with `end_time`.",
                    ));
                };
                self.gate.guild(self.guild, Permissions::CREATE_EVENTS)?;
                fill!(CreateExternalScheduledEventRequest::new(
                    self.name,
                    EntityMetadataExternal::new(location),
                    privacy,
                    self.start,
                    end,
                ))
            }
        };
        Ok((body, self.http, self.guild, self.reason))
    }
}

impl fmt::Debug for CreateScheduledEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateScheduledEvent")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("start", &self.start)
            .field("location", &self.location)
            .field("end", &self.end)
            .field("description", &self.description)
            .field("image", &self.image.as_ref().map(Vec::len))
            .field("recurrence", &self.recurrence)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateScheduledEvent {
    type Output = Result<AnyScheduledEvent>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the event.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 1 to 100
    /// characters, a description outside 1 to 1000, a location outside 1
    /// to 100, an external event without an end time, a cover image that
    /// is not a PNG, JPEG, GIF, WebP or AVIF file or a recurrence rule
    /// Discord does not accept from bots; a `MissingPermissions`
    /// user error when the preflight knows the bot lacks the permissions
    /// for the event's location; otherwise when Discord rejects it, for
    /// example when the guild already has 100 upcoming or active events.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (body, http, guild, reason) = self.body()?;
            let mut request = http.api().create_guild_scheduled_event(guild, body);
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a scheduled event, from
/// [`GuildIdExt::edit_scheduled_event`](super::GuildIdExt::edit_scheduled_event);
/// await it for the event as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditScheduledEvent {
    http: Http,
    gate: Gate,
    guild: GuildId,
    event: ScheduledEventId,
    name: Option<String>,
    /// `Some(None)` removes the description.
    description: Option<Option<String>>,
    start: Option<Timestamp>,
    end: Option<Timestamp>,
    location: Option<EventLocation>,
    status: Option<GuildScheduledEventStatus>,
    image: Option<Vec<u8>>,
    /// `Some(None)` stops the event from repeating.
    recurrence: Option<Option<RecurrenceRule>>,
    reason: Option<String>,
}

impl EditScheduledEvent {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, event: ScheduledEventId) -> Self {
        Self {
            http,
            gate,
            guild,
            event,
            name: None,
            description: None,
            start: None,
            end: None,
            location: None,
            status: None,
            image: None,
            recurrence: None,
            reason: None,
        }
    }

    /// Renames the event (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Replaces the description (1 to 1000 characters).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(Some(description.into()));
        self
    }

    /// Removes the description.
    pub fn clear_description(mut self) -> Self {
        self.description = Some(None);
        self
    }

    /// Moves the planned start time.
    pub fn start_time(mut self, start: Timestamp) -> Self {
        self.start = Some(start);
        self
    }

    /// Moves the planned end time.
    pub fn end_time(mut self, end: Timestamp) -> Self {
        self.end = Some(end);
        self
    }

    /// Moves the event to another channel or place. Moving it to an
    /// [external](EventLocation::External) place needs an
    /// [`end_time`](Self::end_time) in the same edit.
    pub fn location(mut self, location: EventLocation) -> Self {
        self.location = Some(location);
        self
    }

    /// Starts the event: a scheduled event becomes active. Overrides an
    /// earlier [`complete`](Self::complete) or [`cancel`](Self::cancel).
    pub fn start(mut self) -> Self {
        self.status = Some(GuildScheduledEventStatus::Active);
        self
    }

    /// Ends an active event: it becomes completed. Overrides an earlier
    /// [`start`](Self::start) or [`cancel`](Self::cancel).
    pub fn complete(mut self) -> Self {
        self.status = Some(GuildScheduledEventStatus::Completed);
        self
    }

    /// Cancels an event that has not started yet. Overrides an earlier
    /// [`start`](Self::start) or [`complete`](Self::complete).
    pub fn cancel(mut self) -> Self {
        self.status = Some(GuildScheduledEventStatus::Canceled);
        self
    }

    /// Replaces the cover image: the bytes of a PNG, JPEG, GIF, WebP or
    /// AVIF file.
    pub fn image(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.image = Some(image.into());
        self
    }

    /// Replaces how the event repeats, checked like
    /// [`CreateScheduledEvent::recurrence`]. Overrides an earlier
    /// [`clear_recurrence`](Self::clear_recurrence).
    pub fn recurrence(mut self, rule: RecurrenceRule) -> Self {
        self.recurrence = Some(Some(rule));
        self
    }

    /// Makes the event happen once. Overrides an earlier
    /// [`recurrence`](Self::recurrence).
    pub fn clear_recurrence(mut self) -> Self {
        self.recurrence = Some(None);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// The request body after the local checks. It is built as raw JSON:
    /// moving an event out of a channel needs `channel_id` sent as `null`.
    fn body(&self) -> Result<RawValue> {
        let mut body: Vec<(Str, RawValue)> = Vec::new();
        let mut put = |key: &str, value: RawValue| body.push((Str::from(key), value));
        let text = |text: &str| RawValue::String(Str::from(text));
        let id = |id: ChannelId| RawValue::String(Str::from(id.get().to_string()));
        let time = |time: Timestamp| RawValue::String(Str::from(time.to_string()));
        if let Some(name) = &self.name {
            check_length(name, NAME_MAX, "name")?;
            put("name", text(name));
        }
        match &self.description {
            Some(Some(description)) => {
                check_length(description, DESCRIPTION_MAX, "description")?;
                put("description", text(description));
            }
            Some(None) => put("description", RawValue::Null),
            None => {}
        }
        if let Some(start) = self.start {
            put("scheduled_start_time", time(start));
        }
        if let Some(end) = self.end {
            put("scheduled_end_time", time(end));
        }
        // discord: developers/resources/guild-scheduled-event.mdx, "Modify
        // Guild Scheduled Event" (moving to EXTERNAL needs channel_id null,
        // a location and scheduled_end_time) and "Field Requirements By
        // Entity Type" (entity_metadata is null for channel events).
        if let Some(location) = &self.location {
            location.check()?;
            let (kind, channel, metadata) = match location {
                EventLocation::Stage(channel) => (
                    GuildScheduledEventEntityType::StageInstance,
                    id(*channel),
                    RawValue::Null,
                ),
                EventLocation::Voice(channel) => (
                    GuildScheduledEventEntityType::Voice,
                    id(*channel),
                    RawValue::Null,
                ),
                EventLocation::External(location) => {
                    if self.end.is_none() {
                        return Err(Error::user(
                            "Moving a scheduled event to an external place needs an end \
                             time; set it with `end_time`.",
                        ));
                    }
                    let metadata = vec![(Str::from("location"), text(location))];
                    (
                        GuildScheduledEventEntityType::External,
                        RawValue::Null,
                        RawValue::Object(metadata),
                    )
                }
            };
            put("entity_type", RawValue::Int(kind.value()));
            put("channel_id", channel);
            put("entity_metadata", metadata);
        }
        // discord: developers/resources/guild-scheduled-event.mdx, "Valid
        // Guild Scheduled Event Status Transitions": SCHEDULED -> ACTIVE,
        // ACTIVE -> COMPLETED, SCHEDULED -> CANCELED.
        if let Some(status) = self.status {
            put("status", RawValue::Int(status.value()));
        }
        if let Some(image) = &self.image {
            put(
                "image",
                text(image_data(image, usize::MAX, "event cover image")?.as_data_uri()),
            );
        }
        match &self.recurrence {
            Some(Some(rule)) => {
                check_recurrence(rule)?;
                put("recurrence_rule", to_raw(rule)?);
            }
            Some(None) => put("recurrence_rule", RawValue::Null),
            None => {}
        }
        Ok(RawValue::Object(body))
    }
}

/// `value` as raw JSON.
fn to_raw(value: &impl rda_model::json::Serialize) -> Result<RawValue> {
    use rda_model::json::FromJson as _;
    let encode = |error: rda_model::json::JsonError| {
        Error::internal(format!("could not encode a request field: {error}"))
    };
    let mut json = rda_model::json::to_vec(value).map_err(encode)?;
    RawValue::from_json(&mut json).map_err(encode)
}

impl fmt::Debug for EditScheduledEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditScheduledEvent")
            .field("guild", &self.guild)
            .field("event", &self.event)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("start", &self.start)
            .field("end", &self.end)
            .field("location", &self.location)
            .field("status", &self.status)
            .field("image", &self.image.as_ref().map(Vec::len))
            .field("recurrence", &self.recurrence)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditScheduledEvent {
    type Output = Result<AnyScheduledEvent>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name, description or
    /// location outside its length limits, a move to an external place
    /// without an end time, a cover image of an unsupported type or a
    /// recurrence rule Discord does not accept from bots; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks the permissions to change the event (see
    /// [`GuildIdExt::edit_scheduled_event`](super::GuildIdExt::edit_scheduled_event));
    /// otherwise when Discord rejects it, for example for missing
    /// permissions or a status change the event's current status does
    /// not allow (a completed or canceled event cannot change status).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let body = self.body()?;
            self.gate.edit_event(self.guild, self.event)?;
            // discord: developers/resources/guild-scheduled-event.mdx, "Valid
            // Guild Scheduled Event Status Transitions": none leads from a
            // status to itself, so a repeat would fail although the first
            // try worked.
            let mut request = self
                .http
                .api()
                .update_guild_scheduled_event(self.guild, self.event, body.into())
                .idempotent_if(self.status.is_none());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
