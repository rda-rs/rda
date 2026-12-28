//! Scheduled events: guild scheduled events and their recurrence rules.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::scheduled_event::*;

use crate::cdn::CdnUrl;
use crate::format::scheduled_event_link;
use crate::id::{ChannelId, GuildId, ScheduledEventId, UserId};
use crate::timestamp::Timestamp;

impl ScheduledEvent {
    /// The URL of the event's cover image, or `None` if it has none.
    pub fn cover_url(&self) -> Option<CdnUrl> {
        let hash = self.image.as_ref()?;
        Some(CdnUrl::scheduled_event_cover(self.id, hash))
    }

    /// The link to the event. In a message, Discord shows the event itself
    /// under it, with a button to say that one is interested.
    pub fn url(&self) -> String {
        scheduled_event_link(self.guild_id, self.id)
    }
}

/// What every scheduled event has, wherever it takes place. A field that
/// Discord always sends is `None` only for an event of a kind this version of
/// RDA does not know whose raw object does not carry it.
///
/// # Examples
///
/// ```
/// use rda_model::scheduled_event::AnyScheduledEvent;
///
/// fn line(event: &AnyScheduledEvent) -> Option<String> {
///     Some(format!("{} {}", event.name()?, event.scheduled_start_time()?))
/// }
/// # let _ = line;
/// ```
impl AnyScheduledEvent {
    /// The ID of the event.
    pub fn id(&self) -> Option<ScheduledEventId> {
        match self {
            Self::External(event) => Some(event.id.cast()),
            Self::StageInstance(event) => Some(event.id.cast()),
            Self::Voice(event) => Some(event.id.cast()),
            Self::Unknown { raw, .. } => raw.get("id")?.to_typed().ok(),
        }
    }

    /// The guild the event belongs to.
    pub fn guild_id(&self) -> Option<GuildId> {
        match self {
            Self::External(event) => Some(event.guild_id),
            Self::StageInstance(event) => Some(event.guild_id),
            Self::Voice(event) => Some(event.guild_id),
            Self::Unknown { raw, .. } => raw.get("guild_id")?.to_typed().ok(),
        }
    }

    /// The name of the event.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::External(event) => Some(&event.name),
            Self::StageInstance(event) => Some(&event.name),
            Self::Voice(event) => Some(&event.name),
            Self::Unknown { raw, .. } => raw.get("name")?.as_str(),
        }
    }

    /// What the event is about, if its creator said it.
    pub fn description(&self) -> Option<&str> {
        match self {
            Self::External(event) => event.description.as_deref(),
            Self::StageInstance(event) => event.description.as_deref(),
            Self::Voice(event) => event.description.as_deref(),
            Self::Unknown { raw, .. } => raw.get("description")?.as_str(),
        }
    }

    /// The voice or stage channel of the event; `None` for one that takes place
    /// elsewhere.
    pub fn channel_id(&self) -> Option<ChannelId> {
        match self {
            Self::External(event) => event.channel_id,
            Self::StageInstance(event) => event.channel_id,
            Self::Voice(event) => event.channel_id,
            Self::Unknown { raw, .. } => raw.get("channel_id")?.to_typed().ok(),
        }
    }

    /// Where an event that is not in a channel takes place, such as an address
    /// or a link; `None` for one in a voice or stage channel, which
    /// [`channel_id`](Self::channel_id) gives.
    pub fn location(&self) -> Option<&str> {
        match self {
            Self::External(event) => Some(&event.entity_metadata.location),
            Self::StageInstance(_) | Self::Voice(_) => None,
            Self::Unknown { raw, .. } => raw.get("entity_metadata")?.get("location")?.as_str(),
        }
    }

    /// The link to the event; see [`ScheduledEvent::url`].
    pub fn url(&self) -> Option<String> {
        Some(scheduled_event_link(self.guild_id()?, self.id()?))
    }

    /// Who created the event; `None` for very old events.
    pub fn creator_id(&self) -> Option<UserId> {
        match self {
            Self::External(event) => event.creator_id,
            Self::StageInstance(event) => event.creator_id,
            Self::Voice(event) => event.creator_id,
            Self::Unknown { raw, .. } => raw.get("creator_id")?.to_typed().ok(),
        }
    }

    /// When the event starts.
    pub fn scheduled_start_time(&self) -> Option<Timestamp> {
        match self {
            Self::External(event) => Some(event.scheduled_start_time),
            Self::StageInstance(event) => Some(event.scheduled_start_time),
            Self::Voice(event) => Some(event.scheduled_start_time),
            Self::Unknown { raw, .. } => raw.get("scheduled_start_time")?.to_typed().ok(),
        }
    }

    /// When the event ends, if it has an end.
    pub fn scheduled_end_time(&self) -> Option<Timestamp> {
        match self {
            Self::External(event) => event.scheduled_end_time,
            Self::StageInstance(event) => event.scheduled_end_time,
            Self::Voice(event) => event.scheduled_end_time,
            Self::Unknown { raw, .. } => raw.get("scheduled_end_time")?.to_typed().ok(),
        }
    }

    /// Whether the event is planned, running, over or canceled.
    pub fn status(&self) -> Option<GuildScheduledEventStatus> {
        match self {
            Self::External(event) => Some(event.status),
            Self::StageInstance(event) => Some(event.status),
            Self::Voice(event) => Some(event.status),
            Self::Unknown { raw, .. } => raw.get("status")?.to_typed().ok(),
        }
    }

    /// How many users are interested, where Discord was asked to count them.
    pub fn user_count(&self) -> Option<i64> {
        match self {
            Self::External(event) => event.user_count,
            Self::StageInstance(event) => event.user_count,
            Self::Voice(event) => event.user_count,
            Self::Unknown { raw, .. } => raw.get("user_count")?.to_typed().ok(),
        }
    }

    /// The URL of the event's cover image, or `None` if it has none.
    pub fn cover_url(&self) -> Option<CdnUrl> {
        let hash = match self {
            Self::External(event) => event.image.as_ref(),
            Self::StageInstance(event) => event.image.as_ref(),
            Self::Voice(event) => event.image.as_ref(),
            Self::Unknown { .. } => None,
        }?;
        Some(CdnUrl::scheduled_event_cover(self.id()?, hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_event_tells_what_all_have() {
        for (kind, metadata) in [(2, "null"), (3, r#"{"location": "Park"}"#), (99, "null")] {
            let json = format!(
                r#"{{"id": "7", "guild_id": "8", "channel_id": null, "creator_id": "9",
                "name": "Party", "description": null, "image": null, "entity_type": {kind},
                "scheduled_start_time": "2026-01-01T00:00:00+00:00", "scheduled_end_time": null,
                "privacy_level": 2, "status": 1, "entity_id": null, "recurrence_rule": null,
                "guild_scheduled_event_exceptions": [], "entity_metadata": {metadata}}}"#
            );
            let event: AnyScheduledEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(event.id().map(|id| id.get()), Some(7), "{kind}");
            assert_eq!(event.name(), Some("Party"));
            assert_eq!(event.creator_id().map(|id| id.get()), Some(9));
            assert_eq!(event.status(), Some(GuildScheduledEventStatus::Scheduled));
            assert!(event.scheduled_start_time().is_some());
            assert!(event.channel_id().is_none() && event.cover_url().is_none());
            assert_eq!(event.location(), (kind == 3).then_some("Park"));
            assert_eq!(event.url().unwrap(), "https://discord.com/events/8/7");
        }
    }
}
