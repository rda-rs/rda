//! Entitlements, kept once for all shards.
//!
//! Entitlement events carry no guild the bot must be in (most belong to a
//! user), so entitlements are not part of any guild's data. Like users,
//! they are written by every shard's task; updates are last-writer-wins.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_model::id::{EntitlementId, GuildId, UserId};
use rda_model::monetization::Entitlement;

use crate::Cache;

/// The global entitlement map.
pub(crate) type Entitlements = crate::ConcurrentMap<EntitlementId, Arc<Entitlement>>;

impl Cache {
    /// Entitlement `id`, if cached.
    ///
    /// The cache keeps entitlements from the `ENTITLEMENT_CREATE` and
    /// `ENTITLEMENT_UPDATE` gateway events (unless
    /// [`CachePolicy::entitlements`](crate::CachePolicy::entitlements) is
    /// off) and drops them on `ENTITLEMENT_DELETE`, when they are marked
    /// deleted or consumed, or when
    /// [`Sweeper::ExpiredEntitlements`](crate::Sweeper::ExpiredEntitlements)
    /// finds them ended, consumed or deleted. It starts empty:
    /// entitlements that existed before the bot connected are not in it
    /// until an event about them arrives. For a complete answer, list them
    /// from Discord.
    ///
    /// Consuming an entitlement does not change the cache: Discord does
    /// not document an `ENTITLEMENT_UPDATE` for a consume, so a consumed
    /// entitlement stays cached, still showing `consumed` unset, until an
    /// event about it arrives. Check `consumed` with Discord, or keep your
    /// own record, when it matters.
    pub fn entitlement(&self, id: EntitlementId) -> Option<Arc<Entitlement>> {
        self.entitlements.pin().get(&id).cloned()
    }

    /// The cached entitlements of user `user`, in no particular order.
    /// It visits every cached entitlement. It may still list an
    /// entitlement the bot consumed (see [`entitlement`](Self::entitlement)).
    /// See
    /// [`entitlement`](Self::entitlement) for what the cache holds.
    pub fn user_entitlements(&self, user: UserId) -> Vec<Arc<Entitlement>> {
        self.entitlements_where(|entitlement| entitlement.user_id == Some(user))
    }

    /// The cached entitlements of guild `guild`, in no particular order.
    /// It visits every cached entitlement. See
    /// [`entitlement`](Self::entitlement) for what the cache holds.
    pub fn guild_entitlements(&self, guild: GuildId) -> Vec<Arc<Entitlement>> {
        self.entitlements_where(|entitlement| entitlement.guild_id == Some(guild))
    }

    /// How many entitlements the cache holds.
    pub fn entitlement_count(&self) -> usize {
        self.entitlements.len()
    }

    fn entitlements_where(&self, keep: impl Fn(&Entitlement) -> bool) -> Vec<Arc<Entitlement>> {
        self.entitlements
            .pin()
            .values()
            .filter(|entitlement| keep(entitlement))
            .cloned()
            .collect()
    }

    /// Stores `entitlement` from a create or update event, or drops it
    /// once Discord marks it deleted or consumed.
    pub(crate) fn entitlement_upsert(&self, entitlement: &Entitlement) {
        if !self.policy.entitlements {
            return;
        }
        let entitlements = self.entitlements.pin();
        if gone(entitlement) {
            entitlements.remove(&entitlement.id);
        } else {
            entitlements.insert(entitlement.id, Arc::new(entitlement.clone()));
        }
    }

    /// Drops `entitlement` after a delete event.
    pub(crate) fn entitlement_remove(&self, entitlement: &Entitlement) {
        self.entitlements.pin().remove(&entitlement.id);
    }

    /// Removes the entitlements that ended at or before `now`, and those
    /// consumed or deleted; returns how many. An entry replaced meanwhile
    /// by a newer event (a renewal moves `ends_at`) is checked again and
    /// kept.
    pub(crate) fn sweep_expired_entitlements(&self, now: Wall) -> usize {
        // A consumed entitlement has no `ends_at`: without this it would
        // stay forever.
        let ended = |entitlement: &Entitlement| {
            gone(entitlement)
                || entitlement
                    .ends_at
                    .is_some_and(|end| end.as_unix_millis() <= now.as_unix_millis())
        };
        let entitlements = self.entitlements.pin();
        let candidates: Vec<EntitlementId> = entitlements
            .iter()
            .filter(|(_, entitlement)| ended(entitlement))
            .map(|(id, _)| *id)
            .collect();
        candidates
            .into_iter()
            .filter(|id| {
                matches!(
                    entitlements.remove_if(id, |_, entitlement| ended(entitlement)),
                    Ok(Some(_))
                )
            })
            .count()
    }
}

/// Whether `entitlement` no longer grants anything whatever the time:
/// deleted (refunded, for example) or consumed.
// discord: developers/resources/entitlement.mdx, "Entitlement Object"
fn gone(entitlement: &Entitlement) -> bool {
    entitlement.deleted || entitlement.consumed == Some(true)
}
