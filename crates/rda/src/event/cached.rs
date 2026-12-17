//! Events whose payload names what changed without holding it, such as a
//! ban (the user, not the member) or a reaction removal (the message ID,
//! not the message): the client adds the cached value the event changes,
//! as it was before the event.

use std::ops::Deref;
use std::sync::Arc;

use rda_model::gateway::{DispatchEvent, EventKind};

use super::{Event, EventImpl};

/// Defines events that deref to their payload and carry, in `old`, the
/// cached value the event changes, as it was before. Attributes before
/// `old` (a `cfg` for values of cache types) apply to the field.
macro_rules! cached {
    ($(
        $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty),
        $(#[$old_meta:meta])* old $old_variant:ident($old:ty);
    )*) => {$(
        $(#[$doc])*
        ///
        /// `old` is `None` when the cache is off, does not keep this kind
        /// of value or never had this one, when the event was a repeat, and
        /// when the event came through a stream or a wait rather than a
        /// handler. The payload is always there.
        #[derive(Clone, Debug)]
        #[non_exhaustive]
        pub struct $name {
            payload: Arc<$payload>,
            $(#[$old_meta])*
            /// The cached value before the event, if the cache had it.
            pub old: Option<Arc<$old>>,
        }

        impl $name {
            /// Discord's payload.
            pub fn payload(&self) -> &$payload {
                &self.payload
            }

            /// Discord's payload, shared.
            pub fn into_payload(self) -> Arc<$payload> {
                self.payload
            }
        }

        impl Deref for $name {
            type Target = $payload;

            /// Discord's payload.
            fn deref(&self) -> &$payload {
                &self.payload
            }
        }

        impl Event for $name {
            const KINDS: &'static [EventKind] = &[EventKind::$variant];

            fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
                match dispatch {
                    DispatchEvent::$variant(payload) => Some(Self {
                        payload: Arc::new((**payload).clone()),
                        $(#[$old_meta])*
                        old: None,
                    }),
                    _ => None,
                }
            }
        }

        impl EventImpl for $name {
            #[cfg(feature = "cache")]
            fn with_old(mut self, old: &rda_cache::OldValue) -> Self {
                if let rda_cache::OldValue::$old_variant(old) = old {
                    self.old = Some(Arc::clone(old));
                }
                self
            }
        }
    )*};
}

cached! {
    /// A user was banned from a guild (`GUILD_BAN_ADD`; intent
    /// `GUILD_MODERATION`). The payload has only the user; `old` is the
    /// banned member as the cache last had it (roles, nickname, join
    /// time), so a handler can log or restore what the ban took. It needs
    /// the member kept by [`CachePolicy::members`] (by default only the
    /// bot's own membership is) and is only there with the `cache`
    /// feature.
    ///
    /// A ban also removes the member, and with the `GUILD_MEMBERS` intent
    /// Discord sends that as its own `GUILD_MEMBER_REMOVE`, in no
    /// documented order. If the removal comes first, the cache no longer
    /// has the member when the ban arrives and `old` is `None`; the
    /// [`GuildMemberRemove`](super::GuildMemberRemove) handler got it
    /// instead.
    // discord: developers/events/gateway-events.mdx, "Guild Ban Add" (the
    // payload is `guild_id` and `user` only); gateway.mdx, "List of
    // Intents" (GUILD_MODERATION).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::members`]: crate::cache::CachePolicy::members")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::members`]: crate#feature-flags")]
    GuildBanAdd => GuildBanAdd(rda_model::gateway::GuildBanEvent),
        #[cfg(feature = "cache")] old Member(rda_cache::CachedMember);
}
