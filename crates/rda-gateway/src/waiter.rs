//! The waiter registry: code that waits for a gateway event or an
//! interaction registers here, and the feeders hand it matching items
//! before the items reach any handler lane.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! Feeding waiters ahead of the lanes is what keeps a handler that waits for
//! an event (a collector, `voice.join`, member chunks, `wait_ready`) from
//! deadlocking on an event queued behind itself. There is one registry per
//! client and two feeders: the processing task for gateway events and the
//! interaction worker for interactions.
//!
//! Rules:
//! - A waiter is registered the moment it is created, so nothing arriving
//!   between creation and the first poll is missed.
//! - Every waiter has a timeout (at most 15 minutes) and is removed when its
//!   [`Subscription`] is dropped.
//! - Waiters are indexed by [`WaitKey`]; a feed looks only at the waiters
//!   under the item's keys (plus unkeyed ones).
//! - Filters run outside the registry lock and inside `catch_unwind`; a
//!   filter that panics removes its waiter.
//! - Delivery never waits: a waiter whose buffer is full ends with
//!   [`EndReason::Overflow`].
//! - Shared items (messages, reactions) go to every matching waiter;
//!   exclusive items (interactions) to the first matching exclusive waiter
//!   only, and come back to the caller when no waiter takes them.

use std::collections::HashMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use tokio::sync::mpsc;

/// The default timeout of a waiter.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The longest timeout a waiter may have.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// The default number of waiters in a registry.
pub const DEFAULT_TOTAL_CAP: usize = 50_000;
/// The default number of waiters per user.
pub const DEFAULT_USER_CAP: usize = 16;

/// What a waiter is indexed by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WaitKey {
    /// Items about a message (components, reactions).
    Message(MessageId),
    /// Items in a channel (messages).
    Channel(ChannelId),
    /// Items from a user (modals, user-bound waits).
    User(UserId),
    /// Items in a guild (member chunks, voice states).
    Guild(GuildId),
    /// A modal or component by its custom ID.
    CustomId(String),
}

/// Why a waiter ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EndReason {
    /// The timeout passed.
    Timeout,
    /// The waiter received as many items as it wanted.
    Max,
    /// The waiter's buffer was full when an item arrived.
    Overflow,
    /// The registry shut down.
    Shutdown,
    /// The waiter's filter panicked.
    FilterPanicked,
    /// No matching item arrived for the waiter's idle time. The registry
    /// never ends a waiter for this reason itself; waiters with an idle
    /// time (such as collectors) report it.
    Idle,
    /// The message the waiter was about was deleted, so nothing can
    /// arrive any more.
    Deleted,
}

/// The registry is at a cap; the waiter was not registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapacityExceeded;

impl fmt::Display for CapacityExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("too many open waiters (collectors, menus or modals); let some finish or raise the waiter caps")
    }
}

impl std::error::Error for CapacityExceeded {}

/// How a waiter takes items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mode {
    /// Gets a copy of every matching shared item.
    Shared,
    /// Claims matching exclusive items; each goes to one waiter only.
    Exclusive,
}

/// A waiter's item filter.
type Filter<T> = Box<dyn Fn(&T) -> bool + Send + Sync>;

/// What to wait for.
pub struct WaitOptions<T> {
    keys: Vec<WaitKey>,
    user: Option<UserId>,
    timeout: Duration,
    buffer: usize,
    max_items: Option<u32>,
    mode: Mode,
    filter: Option<Filter<T>>,
}

impl<T> WaitOptions<T> {
    /// Waits in `mode` for items under any of `keys` (no keys: every item),
    /// for at most `timeout` (clamped to [`MAX_TIMEOUT`]).
    pub fn new(mode: Mode, keys: Vec<WaitKey>, timeout: Duration) -> Self {
        Self {
            keys,
            user: None,
            timeout: timeout.min(MAX_TIMEOUT),
            buffer: 16,
            max_items: None,
            mode,
            filter: None,
        }
    }

    /// Counts the waiter against `user`'s cap.
    pub fn user(mut self, user: UserId) -> Self {
        self.user = Some(user);
        self
    }

    /// How many undelivered items the waiter may hold (at least 1).
    pub fn buffer(mut self, items: usize) -> Self {
        self.buffer = items.max(1);
        self
    }

    /// Ends the waiter after `items` items.
    pub fn max_items(mut self, items: u32) -> Self {
        self.max_items = Some(items.max(1));
        self
    }

    /// Takes only items `filter` accepts. Keep it fast: it runs on the
    /// feeder's task for every candidate item.
    pub fn filter(mut self, filter: impl Fn(&T) -> bool + Send + Sync + 'static) -> Self {
        self.filter = Some(Box::new(filter));
        self
    }
}

struct Waiter<T> {
    id: u64,
    keys: Vec<WaitKey>,
    user: Option<UserId>,
    mode: Mode,
    filter: Option<Filter<T>>,
    sender: mpsc::Sender<T>,
    remaining: Option<AtomicU32>,
    end: Arc<Mutex<Option<EndReason>>>,
}

impl<T> Waiter<T> {
    fn end(&self, reason: EndReason) {
        end(&self.end, reason);
    }
}

/// Records the first reason a waiter ended.
fn end(slot: &Mutex<Option<EndReason>>, reason: EndReason) {
    lock(slot).get_or_insert(reason);
}

struct Index<T> {
    waiters: HashMap<u64, Arc<Waiter<T>>>,
    by_key: HashMap<WaitKey, Vec<u64>>,
    unkeyed: Vec<u64>,
    per_user: HashMap<UserId, usize>,
    shut_down: bool,
}

struct Inner<T> {
    index: Mutex<Index<T>>,
    next_id: AtomicU64,
    rejected: AtomicU64,
    total_cap: usize,
    user_cap: usize,
    clock: Arc<dyn Clock>,
}

/// The waiter registry for items of type `T`.
pub struct Registry<T> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for Registry<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> fmt::Debug for Registry<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("waiters", &lock(&self.inner.index).waiters.len())
            .finish()
    }
}

impl<T: Send + 'static> Registry<T> {
    /// A registry with the default caps.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_caps(clock, DEFAULT_TOTAL_CAP, DEFAULT_USER_CAP)
    }

    /// A registry with at most `total` waiters, `per_user` of them for one
    /// user.
    pub fn with_caps(clock: Arc<dyn Clock>, total: usize, per_user: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                index: Mutex::new(Index {
                    waiters: HashMap::new(),
                    by_key: HashMap::new(),
                    unkeyed: Vec::new(),
                    per_user: HashMap::new(),
                    shut_down: false,
                }),
                next_id: AtomicU64::new(1),
                rejected: AtomicU64::new(0),
                total_cap: total,
                user_cap: per_user,
                clock,
            }),
        }
    }

    /// The clock the registry times its waiters with; code that adds
    /// its own deadlines on top of a [`Subscription`] uses it too.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// How many waiters are registered.
    pub fn len(&self) -> usize {
        lock(&self.inner.index).waiters.len()
    }

    /// How many waiters were refused at a cap so far.
    pub fn rejected(&self) -> u64 {
        self.inner.rejected.load(Ordering::Relaxed)
    }

    fn reject(&self) -> CapacityExceeded {
        self.inner.rejected.fetch_add(1, Ordering::Relaxed);
        CapacityExceeded
    }

    /// Whether no waiter is registered; feeders can skip work then.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Registers a waiter now.
    ///
    /// # Errors
    ///
    /// [`CapacityExceeded`] at the total or per-user cap.
    pub fn subscribe(&self, options: WaitOptions<T>) -> Result<Subscription<T>, CapacityExceeded> {
        let (sender, receiver) = mpsc::channel(options.buffer);
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let waiter = Arc::new(Waiter {
            id,
            keys: options.keys,
            user: options.user,
            mode: options.mode,
            filter: options.filter,
            sender,
            remaining: options.max_items.map(AtomicU32::new),
            end: Arc::default(),
        });
        let ended = Arc::clone(&waiter.end);
        {
            let mut index = lock(&self.inner.index);
            if index.waiters.len() >= self.inner.total_cap {
                return Err(self.reject());
            }
            if index.shut_down {
                // Not indexed: the sender drops with `waiter` right away, so
                // the subscription ends at once.
                waiter.end(EndReason::Shutdown);
                return Ok(Subscription {
                    deadline: self.inner.clock.mono(),
                    registry: Weak::new(),
                    id,
                    end: ended,
                    receiver,
                });
            }
            if let Some(user) = waiter.user {
                let count = index.per_user.entry(user).or_default();
                if *count >= self.inner.user_cap {
                    return Err(self.reject());
                }
                *count += 1;
            }
            for key in &waiter.keys {
                index.by_key.entry(key.clone()).or_default().push(id);
            }
            if waiter.keys.is_empty() {
                index.unkeyed.push(id);
            }
            index.waiters.insert(id, waiter);
        }
        Ok(Subscription {
            deadline: self.inner.clock.mono().saturating_add(options.timeout),
            registry: Arc::downgrade(&self.inner),
            id,
            end: ended,
            receiver,
        })
    }

    /// Hands a shared item to every matching shared waiter under `keys`.
    /// Returns how many took it.
    pub fn feed_shared(&self, keys: &[WaitKey], item: &T) -> usize
    where
        T: Clone,
    {
        let mut delivered = 0;
        for waiter in self.candidates(keys, Mode::Shared) {
            if self.accepts(&waiter, item) && self.deliver(&waiter, item.clone()).is_ok() {
                delivered += 1;
            }
        }
        delivered
    }

    /// Offers an exclusive item to the matching exclusive waiters under
    /// `keys`, oldest first, until one takes it.
    ///
    /// # Errors
    ///
    /// The item, when no waiter took it; route it normally then.
    pub fn feed_exclusive(&self, keys: &[WaitKey], mut item: T) -> Result<(), T> {
        for waiter in self.candidates(keys, Mode::Exclusive) {
            if !self.accepts(&waiter, &item) {
                continue;
            }
            match self.deliver(&waiter, item) {
                Ok(()) => return Ok(()),
                Err(back) => item = back,
            }
        }
        Err(item)
    }

    /// Ends every waiter registered under `key` for `reason`, whatever
    /// other keys it has, and returns how many there were. Items they
    /// received before are still theirs.
    ///
    /// For a key nothing arrives under any more, such as a deleted message.
    pub fn end_waiters(&self, key: &WaitKey, reason: EndReason) -> usize {
        let waiters: Vec<_> = {
            let index = lock(&self.inner.index);
            let Some(ids) = index.by_key.get(key) else {
                return 0;
            };
            ids.iter()
                .filter_map(|id| index.waiters.get(id))
                .cloned()
                .collect()
        };
        for waiter in &waiters {
            waiter.end(reason);
            // Drops the registry's sender, which wakes the subscription.
            remove(&self.inner, waiter.id);
        }
        waiters.len()
    }

    /// Ends every waiter with [`EndReason::Shutdown`]; later waiters end at
    /// once.
    pub fn shutdown(&self) {
        let waiters: Vec<_> = {
            let mut index = lock(&self.inner.index);
            index.shut_down = true;
            index.by_key.clear();
            index.unkeyed.clear();
            index.per_user.clear();
            index.waiters.drain().map(|(_, waiter)| waiter).collect()
        };
        // Dropping the waiters drops their senders, which wakes the
        // subscriptions.
        for waiter in waiters {
            waiter.end(EndReason::Shutdown);
        }
    }

    /// The live waiters of `mode` under `keys` and the unkeyed ones, oldest
    /// first, copied out so the lock is not held while filters run.
    fn candidates(&self, keys: &[WaitKey], mode: Mode) -> Vec<Arc<Waiter<T>>> {
        let index = lock(&self.inner.index);
        let mut ids: Vec<u64> = keys
            .iter()
            .filter_map(|key| index.by_key.get(key))
            .flatten()
            .chain(&index.unkeyed)
            .copied()
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.iter()
            .filter_map(|id| index.waiters.get(id))
            .filter(|waiter| waiter.mode == mode)
            .cloned()
            .collect()
    }

    fn accepts(&self, waiter: &Arc<Waiter<T>>, item: &T) -> bool {
        let Some(filter) = &waiter.filter else {
            return true;
        };
        match catch_unwind(AssertUnwindSafe(|| filter(item))) {
            Ok(accepted) => accepted,
            Err(_) => {
                waiter.end(EndReason::FilterPanicked);
                remove(&self.inner, waiter.id);
                false
            }
        }
    }

    /// Sends `item` to `waiter` without waiting.
    fn deliver(&self, waiter: &Arc<Waiter<T>>, item: T) -> Result<(), T> {
        match waiter.sender.try_send(item) {
            Ok(()) => {
                if let Some(remaining) = &waiter.remaining
                    && remaining.fetch_sub(1, Ordering::AcqRel) == 1
                {
                    waiter.end(EndReason::Max);
                    remove(&self.inner, waiter.id);
                }
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(item)) => {
                waiter.end(EndReason::Overflow);
                remove(&self.inner, waiter.id);
                Err(item)
            }
            Err(mpsc::error::TrySendError::Closed(item)) => {
                remove(&self.inner, waiter.id);
                Err(item)
            }
        }
    }
}

fn remove<T>(inner: &Inner<T>, id: u64) {
    let mut index = lock(&inner.index);
    let Some(waiter) = index.waiters.remove(&id) else {
        return;
    };
    for key in &waiter.keys {
        if let Some(ids) = index.by_key.get_mut(key) {
            ids.retain(|other| *other != id);
            if ids.is_empty() {
                index.by_key.remove(key);
            }
        }
    }
    index.unkeyed.retain(|other| *other != id);
    if let Some(user) = waiter.user
        && let Some(count) = index.per_user.get_mut(&user)
    {
        *count -= 1;
        if *count == 0 {
            index.per_user.remove(&user);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // No code holding these locks can panic halfway through an update.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registered waiter. Dropping it removes the registration.
pub struct Subscription<T> {
    registry: Weak<Inner<T>>,
    id: u64,
    end: Arc<Mutex<Option<EndReason>>>,
    receiver: mpsc::Receiver<T>,
    deadline: Mono,
}

impl<T> Subscription<T> {
    /// The next item, or `None` once the waiter ended (see
    /// [`end_reason`](Self::end_reason)). Items delivered before the end
    /// are still returned first.
    pub async fn next(&mut self) -> Option<T> {
        // Once the registry let go of the waiter, its sender is gone and
        // `recv` drains what was delivered, then returns `None`.
        let Some(registry) = self.registry.upgrade() else {
            return self.receiver.recv().await;
        };
        let sleep = registry.clock.sleep_until(self.deadline);
        drop(registry);
        tokio::select! {
            item = self.receiver.recv() => item,
            () = sleep => {
                end(&self.end, EndReason::Timeout);
                self.unregister();
                self.receiver.recv().await
            }
        }
    }

    /// Starts the timeout again: the waiter ends `timeout` from now (at most
    /// [`MAX_TIMEOUT`]), however long it has been waiting. Does nothing once
    /// it ended.
    pub fn restart(&mut self, timeout: Duration) {
        if let Some(registry) = self.registry.upgrade() {
            self.deadline = registry
                .clock
                .mono()
                .saturating_add(timeout.min(MAX_TIMEOUT));
        }
    }

    /// Why the waiter ended, once it has.
    pub fn end_reason(&self) -> Option<EndReason> {
        *lock(&self.end)
    }

    fn unregister(&self) {
        if let Some(registry) = self.registry.upgrade() {
            remove(&registry, self.id);
        }
    }
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        self.unregister();
    }
}

impl<T> fmt::Debug for Subscription<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .field("end", &self.end_reason())
            .finish_non_exhaustive()
    }
}
