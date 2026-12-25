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
//! A use never waits for itself: when a `#[group]` and its subcommand have
//! limits of the same name, the use counts once.
//!
//! A user who closes a form that a command waits for (`ctx.modal::<..>()`)
//! does not lock themselves out. Discord tells nobody that they closed it,
//! but their next use of the command, not possible behind an open form,
//! ends that wait with
//! [`ErrorKind::WaitTimedOut`](crate::error::ErrorKind::WaitTimedOut) and
//! takes the slot.
//!
//! The slot is held until the handler returns. Checks run first, and the
//! cooldown is counted once the slot is taken: a use refused because others
//! are running costs the user nothing.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use crate::sync::{Either, OwnedSemaphorePermit, Semaphore, first};
use rda_base::time::Clock;
use rda_model::id::{ChannelId, GuildId, UserId};

use super::cooldown::{CooldownKey, CooldownScope};
use super::one_use::OneUse;

/// The message for a use rejected by a full [`Concurrency`] limit.
pub const ALREADY_RUNNING: &str = "This is already running here. Try again when it finishes.";

/// How long a use waits for the slot of one that stopped waiting for its
/// form: that one only has to return. A new form has to open within 3
/// seconds, so it is not worth waiting longer.
const GIVEN_UP_WAIT: Duration = Duration::from_secs(1);

/// The slots of each key.
type Slots = Arc<Mutex<HashMap<CooldownKey, KeySlots>>>;

/// The slots of one key.
struct KeySlots {
    semaphore: Arc<Semaphore>,
    /// The slots taken; some may be free again.
    taken: Vec<Weak<Slot>>,
}

/// A limit of `limit` uses running at once for each key. See the
/// [module documentation](self).
pub struct Concurrency {
    scope: CooldownScope,
    limit: NonZeroU32,
    queue: bool,
    name: Option<Box<str>>,
    slots: Slots,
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
        let semaphore = self.semaphore(key);
        let permit = if self.queue {
            semaphore.acquire_arc().await
        } else {
            semaphore.try_acquire_arc()?
        };
        Some(self.taken(key, semaphore, permit, None))
    }

    /// [`acquire`](Self::acquire) for `this` use by `user`, which is let in
    /// again when it has a slot. When the limit is full because of a form
    /// `user` closed, that slot comes free; `clock` tells the time, and is
    /// `None` for a use that says nothing about forms.
    pub(crate) async fn acquire_for(
        &self,
        key: CooldownKey,
        this: &Arc<OneUse>,
        user: UserId,
        clock: Option<&dyn Clock>,
    ) -> Option<ConcurrencyPermit> {
        let taken = self.taken_slots(key);
        if let Some(slot) = taken.iter().find(|slot| slot.is_of(this)) {
            return Some(ConcurrencyPermit(Arc::clone(slot)));
        }
        let semaphore = self.semaphore(key);
        if let Some(permit) = semaphore.try_acquire_arc() {
            return Some(self.taken(key, semaphore, permit, Some(this)));
        }
        let given_up = clock.filter(|clock| {
            let now = clock.mono();
            taken
                .iter()
                .filter_map(|slot| slot.this.upgrade())
                .any(|holder| holder.form.give_up(user, now))
        });
        // They keep their slots taken.
        drop(taken);
        let permit = if self.queue {
            semaphore.acquire_arc().await
        } else {
            let wait = given_up?.sleep(GIVEN_UP_WAIT);
            match first(semaphore.acquire_arc(), wait).await {
                Either::Left(permit) => permit,
                Either::Right(()) => return None,
            }
        };
        Some(self.taken(key, semaphore, permit, Some(this)))
    }

    /// The semaphore of `key`.
    fn semaphore(&self, key: CooldownKey) -> Arc<Semaphore> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        let limit = usize::try_from(self.limit.get()).unwrap_or(usize::MAX);
        let slots = slots.entry(key).or_insert_with(|| KeySlots {
            semaphore: Arc::new(Semaphore::new(limit)),
            taken: Vec::new(),
        });
        Arc::clone(&slots.semaphore)
    }

    /// The slots of `key` that are taken. Drop them soon, and never with
    /// the lock held: the last one to go frees its slot, which locks.
    fn taken_slots(&self, key: CooldownKey) -> Vec<Arc<Slot>> {
        let slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.get(&key).map_or_else(Vec::new, |slots| {
            slots.taken.iter().filter_map(Weak::upgrade).collect()
        })
    }

    /// The slot that `permit` of `semaphore` stands for, noted as taken by
    /// `this` use.
    fn taken(
        &self,
        key: CooldownKey,
        semaphore: Arc<Semaphore>,
        permit: OwnedSemaphorePermit,
        this: Option<&Arc<OneUse>>,
    ) -> ConcurrencyPermit {
        let slot = Arc::new(Slot {
            permit: Some(permit),
            semaphore,
            key,
            slots: Arc::clone(&self.slots),
            this: this.map_or_else(Weak::new, Arc::downgrade),
        });
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slots) = slots.get_mut(&key) {
            slots.taken.retain(|slot| slot.strong_count() > 0);
            slots.taken.push(Arc::downgrade(&slot));
        }
        ConcurrencyPermit(slot)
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
pub struct ConcurrencyPermit(Arc<Slot>);

/// A slot that is taken, until the last permit for it is dropped: a use has
/// one for each of its handlers with the same limit.
struct Slot {
    permit: Option<OwnedSemaphorePermit>,
    semaphore: Arc<Semaphore>,
    key: CooldownKey,
    slots: Slots,
    /// The use that took it, when known.
    this: Weak<OneUse>,
}

impl Slot {
    fn is_of(&self, this: &Arc<OneUse>) -> bool {
        std::ptr::eq(self.this.as_ptr(), Arc::as_ptr(this))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        drop(self.permit.take());
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        // Only the map and this slot hold the semaphore: nobody runs or
        // waits for the key, so it can go (memory stays bounded by active
        // keys). Checked under the lock, so no new user slips in between.
        if Arc::strong_count(&self.semaphore) == 2
            && slots
                .get(&self.key)
                .is_some_and(|stored| Arc::ptr_eq(&stored.semaphore, &self.semaphore))
        {
            slots.remove(&self.key);
        }
    }
}

impl std::fmt::Debug for ConcurrencyPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConcurrencyPermit")
            .field("key", &self.0.key)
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
    async fn a_use_that_has_a_slot_is_let_in_again() {
        let limit = Concurrency::global(1).queue();
        let (this, other) = (Arc::<OneUse>::default(), Arc::<OneUse>::default());
        let ada = UserId::new(1).unwrap();
        let key = CooldownKey::Global;
        let outer = limit.acquire_for(key, &this, ada, None).await.unwrap();
        let inner = limit.acquire_for(key, &this, ada, None).await.unwrap();
        drop(outer);
        assert_eq!(limit.active_keys(), 1, "the inner handler still runs");
        let mut waiting = Box::pin(limit.acquire_for(key, &other, ada, None));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waiting.as_mut().poll(&mut cx).is_pending());
        drop(inner);
        drop(waiting.await.expect("the slot is free"));
        assert_eq!(limit.active_keys(), 0);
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
