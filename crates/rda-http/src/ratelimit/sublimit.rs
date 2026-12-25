//! Remembered sublimits: limits Discord enforces below a route's bucket,
//! for some request shapes only.
//!
//! A sublimit 429 carries no `X-RateLimit-*` headers, or those of a bucket
//! that still has requests left, so the bucket the limiter tracks says
//! nothing about it: without memory, every following request of the same
//! shape would be sent, answered with another 429 and counted toward the
//! invalid request limit. [`Sublimits`] remembers when
//! each sublimit resets, keyed by [`SublimitKey`], so later requests with
//! the same key wait or are refused locally while other shapes on the same
//! route still go.
//!
//! Discord documents no sublimit list. The known case, edits of a
//! channel's `name` or `topic` (two per ten minutes per channel), is
//! community knowledge, the same that `@discordjs/rest` encodes; every
//! other route is treated as one shape, so a sublimit there holds the
//! whole route for that major parameter until it resets. Holding too much
//! costs a wait; holding too little costs invalid requests, which lead to
//! a Cloudflare ban.

use std::collections::HashMap;
use std::time::Duration;

use rda_base::time::Mono;

use crate::route::{Method, RouteKey};

/// Above this many remembered sublimits, the expired ones are dropped.
const PRUNE_ABOVE: usize = 256;
/// The most sublimits remembered at once; past it the one that resets
/// first is forgotten.
const MAX_ENTRIES: usize = 1024;

/// Which requests on a route one sublimit covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Shape {
    /// Every request on the route: the default for routes without a known
    /// discriminator.
    Route,
    /// `PATCH /channels/{channel_id}` changing `name` or `topic`.
    ChannelNameOrTopic,
    /// `PATCH /channels/{channel_id}` changing neither.
    ChannelOther,
}

/// What one sublimit is remembered for: the route key (method, template,
/// major parameter) and the shape of the request body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SublimitKey {
    route: RouteKey,
    shape: Shape,
}

impl SublimitKey {
    /// The key of a request on `route` with the body `body`.
    ///
    /// Only `PATCH /channels/{channel_id}` looks at the body: a JSON object
    /// with a top-level `name` or `topic` field (any value, `null` included,
    /// which clears a topic) has the name-or-topic shape, anything else
    /// (another object, a body that is not JSON, no body) the other shape.
    /// Every other route has a single shape.
    pub(crate) fn of(route: RouteKey, body: Option<&[u8]>) -> Self {
        let shape = if route.method == Method::Patch && route.template == "/channels/{channel_id}" {
            // Not a discord: fact; channel name and topic edits are limited
            // to two per ten minutes per channel, undocumented (the same
            // case as `@discordjs/rest`'s `hasSublimit`).
            if body.is_some_and(renames_channel) {
                Shape::ChannelNameOrTopic
            } else {
                Shape::ChannelOther
            }
        } else {
            Shape::Route
        };
        Self { route, shape }
    }
}

/// Whether a channel PATCH body changes the channel's `name` or `topic`.
fn renames_channel(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(body)
        .is_ok_and(|fields| fields.contains_key("name") || fields.contains_key("topic"))
}

/// When each remembered sublimit resets.
#[derive(Debug, Default)]
pub(crate) struct Sublimits(HashMap<SublimitKey, Mono>);

impl Sublimits {
    /// How long requests with `key` must still wait at `now`, or `None`
    /// when they may go. An expired entry is forgotten.
    pub(crate) fn remaining(&mut self, key: &SublimitKey, now: Mono) -> Option<Duration> {
        let until = *self.0.get(key)?;
        if now >= until {
            self.0.remove(key);
            return None;
        }
        Some(until.saturating_duration_since(now))
    }

    /// Remembers that requests with `key` hit a sublimit at `now` that
    /// resets after `retry_after`. A later reset already known is kept.
    pub(crate) fn record(&mut self, key: SublimitKey, now: Mono, retry_after: Duration) {
        if self.0.len() >= PRUNE_ABOVE {
            self.0.retain(|_, until| now < *until);
        }
        if self.0.len() >= MAX_ENTRIES
            && !self.0.contains_key(&key)
            && let Some(first) = self
                .0
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(key, _)| *key)
        {
            self.0.remove(&first);
        }
        let until = now + retry_after;
        let entry = self.0.entry(key).or_insert(until);
        *entry = (*entry).max(until);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Major;

    const CHANNEL: RouteKey = RouteKey {
        method: Method::Patch,
        template: "/channels/{channel_id}",
        major: Major::Channel(1),
    };

    fn at(secs: u64) -> Mono {
        Mono::ZERO + Duration::from_secs(secs)
    }

    #[test]
    fn channel_patches_are_keyed_by_whether_they_rename() {
        let rename = SublimitKey::of(CHANNEL, Some(br#"{"name": "general"}"#));
        let topic = SublimitKey::of(CHANNEL, Some(br#"{"topic": null, "nsfw": true}"#));
        let position = SublimitKey::of(CHANNEL, Some(br#"{"position": 2}"#));
        assert_eq!(rename, topic);
        assert_ne!(rename, position);
        assert_eq!(position, SublimitKey::of(CHANNEL, None));
        assert_eq!(position, SublimitKey::of(CHANNEL, Some(b"not json")));
        // A field named like one inside a nested object does not count.
        assert_eq!(
            position,
            SublimitKey::of(
                CHANNEL,
                Some(br#"{"permission_overwrites": [{"name": 1}]}"#)
            )
        );
    }

    #[test]
    fn other_routes_have_one_shape_per_major() {
        let messages = RouteKey {
            method: Method::Patch,
            template: "/channels/{channel_id}/messages/{message_id}",
            major: Major::Channel(1),
        };
        assert_eq!(
            SublimitKey::of(messages, Some(br#"{"content": "a"}"#)),
            SublimitKey::of(messages, None)
        );
        let other = RouteKey {
            major: Major::Channel(2),
            ..messages
        };
        assert_ne!(
            SublimitKey::of(messages, None),
            SublimitKey::of(other, None)
        );
    }

    #[test]
    fn a_sublimit_holds_its_key_until_it_resets() {
        let mut sublimits = Sublimits::default();
        let rename = SublimitKey::of(CHANNEL, Some(br#"{"name": "a"}"#));
        let other = SublimitKey::of(CHANNEL, None);
        sublimits.record(rename, at(0), Duration::from_secs(600));
        assert_eq!(
            sublimits.remaining(&rename, at(100)),
            Some(Duration::from_secs(500))
        );
        assert_eq!(sublimits.remaining(&other, at(100)), None);
        // A shorter wait reported later does not shorten the known one.
        sublimits.record(rename, at(100), Duration::from_secs(10));
        assert_eq!(
            sublimits.remaining(&rename, at(200)),
            Some(Duration::from_secs(400))
        );
        assert_eq!(sublimits.remaining(&rename, at(600)), None);
        assert_eq!(sublimits.len(), 0, "the expired entry is forgotten");
    }

    #[test]
    fn memory_is_bounded() {
        let mut sublimits = Sublimits::default();
        let key = |channel| {
            SublimitKey::of(
                RouteKey {
                    major: Major::Channel(channel),
                    ..CHANNEL
                },
                None,
            )
        };
        for channel in 0..PRUNE_ABOVE as u64 {
            sublimits.record(key(channel), at(0), Duration::from_secs(1));
        }
        // Past the threshold the expired entries go.
        sublimits.record(key(10_000), at(5), Duration::from_secs(1));
        assert_eq!(sublimits.len(), 1);
        // Live entries are capped; the one resetting first is dropped.
        for channel in 0..MAX_ENTRIES as u64 {
            sublimits.record(key(channel), at(5), Duration::from_secs(100 + channel));
        }
        assert_eq!(sublimits.len(), MAX_ENTRIES);
        assert_eq!(sublimits.remaining(&key(10_000), at(5)), None);
        sublimits.record(key(20_000), at(5), Duration::from_secs(5000));
        assert_eq!(sublimits.len(), MAX_ENTRIES);
        assert_eq!(sublimits.remaining(&key(0), at(5)), None);
        assert!(sublimits.remaining(&key(20_000), at(5)).is_some());
    }
}
