//! The byte budget: how much received gateway data may wait for processing.
//!
//! Every frame a shard hands on is charged to two budgets: the process-wide
//! budget shared by all shards, and the shard's own fairness cap, so that one
//! shard (say, one receiving a storm of large `GUILD_CREATE`s) cannot take
//! the whole budget. The charge is released when the frame is dropped,
//! wherever that happens. Once the frame is parsed, its charge grows by the
//! size of the event's struct, which for a short message is many times that
//! of its JSON, so the budget stays close to the memory that waiting events
//! really take.
//!
//! Charging never waits: a full budget is reported to the caller. A shard
//! then stops reading its socket for a moment, which is all that a burst such
//! as the `GUILD_CREATE`s of a start needs. When no room comes it applies
//! backpressure: it closes its connection with a resume and waits for the
//! budget to drain to its low watermark. Accounting is in KiB, rounded up, so
//! budgets above 4 GiB fit the counters.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use tokio::sync::Notify;

/// The default fairness cap of one shard: 64 MiB.
pub const DEFAULT_SHARD_CAP: usize = 64 * 1024 * 1024;

/// Below this fraction of a budget, backpressure ends (in percent).
const LOW_WATERMARK_PERCENT: u64 = 25;

/// Above this fraction of a budget, it counts as nearly full (in percent).
const PRESSURE_PERCENT: u64 = 75;

/// A budget value that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidBudget(String);

impl fmt::Display for InvalidBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidBudget {}

/// Which budget was full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BudgetScope {
    /// The process-wide budget.
    Process,
    /// The shard's fairness cap.
    Shard,
}

/// A charge was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BudgetFull {
    /// Which budget was full.
    pub scope: BudgetScope,
}

#[derive(Debug)]
struct Counter {
    used: AtomicU32,
    limit: u32,
    /// How many tasks wait for room that is less than the low watermark.
    /// Releasing wakes them each time, and costs nothing while there are
    /// none.
    waiting: AtomicU32,
    drained: Notify,
}

impl Counter {
    fn new(limit: u32) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicU32::new(0),
            limit,
            waiting: AtomicU32::new(0),
            drained: Notify::new(),
        })
    }

    fn try_add(&self, kib: u32) -> bool {
        // A plain CAS loop: `fetch_update` is deprecated on newer toolchains
        // and its replacement is not available on the MSRV.
        // `SeqCst` here and in `release`: see `Waiting`.
        let mut used = self.used.load(Ordering::SeqCst);
        loop {
            let Some(total) = used.checked_add(kib).filter(|total| *total <= self.limit) else {
                return false;
            };
            match self
                .used
                .compare_exchange_weak(used, total, Ordering::AcqRel, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => used = actual,
            }
        }
    }

    /// Adds `kib` even past the limit.
    fn add(&self, kib: u32) {
        self.used.fetch_add(kib, Ordering::AcqRel);
    }

    fn release(&self, kib: u32) {
        let before = self.used.fetch_sub(kib, Ordering::SeqCst);
        if self.is_low(before - kib) || self.waiting.load(Ordering::SeqCst) > 0 {
            self.drained.notify_waiters();
        }
    }

    fn is_low(&self, used: u32) -> bool {
        u64::from(used) * 100 <= u64::from(self.limit) * LOW_WATERMARK_PERCENT
    }

    fn is_nearly_full(&self) -> bool {
        let used = self.used.load(Ordering::Acquire);
        u64::from(used) * 100 > u64::from(self.limit) * PRESSURE_PERCENT
    }

    async fn wait_low(&self) {
        loop {
            let notified = self.drained.notified();
            let mut notified = std::pin::pin!(notified);
            // Register before checking, so a release in between is not missed.
            notified.as_mut().enable();
            if self.is_low(self.used.load(Ordering::Acquire)) {
                return;
            }
            notified.await;
        }
    }
}

/// Counts a task as waiting for room, for as long as it lives.
///
/// The task announces itself and then looks at the counter once more, while a
/// release lowers the counter and then looks for waiting tasks. All four are
/// `SeqCst`, so at least one of the two sees the other and no wake-up is
/// missed.
struct Waiting<'a>(&'a Counter);

impl<'a> Waiting<'a> {
    fn on(counter: &'a Counter) -> Self {
        counter.waiting.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The process-wide byte budget, shared by all shards of a client.
#[derive(Clone, Debug)]
pub struct ByteBudget {
    counter: Arc<Counter>,
}

impl ByteBudget {
    /// A budget of `bytes`.
    ///
    /// # Errors
    ///
    /// [`InvalidBudget`] when `bytes` is below 1 MiB or above what KiB
    /// accounting holds (4 TiB).
    pub fn new(bytes: u64) -> Result<Self, InvalidBudget> {
        let kib = kib_of(bytes)?;
        if kib < 1024 {
            return Err(InvalidBudget(format!(
                "the byte budget of {bytes} bytes is too small; use at least 1 MiB"
            )));
        }
        Ok(Self {
            counter: Counter::new(kib),
        })
    }

    /// A shard's share of this budget, with its own fairness cap of
    /// `cap_bytes`.
    ///
    /// # Errors
    ///
    /// [`InvalidBudget`] when the cap is larger than the whole budget, or
    /// smaller than `largest_message` (a message that fits no budget could
    /// never be handed on).
    pub fn shard(
        &self,
        cap_bytes: u64,
        largest_message: usize,
    ) -> Result<ShardBudget, InvalidBudget> {
        let cap = kib_of(cap_bytes)?;
        if cap > self.counter.limit {
            return Err(InvalidBudget(format!(
                "the shard cap of {cap_bytes} bytes is larger than the whole byte budget; lower the cap or raise the budget"
            )));
        }
        if u64::from(cap) * 1024 < largest_message as u64 {
            return Err(InvalidBudget(format!(
                "the shard cap of {cap_bytes} bytes is smaller than the largest accepted message ({largest_message} bytes); raise the cap"
            )));
        }
        Ok(ShardBudget {
            process: Arc::clone(&self.counter),
            shard: Counter::new(cap),
        })
    }

    /// KiB in use and the limit.
    pub fn usage_kib(&self) -> (u32, u32) {
        (
            self.counter.used.load(Ordering::Acquire),
            self.counter.limit,
        )
    }
}

/// The budget a shard gets when none is given: a process budget of its own
/// as large as the default shard cap, which is at least the largest message.
pub(crate) fn standalone(largest_message: usize) -> ShardBudget {
    let cap =
        u32::try_from(DEFAULT_SHARD_CAP.max(largest_message).div_ceil(1024)).unwrap_or(u32::MAX);
    ShardBudget {
        process: Counter::new(cap),
        shard: Counter::new(cap),
    }
}

/// One shard's view of the budget.
#[derive(Clone, Debug)]
pub struct ShardBudget {
    process: Arc<Counter>,
    shard: Arc<Counter>,
}

impl ShardBudget {
    /// Charges `bytes` to the shard cap and the process budget.
    ///
    /// # Errors
    ///
    /// [`BudgetFull`] naming the budget that had no room; nothing is
    /// charged then.
    pub fn try_charge(&self, bytes: usize) -> Result<Charge, BudgetFull> {
        let kib = u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX);
        if !self.shard.try_add(kib) {
            return Err(BudgetFull {
                scope: BudgetScope::Shard,
            });
        }
        if !self.process.try_add(kib) {
            self.shard.release(kib);
            return Err(BudgetFull {
                scope: BudgetScope::Process,
            });
        }
        Ok(Charge {
            kib,
            process: Arc::clone(&self.process),
            shard: Arc::clone(&self.shard),
        })
    }

    /// Charges `bytes` whether there is room for them or not: the budgets
    /// may end up over their limits, and refuse the next frame.
    pub(crate) fn overdraw(&self, bytes: usize) -> Charge {
        let mut charge = Charge {
            kib: 0,
            process: Arc::clone(&self.process),
            shard: Arc::clone(&self.shard),
        };
        charge.raise_to(bytes);
        charge
    }

    /// Charges `bytes` as soon as there is room for them.
    ///
    /// Dropping the future charges nothing. Shards that wait for the process
    /// budget are not served in order, so a large message may wait while
    /// smaller ones pass.
    pub(crate) async fn charge(&self, bytes: usize) -> Charge {
        loop {
            let full = match self.try_charge(bytes) {
                Ok(charge) => return charge,
                Err(full) => full,
            };
            let counter = match full.scope {
                BudgetScope::Process => &self.process,
                BudgetScope::Shard => &self.shard,
            };
            let _waiting = Waiting::on(counter);
            let mut notified = std::pin::pin!(counter.drained.notified());
            // Register before checking, so a release in between is not missed.
            notified.as_mut().enable();
            match self.try_charge(bytes) {
                Ok(charge) => return charge,
                Err(still) if still == full => notified.await,
                // Now the other budget is the one without room.
                Err(_) => {}
            }
        }
    }

    /// Waits until both the shard cap and the process budget are at or
    /// below their low watermark (25%).
    pub async fn drained(&self) {
        loop {
            self.shard.wait_low().await;
            self.process.wait_low().await;
            if self.shard.is_low(self.shard.used.load(Ordering::Acquire)) {
                return;
            }
        }
    }

    /// KiB this shard has in use, and its cap.
    pub fn usage_kib(&self) -> (u32, u32) {
        (self.shard.used.load(Ordering::Acquire), self.shard.limit)
    }
}

/// Bytes charged to a budget; dropping it releases them.
#[must_use = "dropping a Charge releases it at once"]
pub struct Charge {
    kib: u32,
    process: Arc<Counter>,
    shard: Arc<Counter>,
}

impl Charge {
    /// The charged size in KiB (rounded up).
    pub fn kib(&self) -> u32 {
        self.kib
    }

    /// Raises the charge to `bytes`, if it is lower.
    ///
    /// For data that is in memory already and turned out larger than its
    /// frame, so it is not refused: the budgets may end up over their
    /// limits, and refuse the next frame.
    pub(crate) fn raise_to(&mut self, bytes: usize) {
        let kib = u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX);
        let more = kib.saturating_sub(self.kib);
        self.shard.add(more);
        self.process.add(more);
        self.kib += more;
    }

    /// The budget this was charged to that is now more than three quarters
    /// full, the shard's own cap before the process-wide budget; `None`
    /// while both have room. A dispatcher that finds its queues to blame
    /// can drop events now, before the budget is full and the shard has to
    /// close its connection until it has drained.
    pub fn pressure(&self) -> Option<BudgetScope> {
        if self.shard.is_nearly_full() {
            Some(BudgetScope::Shard)
        } else if self.process.is_nearly_full() {
            Some(BudgetScope::Process)
        } else {
            None
        }
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.shard.release(self.kib);
        self.process.release(self.kib);
    }
}

impl fmt::Debug for Charge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Charge({} KiB)", self.kib)
    }
}

fn kib_of(bytes: u64) -> Result<u32, InvalidBudget> {
    u32::try_from(bytes.div_ceil(1024)).map_err(|_| {
        InvalidBudget(format!(
            "the byte budget of {bytes} bytes is too large; use at most 4 TiB"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn charges_hit_the_shard_cap_before_the_process_budget() {
        let budget = ByteBudget::new(4 * MIB).unwrap();
        let first = budget.shard(2 * MIB, 1024).unwrap();
        let second = budget.shard(3 * MIB, 1024).unwrap();
        let a = first.try_charge(2 * MIB as usize).unwrap();
        assert_eq!(first.try_charge(1).unwrap_err().scope, BudgetScope::Shard);
        let _b = second.try_charge(2 * MIB as usize).unwrap();
        assert_eq!(
            second.try_charge(1).unwrap_err().scope,
            BudgetScope::Process
        );
        assert_eq!(
            second.usage_kib(),
            (2048, 3072),
            "a refused charge leaves nothing behind"
        );
        drop(a);
        assert_eq!(budget.usage_kib(), (2048, 4096));
        assert!(second.try_charge(1).is_ok());
    }

    #[test]
    fn a_charge_tells_which_budget_is_nearly_full() {
        let budget = ByteBudget::new(4 * MIB).unwrap();
        let first = budget.shard(2 * MIB, 1024).unwrap();
        let second = budget.shard(4 * MIB, 1024).unwrap();
        let a = first.try_charge(1536 * 1024).unwrap();
        assert_eq!(a.pressure(), None, "exactly three quarters");
        let b = first.try_charge(1).unwrap();
        assert_eq!(a.pressure(), Some(BudgetScope::Shard));
        drop(b);
        let c = second.try_charge(1537 * 1024).unwrap();
        assert_eq!(c.pressure(), Some(BudgetScope::Process));
    }

    #[test]
    fn budgets_are_validated() {
        assert!(ByteBudget::new(1000).is_err());
        assert!(ByteBudget::new(u64::MAX).is_err());
        let budget = ByteBudget::new(64 * MIB).unwrap();
        assert!(budget.shard(128 * MIB, 0).is_err());
        assert!(budget.shard(MIB, 2 * MIB as usize).is_err());
    }

    #[tokio::test]
    async fn a_charge_waits_for_just_enough_room_in_both_budgets() {
        let budget = ByteBudget::new(4 * MIB).unwrap();
        let first = budget.shard(3 * MIB, 0).unwrap();
        let second = budget.shard(4 * MIB, 0).unwrap();
        let mine = first.try_charge(3 * MIB as usize).unwrap();
        let other = second.try_charge(MIB as usize).unwrap();
        let half = second.try_charge(MIB as usize / 2);
        assert_eq!(half.unwrap_err().scope, BudgetScope::Process);
        let waiter = {
            let shard = first.clone();
            tokio::spawn(async move { shard.charge(MIB as usize).await })
        };
        tokio::task::yield_now().await;
        // Room in the process budget alone does not help: the cap is full.
        drop(other);
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        // Now the cap has room, but the process budget is full again.
        let other = second.try_charge(MIB as usize).unwrap();
        drop(mine);
        let charge = waiter.await.unwrap();
        assert_eq!(charge.kib(), 1024);
        assert_eq!(budget.usage_kib(), (2048, 4096));
        drop((other, charge));
        assert_eq!(first.shard.waiting.load(Ordering::SeqCst), 0);
        assert_eq!(first.process.waiting.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_wait_for_room_that_is_given_up_charges_nothing() {
        let budget = ByteBudget::new(4 * MIB).unwrap();
        let shard = budget.shard(4 * MIB, 0).unwrap();
        let full = shard.try_charge(4 * MIB as usize).unwrap();
        {
            let mut waiting = std::pin::pin!(shard.charge(1024));
            let polled = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(waiting.as_mut().poll(cx).is_pending())
            });
            assert!(polled.await, "there is no room yet");
        }
        assert_eq!(shard.process.waiting.load(Ordering::SeqCst), 0);
        drop(full);
        assert_eq!(budget.usage_kib(), (0, 4096));
    }

    #[tokio::test]
    async fn drained_waits_for_the_low_watermark() {
        let budget = ByteBudget::new(4 * MIB).unwrap();
        let shard = budget.shard(4 * MIB, 0).unwrap();
        let charges: Vec<_> = (0..4)
            .map(|_| shard.try_charge(MIB as usize).unwrap())
            .collect();
        let waiter = {
            let shard = shard.clone();
            tokio::spawn(async move { shard.drained().await })
        };
        let mut charges = charges.into_iter();
        drop(charges.next());
        drop(charges.next());
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "50% is above the low watermark");
        drop(charges.next());
        waiter.await.unwrap();
    }
}
