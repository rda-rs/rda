//! Scheduled events: guild scheduled events and their recurrence rules.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::scheduled_event::*;

use crate::cdn::CdnUrl;

impl ScheduledEvent {
    /// The URL of the event's cover image, or `None` if it has none.
    pub fn cover_url(&self) -> Option<CdnUrl> {
        let hash = self.image.as_ref()?;
        Some(CdnUrl::scheduled_event_cover(self.id, hash))
    }
}
