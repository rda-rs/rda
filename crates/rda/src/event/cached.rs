//! Events whose payload names what changed without holding it, such as a
//! ban (the user, not the member) or a reaction removal (the message ID,
//! not the message): the client adds the cached value the event changes,
//! as it was before the event.

use std::ops::Deref;
use std::sync::Arc;

use rda_gateway::dispatch::Shared;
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
                Self::from_shared(dispatch, &Shared::default())
            }
        }

        impl EventImpl for $name {
            fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
                match dispatch {
                    DispatchEvent::$variant(payload) => Some(Self {
                        payload: shared.data(&**payload),
                        $(#[$old_meta])*
                        old: None,
                    }),
                    _ => None,
                }
            }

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
    /// `GUILD_MODERATION`). Discord sends it only while the bot has Ban
    /// Members or View Audit Log. The payload has only the user; `old` is the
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
    /// instead. If the ban comes first, both have it: the cache keeps the
    /// member until the removal.
    // discord: developers/events/gateway-events.mdx, "Guild Ban Add" (the
    // payload is `guild_id` and `user` only); gateway.mdx, "List of
    // Intents" (GUILD_MODERATION).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::members`]: crate::cache::CachePolicy::members")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::members`]: crate#feature-flags")]
    GuildBanAdd => GuildBanAdd(rda_model::gateway::GuildBanEvent),
        #[cfg(feature = "cache")] old Member(rda_cache::CachedMember);
    /// A user removed their reaction from a message
    /// (`MESSAGE_REACTION_REMOVE`). `old` is the message as the message
    /// cache ([`CachePolicy::messages`], off by default) had it before the
    /// removal, with its reaction counts then; read the removed emoji's
    /// with [`old_reaction`]. Only there with the
    /// `cache` feature.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::messages`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`old_reaction`]: Self::old_reaction")]
    #[cfg_attr(not(feature = "cache"), doc = "[`old_reaction`]: crate#feature-flags")]
    ReactionRemove => MessageReactionRemove(rda_model::gateway::MessageReactionRemove),
        #[cfg(feature = "cache")] old Message(rda_cache::CachedMessage);
    /// All reactions were removed from a message
    /// (`MESSAGE_REACTION_REMOVE_ALL`). `old` is the message as the message
    /// cache ([`CachePolicy::messages`], off by default) had it before, so
    /// [`removed`] can tell which reactions were cleared.
    /// Only there with the `cache` feature.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::messages`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`removed`]: Self::removed")]
    #[cfg_attr(not(feature = "cache"), doc = "[`removed`]: crate#feature-flags")]
    ReactionRemoveAll => MessageReactionRemoveAll(rda_model::gateway::MessageReactionRemoveAll),
        #[cfg(feature = "cache")] old Message(rda_cache::CachedMessage);
    /// All reactions with one emoji were removed from a message
    /// (`MESSAGE_REACTION_REMOVE_EMOJI`). `old` is the message as the
    /// message cache ([`CachePolicy::messages`], off by default) had it
    /// before; [`removed`] gives the emoji's reactions then.
    /// Only there with the `cache` feature.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::messages`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`removed`]: Self::removed")]
    #[cfg_attr(not(feature = "cache"), doc = "[`removed`]: crate#feature-flags")]
    ReactionRemoveEmoji => MessageReactionRemoveEmoji(rda_model::gateway::MessageReactionRemoveEmoji),
        #[cfg(feature = "cache")] old Message(rda_cache::CachedMessage);
}

#[cfg(feature = "cache")]
impl ReactionRemove {
    /// The reactions with the removed emoji as the cached message had
    /// them before the removal (its count includes the removed one).
    /// `None` when there is no old message, or it had no such reaction
    /// (for example one added before the message was cached).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::{CachePolicy, Lru};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().messages(Lru(1000)))
    ///     .on(async |remove: ReactionRemove| {
    ///         if let Some(before) = remove.old_reaction() {
    ///             println!("{} reactions left", before.count.saturating_sub(1));
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn old_reaction(&self) -> Option<&rda_cache::CachedReaction> {
        self.old.as_ref()?.reaction(&self.payload.emoji)
    }
}

#[cfg(feature = "cache")]
impl ReactionRemoveAll {
    /// The reactions the message had before they were all removed, one
    /// entry per emoji. Empty when there is no old message.
    pub fn removed(&self) -> &[rda_cache::CachedReaction] {
        self.old.as_ref().map_or(&[], |old| &old.reactions)
    }
}

#[cfg(feature = "cache")]
impl ReactionRemoveEmoji {
    /// The reactions with the removed emoji as the cached message had them
    /// before. `None` when there is no old message, or it had no such
    /// reaction.
    pub fn removed(&self) -> Option<&rda_cache::CachedReaction> {
        self.old.as_ref()?.reaction(&self.payload.emoji)
    }
}
