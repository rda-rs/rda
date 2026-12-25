//! Concurrency limits: how many uses of a command may run at once.
//!
//! A [`Concurrency`] allows `limit` uses to run at the same time for each
//! key (per user, member, channel, server or everyone; the keys are those
//! of [cooldowns](super::cooldown)). On a command it is set with the
//! `concurrency` key:
//!
//! ```ignore
//! #[rda::command(concurrency = per_guild(1))]          // one at a time per server
//! #[rda::command(concurrency = global(3).queue())]     // three at once; others wait
//! ```
//!
//! By default a use over the limit is rejected at once with the user error
//! "This is already running here."; with [`queue`](Concurrency::queue) it
//! waits for a slot instead (the wait counts against the handler's time).
//! `#[component]` and `#[modal]` take the same key. Each handler counts for
//! itself, unless several give their limit the same
//! [name](Concurrency::named): then they take turns with one another.
//!
//! ```ignore
//! // A member's quick clicks on any of these run one after the other.
//! #[rda::component("role:{role}", concurrency = per_member(1).queue().named("roles"))]
//! #[rda::component("roles:clear", concurrency = per_member(1).queue().named("roles"))]
//! ```
//!
//! The slot is held until the handler returns. Checks run first, and the
//! cooldown is counted once the slot is taken: a use refused because others
//! are running costs the user nothing.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use crate::sync::{OwnedSemaphorePermit, Semaphore};
use rda_model::id::{ChannelId, GuildId, UserId};

use super::cooldown::{CooldownKey, CooldownScope};

/// The message for a use rejected by a full [`Concurrency`] limit.
pub const ALREADY_RUNNING: &str = "This is already running here. Try again when it finishes.";

/// A limit of `limit` uses running at once for each key. See the
/// [module documentation](self).
pub struct Concurrency {
    scope: CooldownScope,
    limit: NonZeroU32,
    queue: bool,
    name: Option<Box<str>>,
    slots: Arc<Mutex<HashMap<CooldownKey, Arc<Semaphore>>>>,
}

impl Concurrency {
    fn new(scope: CooldownScope, limit: u32) -> Self {
        Self {
            scope,
            limit: NonZeroU32::new(limit).unwrap_or(NonZeroU32::MIN),
            queue: false,
            name: None,
            slots: Arc::default(),
        }
    }

    /// `limit` uses at once for everyone together. Zero counts as one.
    pub fn global(limit: u32) -> Self {
        Self::new(CooldownScope::Global, limit)
    }

    /// `limit` uses at once for each user.
    pub fn per_user(limit: u32) -> Self {
        Self::new(CooldownScope::User, limit)
    }

    /// `limit` uses at once for each user in each server (per user in DMs).
    pub fn per_member(limit: u32) -> Self {
        Self::new(CooldownScope::Member, limit)
    }

    /// `limit` uses at once in each channel.
    pub fn per_channel(limit: u32) -> Self {
        Self::new(CooldownScope::Channel, limit)
    }

    /// `limit` uses at once in each server (per user in DMs).
    pub fn per_guild(limit: u32) -> Self {
        Self::new(CooldownScope::Guild, limit)
    }

    /// Makes a use over the limit wait for a slot instead of being
    /// rejected.
    #[must_use]
    pub fn queue(self) -> Self {
        self.queue_if(true)
    }

    /// Makes a use over the limit wait like [`queue`](Self::queue) if
    /// `condition` is true and rejects it if it is false.
    #[must_use]
    pub fn queue_if(mut self, condition: bool) -> Self {
        self.queue = condition;
        self
    }

    /// Names the limit, for the `concurrency` key: handlers whose limits
    /// have the same name share one, so a command, its buttons and its
    /// forms can take turns. Give all of them the same settings; those of
    /// the handler used first count.
    #[must_use]
    pub fn named(mut self, name: impl Into<Box<str>>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The name given with [`named`](Self::named).
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// What uses are counted by.
    pub fn scope(&self) -> CooldownScope {
        self.scope
    }

    /// The uses allowed at once per key.
    pub fn limit(&self) -> u32 {
        self.limit.get()
    }

    /// Whether uses over the limit wait.
    pub fn queues(&self) -> bool {
        self.queue
    }

    /// The key a use by `user`, in `guild` and `channel` if any, counts
    /// against; the same rules as [`Cooldown::key`](super::cooldown::Cooldown::key).
    pub fn key(
        &self,
        user: UserId,
        guild: Option<GuildId>,
        channel: Option<ChannelId>,
    ) -> CooldownKey {
        super::cooldown::key_for(self.scope, user, guild, channel)
    }

    /// Takes a slot for `key`: at once, or after waiting when the limit
    /// [queues](Self::queue). `None` when the limit is full and does not
    /// queue. The slot is free again when the returned permit is dropped.
    pub async fn acquire(&self, key: CooldownKey) -> Option<ConcurrencyPermit> {
        let semaphore = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let limit = usize::try_from(self.limit.get()).unwrap_or(usize::MAX);
            Arc::clone(
                slots
                    .entry(key)
                    .or_insert_with(|| Arc::new(Semaphore::new(limit))),
            )
        };
        let permit = if self.queue {
            semaphore.acquire_arc().await
        } else {
            semaphore.try_acquire_arc()?
        };
        Some(ConcurrencyPermit {
            permit: Some(permit),
            semaphore,
            key,
            slots: Arc::clone(&self.slots),
        })
    }

    /// How many keys have uses running or waiting.
    pub fn active_keys(&self) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl std::fmt::Debug for Concurrency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Concurrency")
            .field("scope", &self.scope)
            .field("limit", &self.limit)
            .field("queue", &self.queue)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A running use's slot in a [`Concurrency`] limit; dropping it frees the
/// slot.
#[must_use = "the slot is freed as soon as the permit is dropped"]
pub struct ConcurrencyPermit {
    permit: Option<OwnedSemaphorePermit>,
    semaphore: Arc<Semaphore>,
    key: CooldownKey,
    slots: Arc<Mutex<HashMap<CooldownKey, Arc<Semaphore>>>>,
}

impl Drop for ConcurrencyPermit {
    fn drop(&mut self) {
        drop(self.permit.take());
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        // Only the map and this permit hold the semaphore: nobody runs or
        // waits for the key, so it can go (memory stays bounded by active
        // keys). Checked under the lock, so no new user slips in between.
        if Arc::strong_count(&self.semaphore) == 2
            && slots
                .get(&self.key)
                .is_some_and(|stored| Arc::ptr_eq(stored, &self.semaphore))
        {
            slots.remove(&self.key);
        }
    }
}

impl std::fmt::Debug for ConcurrencyPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConcurrencyPermit")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// The concurrency limits of commands declared with the `concurrency` key,
/// created on first use and kept by the router.
#[derive(Default)]
pub(crate) struct CommandConcurrency(Mutex<Limits>);

#[derive(Default)]
struct Limits {
    by_handler: HashMap<std::any::TypeId, Arc<Concurrency>>,
    by_name: HashMap<Box<str>, Arc<Concurrency>>,
}

impl CommandConcurrency {
    /// The limit of the command `id`, made by `make` the first time.
    pub(crate) fn get(
        &self,
        id: std::any::TypeId,
        make: impl FnOnce() -> Concurrency,
    ) -> Arc<Concurrency> {
        let mut limits = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(limit) = limits.by_handler.get(&id) {
            return Arc::clone(limit);
        }
        let made = Arc::new(make());
        let limit = match &made.name {
            Some(name) => Arc::clone(
                limits
                    .by_name
                    .entry(name.clone())
                    .or_insert_with(|| Arc::clone(&made)),
            ),
            None => made,
        };
        limits.by_handler.insert(id, Arc::clone(&limit));
        limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_with_a_condition_matches_the_plain_setter() {
        assert!(Concurrency::per_user(1).queue_if(true).queues());
        assert!(!Concurrency::per_user(1).queue().queue_if(false).queues());
    }

    fn user(id: u64) -> CooldownKey {
        CooldownKey::User(UserId::new(id).unwrap())
    }

    #[test]
    fn limits_of_the_same_name_are_one() {
        use std::any::TypeId;

        let limits = CommandConcurrency::default();
        let shared = || Concurrency::per_user(1).named("roles");
        let first = limits.get(TypeId::of::<u8>(), shared);
        assert!(Arc::ptr_eq(
            &first,
            &limits.get(TypeId::of::<u16>(), shared)
        ));
        let own = limits.get(TypeId::of::<u32>(), || Concurrency::per_user(1));
        assert!(!Arc::ptr_eq(&first, &own));
        assert!(Arc::ptr_eq(&own, &limits.get(TypeId::of::<u32>(), shared)));
    }

    #[tokio::test]
    async fn a_full_limit_rejects_and_frees_slots_on_drop() {
        let limit = Concurrency::per_user(1);
        let first = limit.acquire(user(1)).await.expect("a free slot");
        assert!(limit.acquire(user(1)).await.is_none(), "the limit is full");
        let other = limit.acquire(user(2)).await;
        assert!(other.is_some(), "keys are separate");
        drop((first, other));
        assert_eq!(limit.active_keys(), 0, "idle keys are removed");
        assert!(limit.acquire(user(1)).await.is_some());
    }

    #[tokio::test]
    async fn a_queued_limit_waits_for_a_slot() {
        let limit = Arc::new(Concurrency::global(1).queue());
        let first = limit.acquire(CooldownKey::Global).await.unwrap();
        let waiting = tokio::spawn({
            let limit = Arc::clone(&limit);
            async move { limit.acquire(CooldownKey::Global).await.is_some() }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(first);
        assert!(waiting.await.unwrap());
    }
}
