//! [`IdentifyQueue`]: who may open a new gateway session next, and
//! [`SessionStartLedger`]: how many new sessions the bot may still open today.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono, Sleep};

use crate::{StoreError, StoreErrorKind};

/// How often one identify bucket may start a session.
// discord: discord-api-docs developers/events/gateway.mdx, "Session Start
// Limit" / max_concurrency: one IDENTIFY per bucket every 5 seconds.
pub const IDENTIFY_INTERVAL: Duration = Duration::from_secs(5);

/// Paces IDENTIFY: grants each shard permission to start a new gateway
/// session, at most one per identify bucket every [`IDENTIFY_INTERVAL`].
///
/// Discord groups shards into `max_concurrency` buckets by
/// `shard_id % max_concurrency` and lets each bucket identify once every five
/// seconds; identifying faster closes the connection. All shards that share a
/// bot token must use one queue: in a single process, one
/// [`MemoryIdentifyQueue`]; across processes, a shared backend.
///
/// Resuming a session does not go through the queue.
///
/// Discord raises `max_concurrency` as a bot grows, so each request carries the
/// value that is true when the shard asks; a queue keeps none of its own.
pub trait IdentifyQueue: MaybeSend + MaybeSync + 'static {
    /// Waits until the shard of `request` may identify. Requests in one
    /// [bucket](IdentifyRequest::bucket) are granted in the order they were
    /// made.
    ///
    /// Dropping the returned future gives up the place in line, so cancelling
    /// a shard (for example at shutdown) never blocks the shards behind it.
    ///
    /// # Errors
    ///
    /// [`IdentifyError`] when a shared backend cannot be reached; the
    /// in-memory queue never fails.
    fn acquire(&self, request: IdentifyRequest) -> BoxFuture<'_, Result<(), IdentifyError>>;
}

/// One shard's request for a turn in an [`IdentifyQueue`].
///
/// ```
/// use rda_store::identify::IdentifyRequest;
///
/// // `max_concurrency` comes from `GET /gateway/bot`.
/// let request = IdentifyRequest::new(18, 16);
/// assert_eq!(request.bucket(), 2);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct IdentifyRequest {
    /// The number of the shard.
    pub shard: u32,
    /// How many buckets may identify side by side: `max_concurrency` of the
    /// bot's session start limit, at least 1.
    pub max_concurrency: u16,
}

impl IdentifyRequest {
    /// A request of shard number `shard` of a bot with `max_concurrency` (0 is
    /// taken as 1).
    pub fn new(shard: u32, max_concurrency: u16) -> Self {
        Self {
            shard,
            max_concurrency: max_concurrency.max(1),
        }
    }

    /// The bucket the shard identifies in, from 0. A queue lets one shard per
    /// bucket go every [`IDENTIFY_INTERVAL`].
    // discord: discord-api-docs developers/events/gateway.mdx, "Max
    // Concurrency": rate_limit_key = shard_id % max_concurrency.
    pub fn bucket(&self) -> u32 {
        self.shard % u32::from(self.max_concurrency.max(1))
    }
}

/// An [`IdentifyQueue`] backend could not grant a permit.
///
/// A queue on a store turns its [`StoreError`] into one with `From`, which
/// keeps [what went wrong](Self::kind) and whether a retry helps.
///
/// ```
/// use rda_store::identify::IdentifyError;
/// use rda_store::{StoreError, StoreErrorKind};
///
/// let error = IdentifyError::from(StoreError::corrupt("no ticket in the reply"));
/// assert_eq!(error.kind(), StoreErrorKind::Corrupt);
/// ```
#[derive(Debug)]
pub struct IdentifyError {
    message: Box<str>,
    store: Option<StoreError>,
}

impl IdentifyError {
    /// An error of an unavailable backend, with a message saying what went
    /// wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into().into(),
            store: None,
        }
    }

    /// What kind of failure this is:
    /// [`Unavailable`](StoreErrorKind::Unavailable) unless a store said
    /// something else.
    pub fn kind(&self) -> StoreErrorKind {
        let store = self.store.as_ref();
        store.map_or(StoreErrorKind::Unavailable, StoreError::kind)
    }
}

impl From<StoreError> for IdentifyError {
    fn from(error: StoreError) -> Self {
        Self {
            message: error.to_string().into(),
            store: Some(error),
        }
    }
}

impl fmt::Display for IdentifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the identify queue is unavailable: {}", self.message)
    }
}

impl std::error::Error for IdentifyError {
    /// The cause of the store's error: the message has its text already.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.store.as_ref()?.source()
    }
}

/// The in-process [`IdentifyQueue`], for bots whose shards all run in one
/// process.
///
/// It keeps one line per bucket and a time per bucket before which the next
/// shard may not go. It runs no task of its own: waiting shards are woken by
/// the shard ahead of them or by the clock.
///
/// # Examples
///
/// ```no_run
/// # async fn run(clock: std::sync::Arc<dyn rda_base::time::Clock>) {
/// use rda_store::identify::{IdentifyQueue, IdentifyRequest, MemoryIdentifyQueue};
///
/// let queue = MemoryIdentifyQueue::new(clock);
/// queue.acquire(IdentifyRequest::new(0, 1)).await.unwrap(); // now
/// queue.acquire(IdentifyRequest::new(1, 1)).await.unwrap(); // five seconds later
/// # }
/// ```
pub struct MemoryIdentifyQueue {
    clock: Arc<dyn Clock>,
    /// By number; as many as the highest `max_concurrency` asked with so far.
    buckets: Mutex<Vec<Bucket>>,
}

struct Bucket {
    /// The ticket the next request gets.
    next_ticket: u64,
    /// The ticket whose turn it is.
    head: u64,
    /// Tickets given up before their turn.
    cancelled: BTreeSet<u64>,
    /// Wakers of tickets waiting for their turn.
    wakers: BTreeMap<u64, Waker>,
    /// The earliest time the head may go.
    open_at: Mono,
}

impl Bucket {
    /// A bucket nobody waits for, whose first shard may go at `open_at`.
    fn new(open_at: Mono) -> Self {
        Self {
            next_ticket: 0,
            head: 0,
            cancelled: BTreeSet::new(),
            wakers: BTreeMap::new(),
            open_at,
        }
    }

    /// Moves past the head and any cancelled tickets, waking the new head.
    fn advance(&mut self) {
        self.head += 1;
        while self.cancelled.remove(&self.head) {
            self.head += 1;
        }
        if let Some(waker) = self.wakers.remove(&self.head) {
            waker.wake();
        }
    }
}

impl MemoryIdentifyQueue {
    /// A queue timed by `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            buckets: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Bucket>> {
        self.buckets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl IdentifyQueue for MemoryIdentifyQueue {
    fn acquire(&self, request: IdentifyRequest) -> BoxFuture<'_, Result<(), IdentifyError>> {
        let index = usize::try_from(request.bucket()).unwrap_or(0);
        let mut buckets = self.lock();
        let count = usize::from(request.max_concurrency).max(index + 1);
        if buckets.len() < count {
            // When `max_concurrency` was raised, the shards of a new bucket
            // may have identified in another one just now.
            let open_at = buckets.iter().map(|bucket| bucket.open_at).max();
            let open_at = open_at.unwrap_or(Mono::from_nanos(0));
            buckets.resize_with(count, || Bucket::new(open_at));
        }
        let bucket = &mut buckets[index];
        let ticket = bucket.next_ticket;
        bucket.next_ticket += 1;
        drop(buckets);
        Box::pin(Acquire {
            queue: self,
            index,
            ticket,
            sleep: None,
            done: false,
        })
    }
}

impl fmt::Debug for MemoryIdentifyQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryIdentifyQueue")
            .field("buckets", &self.lock().len())
            .finish_non_exhaustive()
    }
}

/// One shard's wait for its turn.
struct Acquire<'a> {
    queue: &'a MemoryIdentifyQueue,
    index: usize,
    ticket: u64,
    sleep: Option<Sleep>,
    done: bool,
}

impl Future for Acquire<'_> {
    type Output = Result<(), IdentifyError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        loop {
            let deadline = {
                let mut buckets = self.queue.lock();
                let bucket = &mut buckets[self.index];
                if bucket.head != self.ticket {
                    bucket.wakers.insert(self.ticket, cx.waker().clone());
                    return Poll::Pending;
                }
                let now = self.queue.clock.mono();
                if now >= bucket.open_at {
                    bucket.open_at = now.saturating_add(IDENTIFY_INTERVAL);
                    bucket.advance();
                    drop(buckets);
                    self.done = true;
                    return Poll::Ready(Ok(()));
                }
                bucket.open_at
            };
            let this = &mut *self;
            let sleep = match &mut this.sleep {
                Some(sleep) => {
                    sleep.reset(deadline);
                    sleep
                }
                None => this.sleep.insert(this.queue.clock.sleep_until(deadline)),
            };
            if Pin::new(sleep).poll(cx).is_pending() {
                return Poll::Pending;
            }
        }
    }
}

impl Drop for Acquire<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut buckets = self.queue.lock();
        let bucket = &mut buckets[self.index];
        bucket.wakers.remove(&self.ticket);
        if bucket.head == self.ticket {
            // Our turn passes to the next in line without using the slot.
            bucket.advance();
        } else {
            bucket.cancelled.insert(self.ticket);
        }
    }
}

/// The format version of an encoded session start count.
const LEDGER_VERSION: u32 = 1;

/// How long the shared count outlives its reset: long enough for every
/// process to read it once more, short enough that a bot that stopped for
/// good does not leave it behind.
const LEDGER_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// How often a [`SessionStartLedger::spend`] retries after losing a
/// compare-and-set to another process.
const LEDGER_ATTEMPTS: usize = 16;

/// The bot's daily session start count as the [`SessionStartLedger`] holds
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionStartCount {
    /// Session starts left until the limit resets.
    pub remaining: u32,
    /// The daily total.
    pub total: u32,
    /// Time until the limit resets, from the moment the count was read
    /// (store time).
    pub reset_after: Duration,
}

/// The daily session start count of a bot, shared by all of its processes
/// through a [`Kv`](crate::Kv).
///
/// Every IDENTIFY uses one of the bot's daily session starts (the
/// `session_start_limit` of `GET /gateway/bot`), and running out makes
/// Discord end every session and reset the token. A process counts the
/// starts of its own shards, but between two reads of `GET /gateway/bot`
/// it does not see the starts of the other processes. The ledger closes
/// that gap: each process [records](Self::record) every fresh answer from
/// Discord, [spends](Self::spend) a start for every IDENTIFY of its own,
/// and [reads](Self::load) the count before deciding whether many shards
/// may identify at once. `rda-gateway`'s session start gate does all of
/// this when given a ledger.
///
/// The count is one entry under [`KEY`](Self::KEY). It expires a day after
/// the limit resets; after the reset it reads as unknown until a process
/// records Discord's new answer.
///
/// # Examples
///
/// ```
/// # async fn run(store: rda_store::Memory) -> Result<(), rda_store::StoreError> {
/// use std::sync::Arc;
/// use std::time::Duration;
/// use rda_store::identify::SessionStartLedger;
///
/// let ledger = SessionStartLedger::new(Arc::new(store));
/// // What `GET /gateway/bot` said.
/// ledger.record(1000, 1000, Duration::from_secs(3600)).await?;
/// let left = ledger.spend().await?.expect("a count is known");
/// assert_eq!(left.remaining, 999);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct SessionStartLedger {
    kv: Arc<dyn crate::Kv>,
}

impl fmt::Debug for SessionStartLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStartLedger").finish_non_exhaustive()
    }
}

impl SessionStartLedger {
    /// The key of the count.
    pub const KEY: &'static str = "rda:session-starts";

    /// The count in `kv`, which every process of the bot must share.
    pub fn new(kv: Arc<dyn crate::Kv>) -> Self {
        Self { kv }
    }

    /// Stores Discord's answer: `remaining` of `total` starts, resetting in
    /// `reset_after`. Discord's count includes every IDENTIFY it has seen,
    /// from any process, so it replaces whatever the ledger held.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    pub async fn record(
        &self,
        remaining: u32,
        total: u32,
        reset_after: Duration,
    ) -> Result<SessionStartCount, crate::StoreError> {
        let now = self.kv.now().await?;
        let resets_at = now.saturating_add(reset_after);
        self.kv
            .put(
                Self::KEY,
                encode_count(remaining, total, resets_at),
                Some(reset_after.saturating_add(LEDGER_GRACE)),
                crate::Expect::Any,
            )
            .await?;
        Ok(SessionStartCount {
            remaining,
            total,
            reset_after,
        })
    }

    /// The shared count, or `None` when none was recorded or the limit has
    /// reset since (then only a fresh answer from Discord tells).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails or the
    /// entry cannot be read.
    pub async fn load(&self) -> Result<Option<SessionStartCount>, crate::StoreError> {
        Ok(self.read().await?.map(|(count, _, _)| count))
    }

    /// Takes one start from the shared count and returns what is left;
    /// `None` when no count is known (see [`load`](Self::load)), and
    /// nothing is written then. A count already at zero stays at zero.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, the entry
    /// cannot be read, or other processes kept changing it (a
    /// [`Conflict`](crate::StoreErrorKind::Conflict) after several
    /// attempts).
    pub async fn spend(&self) -> Result<Option<SessionStartCount>, crate::StoreError> {
        let mut last = None;
        for _ in 0..LEDGER_ATTEMPTS {
            let Some((count, resets_at, version)) = self.read().await? else {
                return Ok(None);
            };
            let spent = SessionStartCount {
                remaining: count.remaining.saturating_sub(1),
                ..count
            };
            match self
                .kv
                .put(
                    Self::KEY,
                    encode_count(spent.remaining, spent.total, resets_at),
                    Some(count.reset_after.saturating_add(LEDGER_GRACE)),
                    crate::Expect::Version(version),
                )
                .await
            {
                Ok(_) => return Ok(Some(spent)),
                Err(error) if error.kind() == crate::StoreErrorKind::Conflict => {
                    last = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| {
            crate::StoreError::conflict("the shared session start count kept changing")
        }))
    }

    /// The live count, when it resets (store time) and its version.
    async fn read(
        &self,
    ) -> Result<Option<(SessionStartCount, rda_base::time::Wall, u64)>, crate::StoreError> {
        let Some(entry) = self.kv.get(Self::KEY).await? else {
            return Ok(None);
        };
        let mut reader = crate::engine::Reader::new(&entry.value);
        let version = reader.u32()?;
        if version != LEDGER_VERSION {
            return Err(crate::StoreError::corrupt(format!(
                "the shared session start count has format version {version}, this version of \
                 RDA reads {LEDGER_VERSION}"
            )));
        }
        let remaining = reader.u32()?;
        let total = reader.u32()?;
        let resets_at = reader.wall()?;
        let now = self.kv.now().await?;
        Ok(resets_at
            .checked_duration_since(now)
            .and_then(|reset_after| {
                (!reset_after.is_zero()).then_some((
                    SessionStartCount {
                        remaining,
                        total,
                        reset_after,
                    },
                    resets_at,
                    entry.version,
                ))
            }))
    }
}

fn encode_count(remaining: u32, total: u32, resets_at: rda_base::time::Wall) -> Vec<u8> {
    crate::engine::Writer::default()
        .u32(LEDGER_VERSION)
        .u32(remaining)
        .u32(total)
        .wall(resets_at)
        .0
}
