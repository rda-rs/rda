//! Gateway: dispatch events, their payloads, intents and ordering keys.
//!
//! - [`EventKind`] names every dispatch event RDA knows; [`DispatchEvent`] holds
//!   a parsed one, created with [`DispatchEvent::from_json`].
//! - [`Intents`] selects which groups of events a session receives;
//!   [`EventKind::intents`] tells which intents deliver an event.
//! - [`Key`] is the ordering key of an event ([`DispatchEvent::key`]).
//! - The payload structs (`MessageCreate`, `GuildCreate`, ...) and the
//!   connection information of `GET /gateway/bot` ([`GatewayBot`]).
//!
//! Most of this module is generated from Discord's OpenAPI schema and the
//! gateway event table of RDA.

pub use crate::generated::gateway::*;
pub use crate::generated::gateway_events::*;

use crate::id::{ChannelId, GuildId, Id, UserId};
use crate::raw::RawValue;

/// The ordering key of a dispatch event.
///
/// Events with the same key are handled in the order Discord sent them, so a
/// handler never sees a message edit before the message itself. Events with
/// different keys have no order between them and may be handled in parallel.
/// The key is chosen by the entity an event changes: a message event by its
/// channel, a member event by guild and user, and so on.
///
/// `GUILD_CREATE` has the key [`Guild`](Self::Guild); the runtime turns the
/// first `GUILD_CREATE` of a guild after startup into a barrier itself, because
/// that depends on the session state rather than on the payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
    /// A channel or thread: messages, reactions, pins, typing in it, and the
    /// channel or thread itself.
    Channel(ChannelId),
    /// A guild-wide change: roles, emojis, bans, integrations, scheduled events
    /// and similar. An ordinary key, not a barrier.
    Guild(GuildId),
    /// A member of a guild: joins, leaves, member and voice state changes. Kept
    /// per user so a busy guild does not become a single queue.
    GuildUser(GuildId, UserId),
    /// A user outside any guild: entitlements, subscriptions, the bot user.
    User(UserId),
    /// A guild-wide barrier: everything earlier for the guild finishes first,
    /// and everything later waits for it (`GUILD_DELETE`).
    Barrier(GuildId),
    /// Frequent, order-insensitive events (presences, typing): no ordering.
    LowPriority,
    /// Interactions: no ordering, handled in their own pool.
    Interaction,
    /// Session events (`READY`, `RESUMED`) and events with no entity.
    Shard,
}

/// Reads a snowflake from the raw object of an unknown union variant.
pub(crate) fn raw_id<M>(raw: &RawValue, key: &str) -> Option<Id<M>> {
    raw.get(key)?
        .as_str()?
        .parse::<u64>()
        .ok()
        .and_then(Id::new)
}
