//! Delete events: Discord's payload, which always has the IDs, and the
//! deleted value as the cache last had it.

use std::ops::Deref;
use std::sync::Arc;

use rda_gateway::dispatch::Shared;
use rda_model::gateway::{DispatchEvent, EventKind};

use super::{Event, EventImpl};

/// Defines delete events that deref to their payload and carry the
/// deleted value in `old`. Attributes before `old` (a `cfg` for values of
/// cache types) apply to the field.
macro_rules! deletes {
    ($(
        $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty),
        $(#[$old_meta:meta])* old $old_variant:ident($old:ty);
    )*) => {$(
        $(#[$doc])*
        ///
        /// `old` is the deleted value as the cache last had it (with the
        /// `cache` feature). It is `None` when the cache is off, does not
        /// keep this kind of value or never had this one, when the event
        /// was a repeat, and when the event came through a stream or a
        /// wait rather than a handler. The payload's IDs are always there.
        #[derive(Clone, Debug)]
        #[non_exhaustive]
        pub struct $name {
            payload: Arc<$payload>,
            $(#[$old_meta])*
            /// The deleted value as the cache last had it, if it had it.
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

deletes! {
    /// A message was deleted (`MESSAGE_DELETE`). `old` needs the message
    /// cache ([`CachePolicy::messages`],
    /// off by default) and is only there with the `cache` feature.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::messages`]: crate#feature-flags")]
    MessageDelete => MessageDelete(rda_model::gateway::MessageDelete),
        #[cfg(feature = "cache")] old Message(rda_cache::CachedMessage);
    /// A guild became unavailable, or the bot left it (`GUILD_DELETE`); see
    /// [`is_unavailable`](Self::is_unavailable). `old` is the guild's last
    /// known state (guilds are always cached).
    ///
    /// With the cache, the client also delivers this event for a guild
    /// whose real `GUILD_DELETE` was lost (it did not parse) once a REST
    /// refresh of the guild shows the bot is no longer in it: such an event
    /// has no sequence number, and [`is_removed`](Self::is_removed) is
    /// true.
    GuildDelete => GuildDelete(rda_model::gateway::UnavailableGuild),
        old Guild(rda_model::guild::Guild);
    /// A user left or was removed from a guild (`GUILD_MEMBER_REMOVE`;
    /// privileged intent `GUILD_MEMBERS`). `old` needs the member kept by
    /// [`CachePolicy::members`] (by
    /// default only the bot's own membership is) and is only there with
    /// the `cache` feature.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::members`]: crate::cache::CachePolicy::members")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::members`]: crate#feature-flags")]
    GuildMemberRemove => GuildMemberRemove(rda_model::gateway::GuildMemberRemove),
        #[cfg(feature = "cache")] old Member(rda_cache::CachedMember);
    /// A thread was deleted (`THREAD_DELETE`). The payload has only the
    /// IDs and the type; `old` is the thread as the cache had it (active
    /// threads are always cached; archived ones may have been swept).
    ThreadDelete => ThreadDelete(rda_model::gateway::ThreadDelete),
        old Thread(rda_model::channel::Thread);
    /// A role was deleted (`GUILD_ROLE_DELETE`). The payload has only the
    /// IDs; `old` is the role as the cache had it (roles are always
    /// cached).
    GuildRoleDelete => GuildRoleDelete(rda_model::gateway::GuildRoleDelete),
        old Role(rda_model::guild::GuildRole);
    /// An invite was deleted (`INVITE_DELETE`). Discord sends it only while
    /// the bot has Manage Channels in the invite's channel. `old` needs
    /// [`CachePolicy::invites`] (off by
    /// default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::invites`]: crate::cache::CachePolicy::invites")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::invites`]: crate#feature-flags")]
    InviteDelete => InviteDelete(rda_model::gateway::InviteDelete),
        old Invite(rda_model::gateway::InviteCreate);
    /// A scheduled event was deleted (`GUILD_SCHEDULED_EVENT_DELETE`). `old`
    /// is the event as the cache had it (scheduled events are always
    /// cached).
    GuildScheduledEventDelete => GuildScheduledEventDelete(rda_model::scheduled_event::AnyScheduledEvent),
        old ScheduledEvent(rda_model::scheduled_event::AnyScheduledEvent);
    /// A stage instance was deleted (a stage ended) (`STAGE_INSTANCE_DELETE`).
    /// `old` is the instance as the cache had it (stage instances are
    /// always cached).
    StageInstanceDelete => StageInstanceDelete(rda_model::channel::StageInstance),
        old StageInstance(rda_model::channel::StageInstance);
    /// A soundboard sound was deleted (`GUILD_SOUNDBOARD_SOUND_DELETE`). The
    /// payload has only the IDs; `old` needs
    /// [`CachePolicy::soundboard_sounds`]
    /// (off by default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::soundboard_sounds`]: crate::cache::CachePolicy::soundboard_sounds")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::soundboard_sounds`]: crate#feature-flags")]
    GuildSoundboardSoundDelete => GuildSoundboardSoundDelete(rda_model::gateway::GuildSoundboardSoundDelete),
        old SoundboardSound(rda_model::guild::SoundboardSound);
    /// An auto moderation rule was deleted (`AUTO_MODERATION_RULE_DELETE`).
    /// Discord sends it only while the bot has Manage Server.
    /// `old` needs
    /// [`CachePolicy::automod_rules`]
    /// (off by default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::automod_rules`]: crate::cache::CachePolicy::automod_rules")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::automod_rules`]: crate#feature-flags")]
    AutoModerationRuleDelete => AutoModerationRuleDelete(rda_model::automod::AutoModerationRule),
        old AutoModerationRule(rda_model::automod::AutoModerationRule);
    /// An integration was removed from a guild (`INTEGRATION_DELETE`). The
    /// payload has only the IDs; `old` needs
    /// [`CachePolicy::integrations`]
    /// (off by default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::integrations`]: crate::cache::CachePolicy::integrations")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::integrations`]: crate#feature-flags")]
    IntegrationDelete => IntegrationDelete(rda_model::gateway::IntegrationDelete),
        old Integration(rda_model::gateway::GatewayIntegration);
    /// An entitlement was deleted (`ENTITLEMENT_DELETE`), for example after a
    /// refund. One that runs out is not deleted. `old` needs
    /// [`CachePolicy::entitlements`]
    /// (on by default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::entitlements`]: crate::cache::CachePolicy::entitlements")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::entitlements`]: crate#feature-flags")]
    EntitlementDelete => EntitlementDelete(rda_model::monetization::Entitlement),
        old Entitlement(rda_model::monetization::Entitlement);
    /// A subscription was deleted (`SUBSCRIPTION_DELETE`). `old` needs
    /// [`CachePolicy::subscriptions`]
    /// (on by default).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::subscriptions`]: crate::cache::CachePolicy::subscriptions")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::subscriptions`]: crate#feature-flags")]
    SubscriptionDelete => SubscriptionDelete(rda_model::monetization::Subscription),
        old Subscription(rda_model::monetization::Subscription);
}

impl GuildDelete {
    /// Whether the guild is only unavailable, because of an outage: the bot
    /// is still in it, and a `GUILD_CREATE` follows when it is back. The
    /// cache keeps its data meanwhile.
    pub fn is_unavailable(&self) -> bool {
        // discord: developers/events/gateway-events.mdx, "Guild Delete":
        // `unavailable` set means an outage; unset means the bot left or
        // was removed.
        self.payload.unavailable == Some(true)
    }

    /// Whether the bot left the guild or was removed from it (kicked, or
    /// the guild was deleted). The cache drops the guild's data.
    pub fn is_removed(&self) -> bool {
        !self.is_unavailable()
    }
}

/// A channel was deleted (`CHANNEL_DELETE`).
///
/// `old` is the guild channel as the cache had it (channels are always
/// cached). The bot may have had the channel only in obfuscated form
/// (it could not see the channel, so Discord sent only its ID, type,
/// position and parent): then `old` is `None` and
/// [`old_obfuscated`] holds those fields as the
/// cache kept them (with the `cache` feature). At most one of the two is
/// set. Both are `None` for DM channels, for a channel the cache never
/// had, when the event was a repeat, and when the event came through a
/// stream or a wait rather than a handler. The payload is always there.
///
#[cfg_attr(feature = "cache", doc = "[`old_obfuscated`]: Self::old_obfuscated")]
#[cfg_attr(
    not(feature = "cache"),
    doc = "[`old_obfuscated`]: crate#feature-flags"
)]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ChannelDelete {
    payload: Arc<rda_model::channel::Channel>,
    /// The deleted channel as the cache last had it, if the bot could see
    /// it.
    pub old: Option<Arc<rda_model::guild::GuildChannel>>,
    /// The deleted channel's reliable fields as the cache last had them,
    /// if the bot could not see it.
    #[cfg(feature = "cache")]
    pub old_obfuscated: Option<rda_cache::ObfuscatedChannel>,
}

impl ChannelDelete {
    /// Discord's payload.
    pub fn payload(&self) -> &rda_model::channel::Channel {
        &self.payload
    }

    /// Discord's payload, shared.
    pub fn into_payload(self) -> Arc<rda_model::channel::Channel> {
        self.payload
    }
}

impl Deref for ChannelDelete {
    type Target = rda_model::channel::Channel;

    /// Discord's payload.
    fn deref(&self) -> &rda_model::channel::Channel {
        &self.payload
    }
}

impl Event for ChannelDelete {
    const KINDS: &'static [EventKind] = &[EventKind::ChannelDelete];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Self::from_shared(dispatch, &Shared::default())
    }
}

impl EventImpl for ChannelDelete {
    fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
        match dispatch {
            DispatchEvent::ChannelDelete(payload) => Some(Self {
                payload: shared.data(&**payload),
                old: None,
                #[cfg(feature = "cache")]
                old_obfuscated: None,
            }),
            _ => None,
        }
    }

    #[cfg(feature = "cache")]
    fn with_old(mut self, old: &rda_cache::OldValue) -> Self {
        match old {
            rda_cache::OldValue::Channel(old) => self.old = Some(Arc::clone(old)),
            rda_cache::OldValue::ObfuscatedChannel(old) => self.old_obfuscated = Some(**old),
            _ => {}
        }
        self
    }
}

/// Several messages were deleted at once (`MESSAGE_DELETE_BULK`), for
/// example by a moderation bot clearing a channel.
///
/// `old` holds the deleted messages the message cache had, in the order of
/// the payload's `ids`; messages it did not have are missing from it, so
/// compare the two to find them. It needs the message cache
/// ([`CachePolicy::messages`], off by
/// default) and the `cache` feature, and is empty when the cache had none
/// of them, the event was a repeat, or the event came through a stream or
/// a wait rather than a handler.
///
#[cfg_attr(
    feature = "cache",
    doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages"
)]
#[cfg_attr(
    not(feature = "cache"),
    doc = "[`CachePolicy::messages`]: crate#feature-flags"
)]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MessageDeleteBulk {
    payload: Arc<rda_model::gateway::MessageDeleteBulk>,
    /// The deleted messages the cache had, in the order of the IDs.
    #[cfg(feature = "cache")]
    pub old: Vec<Arc<rda_cache::CachedMessage>>,
}

impl MessageDeleteBulk {
    /// Discord's payload.
    pub fn payload(&self) -> &rda_model::gateway::MessageDeleteBulk {
        &self.payload
    }

    /// Discord's payload, shared.
    pub fn into_payload(self) -> Arc<rda_model::gateway::MessageDeleteBulk> {
        self.payload
    }
}

impl Deref for MessageDeleteBulk {
    type Target = rda_model::gateway::MessageDeleteBulk;

    /// Discord's payload.
    fn deref(&self) -> &rda_model::gateway::MessageDeleteBulk {
        &self.payload
    }
}

impl Event for MessageDeleteBulk {
    const KINDS: &'static [EventKind] = &[EventKind::MessageDeleteBulk];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Self::from_shared(dispatch, &Shared::default())
    }
}

impl EventImpl for MessageDeleteBulk {
    fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
        match dispatch {
            DispatchEvent::MessageDeleteBulk(payload) => Some(Self {
                payload: shared.data(&**payload),
                #[cfg(feature = "cache")]
                old: Vec::new(),
            }),
            _ => None,
        }
    }

    #[cfg(feature = "cache")]
    fn with_old(mut self, old: &rda_cache::OldValue) -> Self {
        if let rda_cache::OldValue::Messages(old) = old {
            self.old = Vec::clone(old);
        }
        self
    }
}
