//! Subscriptions to the application's SKUs, kept once for all shards.
//!
//! Like entitlements, subscription events belong to no guild and are
//! written by every shard's task; updates are last-writer-wins.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_model::id::{SubscriptionId, UserId};
use rda_model::monetization::{Subscription, SubscriptionResponseStatusType};

use crate::Cache;

/// The global subscription map.
pub(crate) type Subscriptions = papaya::HashMap<SubscriptionId, Arc<Subscription>>;

impl Cache {
    /// Subscription `id`, if cached.
    ///
    /// The cache keeps subscriptions from the `SUBSCRIPTION_CREATE` and
    /// `SUBSCRIPTION_UPDATE` gateway events (unless
    /// [`CachePolicy::subscriptions`](crate::CachePolicy::subscriptions)
    /// is off) and drops them on `SUBSCRIPTION_DELETE`, or when
    /// [`Sweeper::ExpiredEntitlements`](crate::Sweeper::ExpiredEntitlements)
    /// finds them inactive with their last period over. It starts empty:
    /// subscriptions that existed before the bot connected are not in it
    /// until an event about them arrives. For a complete answer, list them
    /// from Discord.
    pub fn subscription(&self, id: SubscriptionId) -> Option<Arc<Subscription>> {
        self.subscriptions.pin().get(&id).cloned()
    }

    /// The cached subscriptions of user `user`, in no particular order. It
    /// visits every cached subscription. See
    /// [`subscription`](Self::subscription) for what the cache holds.
    pub fn user_subscriptions(&self, user: UserId) -> Vec<Arc<Subscription>> {
        self.subscriptions
            .pin()
            .values()
            .filter(|subscription| subscription.user_id == user)
            .cloned()
            .collect()
    }

    /// How many subscriptions the cache holds.
    pub fn subscription_count(&self) -> usize {
        self.subscriptions.len()
    }

    /// Stores `subscription` from a create or update event.
    pub(crate) fn subscription_upsert(&self, subscription: &Subscription) {
        if self.policy.subscriptions {
            self.subscriptions
                .pin()
                .insert(subscription.id, Arc::new(subscription.clone()));
        }
    }

    /// Drops `subscription` after a delete event.
    pub(crate) fn subscription_remove(&self, subscription: &Subscription) {
        self.subscriptions.pin().remove(&subscription.id);
    }

    /// Removes the inactive subscriptions whose current period ended at or
    /// before `now`; returns how many. An entry replaced meanwhile by a
    /// newer event (a renewal) is checked again and kept.
    pub(crate) fn sweep_ended_subscriptions(&self, now: Wall) -> usize {
        // discord: developers/resources/subscription.mdx, "Subscription
        // Statuses": INACTIVE is not being charged any more.
        let ended = |subscription: &Subscription| {
            subscription.status == SubscriptionResponseStatusType::Inactive
                && subscription.current_period_end.to_wall() <= now
        };
        let subscriptions = self.subscriptions.pin();
        let candidates: Vec<SubscriptionId> = subscriptions
            .iter()
            .filter(|(_, subscription)| ended(subscription))
            .map(|(id, _)| *id)
            .collect();
        candidates
            .into_iter()
            .filter(|id| {
                matches!(
                    subscriptions.remove_if(id, |_, subscription| ended(subscription)),
                    Ok(Some(_))
                )
            })
            .count()
    }
}
