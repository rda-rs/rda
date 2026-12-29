//! The bot's durable store: one backend for key-value data, leases and
//! queues, shared by the features that keep state across restarts.
//!
//! A [`Store`] wraps a backend from [`rda_store`]: [`Memory`]
//! (`Store::in_memory`) for tests and single-process bots that can lose
//! their state on restart, `rda_store::LocalStore` (`Store::local`,
//! feature `local-store`) for a file on disk, or Redis (`Store::redis`,
//! feature `redis`) or Postgres (`Store::postgres`, feature `postgres`)
//! for a bot whose processes share their state. Give it to the client
//! with [`ClientBuilder::store`]; the features that need one (such as
//! [`GuildConfig`]) find it there.
//!
//! ```
//! use rda::store::Store;
//!
//! # #[cfg(not(target_arch = "wasm32"))]
//! let store = Store::in_memory();
//! ```
//!
//! For small values of your own, [`Store::kv`] reads and writes bytes under a
//! key:
//!
//! ```
//! use rda::store::{Expect, Store};
//!
//! # #[cfg(not(target_arch = "wasm32"))]
//! # async fn example() -> rda::Result {
//! let store = Store::in_memory();
//! let kv = store.kv();
//! kv.put("seen:12", b"yes".to_vec(), None, Expect::Any).await?;
//! let seen = kv.get("seen:12").await?.is_some();
//! assert!(seen);
//! # Ok(()) }
//! ```
//!
//! A test that runs the client on a test clock gives the store the same
//! clock with `Store::in_memory_with_clock(clock)`.
//!
//! # A store of your own
//!
//! [`Store::new`] takes any backend that implements the three roles [`Kv`],
//! [`LeaseStore`] and [`QueueStore`]; [`conformance`] has the tests it must
//! pass. `Store::with_queues` and the methods beside it take one role from
//! another store.
//!
//! # Files and other large data
//!
//! Transcripts, recordings, exports and backups do not belong in a key-value
//! store. [`Store::blobs`] keeps them under a name such as
//! `transcripts/12.html`, in a directory on disk (`Store::blobs_in`), in an
//! S3 bucket (`S3Blobs` of the crate `rda-store`) or in a storage of your own
//! ([`Store::with_blobs`]). See [`Blobs`].
//!
#![cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::store`]: crate::client::ClientBuilder::store"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::store`]: crate#feature-flags"
)]
#![cfg_attr(
    feature = "gateway",
    doc = "[`GuildConfig`]: crate::config::GuildConfig"
)]
#![cfg_attr(not(feature = "gateway"), doc = "[`GuildConfig`]: crate#feature-flags")]

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{MaybeSend, MaybeSync};
#[cfg(not(target_arch = "wasm32"))]
use rda_base::time::{Boot, ClockEpoch, ClockJumps, Sleep, Wall};
use rda_base::time::{Clock, Mono};
use rda_store::identify::IdentifyQueue;

#[cfg(not(target_arch = "wasm32"))]
pub use rda_store::blob::DirectoryBlobs;
pub use rda_store::blob::{BlobInfo, BlobList, BlobReader, BlobStore, BlobWriter, Blobs};
/// Tests for a store of your own; see [`Store::new`].
#[doc(inline)]
pub use rda_store::conformance;
/// Whose turn it is to start a gateway session; see
/// [`Store::with_identify_queue`].
#[doc(inline)]
pub use rda_store::identify;
pub use rda_store::kv::{Expect, Kv, KvEntry};
pub use rda_store::lease::{Hold, Lease, LeaseStore, Renewal};
/// The types of the queue role, for a [`QueueStore`] of your own.
#[doc(inline)]
pub use rda_store::queue;
pub use rda_store::queue::QueueStore;
pub use rda_store::{Memory, MemoryBlobs, StoreError, StoreErrorKind};

/// How long a value read through the store's cache is trusted before it
/// is read again, unless [`Store::cache_for`] says otherwise.
///
/// Writes made through this process update the cache at once; the limit
/// only bounds how long a write made by another process (sharing the same
/// backend) can go unseen.
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(30);

/// A durable store shared by the bot's stateful features. Cheap to clone.
///
/// It holds one backend behind its three roles ([`Kv`], [`LeaseStore`],
/// [`QueueStore`]) and a small in-process cache of decoded values, so that
/// reading a per-guild setting on every command does not decode it every
/// time. It may also have a place for large data ([`blobs`](Self::blobs)).
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
    /// Where large data goes, when the store was given a place for it.
    blobs: Option<Blobs>,
}

// Used by the gateway features (settings, jobs).
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
struct Inner {
    kv: Arc<dyn Kv>,
    leases: Arc<dyn LeaseStore>,
    queues: Arc<dyn QueueStore>,
    /// The identify queue the backend shares between processes, if it has
    /// one.
    identify: Option<Arc<dyn IdentifyQueue>>,
    /// The Postgres backend, when the store was made from one with
    /// [`Store::from_postgres`]: features with a transactional variant on
    /// Postgres (the consumable ledger) use it.
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    postgres: Option<rda_postgres::PostgresStore>,
    clock: Arc<dyn Clock>,
    /// The clock of [`Store::in_memory`], which takes over that of the client.
    #[cfg(not(target_arch = "wasm32"))]
    follower: Option<Arc<Follower>>,
    /// The kind of backend, for spans and logs: `memory`, `local`,
    /// `redis`, `postgres`, or `custom` for one given to [`Store::new`].
    backend: &'static str,
    /// The cache TTL in nanoseconds, shared by every clone.
    ttl: AtomicU64,
    cache: Mutex<Cache>,
    /// The toggleable plugins of the clients built with this store; `None`
    /// before there is one.
    toggleable: Mutex<Option<std::collections::BTreeSet<&'static str>>>,
}

/// The cached values and the count of [`Store::forget`] calls.
#[derive(Default)]
struct Cache {
    entries: HashMap<String, Cached>,
    /// Bumped by every [`Store::forget`], so a read that started before a
    /// delete cannot put the deleted value back ([`Store::remember`]).
    forgets: u64,
    /// The settings types used with each name, to notice two that share
    /// one ([`Store::note_section`]).
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    sections: HashMap<&'static str, Vec<(std::any::TypeId, &'static str)>>,
    /// How many entries it takes for the next look for stale ones.
    sweep_at: usize,
}

/// The fewest entries for which [`Store::remember`] looks for stale ones.
const MIN_SWEEP: usize = 4096;

/// Taken with [`Store::ticket`] before a read from the backend, and
/// handed to [`Store::remember`] with what the read returned.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Ticket {
    forgets: u64,
    /// When the ticket was taken.
    at: Mono,
}

/// The system clock until it is given another one.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Follower {
    own: rda_rt::tokio::RealClock,
    given: std::sync::OnceLock<Arc<dyn Clock>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Follower {
    fn clock(&self) -> &dyn Clock {
        match self.given.get() {
            Some(clock) => &**clock,
            None => &self.own,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Clock for Follower {
    fn mono(&self) -> Mono {
        self.clock().mono()
    }

    fn wall(&self) -> Wall {
        self.clock().wall()
    }

    fn boot(&self) -> Boot {
        self.clock().boot()
    }

    fn sleep_until(&self, deadline: Mono) -> Sleep {
        self.clock().sleep_until(deadline)
    }

    fn epoch(&self) -> ClockEpoch {
        self.clock().epoch()
    }

    fn subscribe_jumps(&self) -> ClockJumps {
        self.clock().subscribe_jumps()
    }
}

/// A decoded value, its version in the backend (`None` when it was absent)
/// and when it was read.
// Used by the gateway features (settings, jobs).
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
#[derive(Clone)]
pub(crate) struct Cached {
    pub(crate) value: Arc<dyn Any + Send + Sync>,
    pub(crate) version: Option<u64>,
    read_at: Mono,
}

impl Store {
    /// A store on a `backend` of your own, which serves all three roles;
    /// `clock` times the cache. Implement [`Kv`], [`LeaseStore`] and
    /// [`QueueStore`] for it, and test it with [`conformance`].
    ///
    /// It counts as a store of one process. If the processes of the bot share
    /// the backend, add [`with_identify_queue`](Self::with_identify_queue).
    /// To replace only one role of another store, use
    /// [`with_kv`](Self::with_kv), [`with_leases`](Self::with_leases) or
    /// [`with_queues`](Self::with_queues).
    pub fn new<B>(backend: B, clock: Arc<dyn Clock>) -> Self
    where
        B: Kv + LeaseStore + QueueStore + MaybeSend + MaybeSync,
    {
        Self::with_identify(backend, clock, None)
    }

    /// A store on `backend` with the identify queue it shares, if any.
    // On wasm32 the backend and clock need not be `Send`: everything runs
    // on the one JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    fn with_identify<B>(
        backend: B,
        clock: Arc<dyn Clock>,
        identify: Option<Arc<dyn IdentifyQueue>>,
    ) -> Self
    where
        B: Kv + LeaseStore + QueueStore + MaybeSend + MaybeSync,
    {
        let backend = Arc::new(backend);
        Self {
            inner: Arc::new(Inner {
                kv: backend.clone(),
                leases: backend.clone(),
                queues: backend,
                identify,
                #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
                postgres: None,
                clock,
                #[cfg(not(target_arch = "wasm32"))]
                follower: None,
                backend: "custom",
                ttl: AtomicU64::new(nanos(DEFAULT_CACHE_TTL)),
                cache: Mutex::default(),
                toggleable: Mutex::default(),
            }),
            blobs: None,
        }
    }

    /// A store in memory ([`Memory`]) timed by `clock` instead of the system
    /// clock: for tests, with the test clock the client is built with, so
    /// expiry and the cache follow the test's time, and for wasm32, with the
    /// runtime's clock.
    ///
    /// Its [`blobs`](Self::blobs) are in memory too.
    pub fn in_memory_with_clock(clock: Arc<dyn Clock>) -> Self {
        let blobs = MemoryBlobs::new(Arc::clone(&clock));
        Self::new(Memory::new(Arc::clone(&clock)), clock)
            .named("memory")
            .with_blobs(blobs)
    }

    /// A store in memory ([`Memory`]) on the system clock: fast and gone
    /// when the process ends. For bots whose state may be lost on a
    /// restart, and for trying a feature that needs a store; use
    /// `Store::local` (feature `local-store`) to keep the state in
    /// a file instead.
    ///
    /// The store reads the real time, like the client's default clock. A
    /// client built with a clock of its own (`ClientBuilder::clock`, which
    /// `rda_test`'s `TestClient` sets) gives it to the store, so values
    /// expire and jobs come due in the test's time. For a store that is used
    /// without such a client, give the clock yourself with
    /// [`in_memory_with_clock`](Self::in_memory_with_clock).
    ///
    /// Not on wasm32, which has no system clock of this kind; use
    /// [`in_memory_with_clock`](Self::in_memory_with_clock) with the
    /// runtime's clock there.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// # async fn run() -> rda::Result {
    /// Client::from_env()?.store(Store::in_memory()).run().await
    /// # }
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn in_memory() -> Self {
        let clock = Arc::new(Follower::default());
        let mut store = Self::in_memory_with_clock(Arc::clone(&clock) as Arc<dyn Clock>);
        if let Some(inner) = Arc::get_mut(&mut store.inner) {
            inner.follower = Some(clock);
        }
        store
    }

    /// Lets a store made with [`in_memory`](Self::in_memory) take the time
    /// from `clock`; the first client that has one decides.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn follow(&self, clock: &Arc<dyn Clock>) {
        if let Some(follower) = &self.inner.follower {
            let _ = follower.given.set(Arc::clone(clock));
        }
    }

    /// Opens the store file at `path` (feature `local-store`), creating it
    /// and missing parent directories when it does not exist: state that
    /// survives a restart, for a bot that runs in one process. See
    /// [`LocalStore`](rda_store::LocalStore) for what it guarantees (every
    /// write is on disk before it completes) and costs (hundreds to low
    /// thousands of writes per second).
    ///
    /// Only one process can have the file open at a time; a bot that runs
    /// in several processes shares a networked store
    /// (`Store::redis`, `Store::postgres`) instead.
    /// Times (expiry, leases) are read from the system clock, and the file
    /// is read and written on tokio's blocking thread pool.
    ///
    /// It blocks while the file is opened (and, after a crash, recovered),
    /// so call it at startup, before the client runs.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with `Unavailable` when the
    /// file is already open, in this or another process, or cannot be
    /// created or read, and with `Corrupt` when it is not a store file,
    /// is damaged, or was written by a newer version of RDA. A file
    /// written by an older version is migrated in place, keeping its
    /// data.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// # async fn run() -> rda::Result {
    /// Client::from_env()?
    ///     .store(Store::local("data/bot.redb")?)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    #[cfg(all(feature = "local-store", not(target_arch = "wasm32")))]
    pub fn local(path: impl AsRef<std::path::Path>) -> Result<Self, StoreError> {
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        // The store's file I/O runs on tokio's blocking pool; the tracker
        // only tracks that work, which the store finishes on its own.
        let runtime = Arc::new(rda_rt::tokio::TokioRuntime::new(
            rda_rt::tokio::TaskTracker::new(),
        ));
        let backend = rda_store::LocalStore::open(path, Arc::clone(&clock), runtime)?;
        Ok(Self::new(backend, clock).named("local"))
    }

    /// Connects to the Redis server at `url` and uses it as the store
    /// (feature `redis`): every process of the bot that connects to the
    /// same server shares its key-value state, leases and job queues, and
    /// the client paces IDENTIFY through it, so shards in several
    /// processes keep to Discord's identify limit between them.
    ///
    /// `url` is `redis://host:port/db`, with `user:password@` when the
    /// server needs it; `rediss://` connects with TLS. Keys start with
    /// `rda:`; use [`from_redis`](Self::from_redis) for another prefix.
    /// Times (expiry, lease ownership) are the server's.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when the URL is invalid or the server
    /// refuses the login, `Unavailable` when it cannot be reached. The
    /// message never contains the URL.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// let store = Store::redis(&std::env::var("REDIS_URL")?).await?;
    /// Client::builder(token).store(store).run().await
    /// # }
    /// ```
    #[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
    pub async fn redis(url: &str) -> Result<Self, StoreError> {
        let store = rda_redis::RedisStore::connect(url).await?;
        Ok(Self::from_redis(store))
    }

    /// A store on a connected [`RedisStore`](rda_redis::RedisStore)
    /// (feature `redis`), for settings [`redis`](Self::redis) does not
    /// take, such as the key prefix. The store's
    /// [clock](rda_redis::RedisStore::clock) times the cache.
    ///
    /// Like [`redis`](Self::redis), the client paces IDENTIFY through the
    /// server ([`RedisIdentifyQueue`](rda_redis::RedisIdentifyQueue)).
    /// [`Store::new`] on a `RedisStore` shares the state but not the
    /// identify pacing.
    #[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
    pub fn from_redis(store: rda_redis::RedisStore) -> Self {
        let clock = store.clock();
        let identify = rda_redis::RedisIdentifyQueue::new(store.clone());
        Self::with_identify(store, clock, Some(Arc::new(identify))).named("redis")
    }

    /// Connects to the Postgres database at `url` and uses it as the store
    /// (feature `postgres`): every process of the bot that connects to the
    /// same database shares its key-value state, leases and job queues.
    /// The store's tables are created (or upgraded) in the schema `rda`
    /// at connect; use [`from_postgres`](Self::from_postgres) for another
    /// schema or other settings. Times (expiry, lease ownership) are the
    /// server's.
    ///
    /// `url` is `postgres://user:password@host:port/database`; add
    /// `?sslmode=require` to connect with TLS, checking the server's
    /// certificate. The client paces IDENTIFY through the database
    /// ([`PostgresIdentifyQueue`](rda_postgres::PostgresIdentifyQueue)),
    /// so shards in several processes keep to Discord's identify limit
    /// between them.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when the URL is invalid, the server refuses
    /// the login or has no such database, or the account may not create the
    /// tables, `Unavailable` when the server cannot be reached. The message
    /// never contains the password.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// let store = Store::postgres(&std::env::var("DATABASE_URL")?).await?;
    /// Client::builder(token).store(store).run().await
    /// # }
    /// ```
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    pub async fn postgres(url: &str) -> Result<Self, StoreError> {
        let store = rda_postgres::PostgresStore::connect(url).await?;
        Ok(Self::from_postgres(store))
    }

    /// A store on a connected
    /// [`PostgresStore`](rda_postgres::PostgresStore) (feature `postgres`),
    /// for settings [`postgres`](Self::postgres) does not take, such as the
    /// schema or the number of connections. The store's
    /// [clock](rda_postgres::PostgresStore::clock) times the cache.
    ///
    /// Like [`postgres`](Self::postgres), the client paces IDENTIFY
    /// through the database
    /// ([`PostgresIdentifyQueue`](rda_postgres::PostgresIdentifyQueue)),
    /// and a [`ConsumableLedger`] on the store credits each purchase in
    /// one transaction with its record
    /// ([`PostgresLedger`](rda_postgres::PostgresLedger)).
    /// [`Store::new`] on a `PostgresStore` shares the state but neither
    /// the identify pacing nor the transactional ledger.
    ///
    #[cfg_attr(
        feature = "framework",
        doc = "[`ConsumableLedger`]: crate::monetization::ConsumableLedger"
    )]
    #[cfg_attr(
        not(feature = "framework"),
        doc = "[`ConsumableLedger`]: crate#feature-flags"
    )]
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    pub fn from_postgres(store: rda_postgres::PostgresStore) -> Self {
        let clock = store.clock();
        let identify = rda_postgres::PostgresIdentifyQueue::new(store.clone());
        let postgres = store.clone();
        let mut made =
            Self::with_identify(store, clock, Some(Arc::new(identify))).named("postgres");
        // Just made, so not shared yet.
        if let Some(inner) = Arc::get_mut(&mut made.inner) {
            inner.postgres = Some(postgres);
        }
        made
    }

    /// The Postgres backend, when the store was made with
    /// [`postgres`](Self::postgres) or [`from_postgres`](Self::from_postgres)
    /// (feature `postgres`); `None` for other backends, and for a
    /// `PostgresStore` given to [`Store::new`].
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    pub fn as_postgres(&self) -> Option<&rda_postgres::PostgresStore> {
        self.inner.postgres.as_ref()
    }

    /// The identify queue the backend shares between processes; `None` when
    /// it has none (the client then paces in memory).
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn identify_queue(&self) -> Option<&Arc<dyn IdentifyQueue>> {
        self.inner.identify.as_ref()
    }

    /// Whether the backend is shared between processes (Redis, Postgres, one
    /// with [`with_identify_queue`](Self::with_identify_queue)):
    /// the bot's processes then coordinate through it (identify queue,
    /// session start count, shard generations).
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn is_shared(&self) -> bool {
        self.inner.identify.is_some()
    }

    /// How long a cached value is trusted (default
    /// [`DEFAULT_CACHE_TTL`]); [`Duration::ZERO`] reads the backend every
    /// time.
    ///
    /// The setting belongs to the store, not to this handle: it applies to
    /// every clone, including those made before the call, and to values
    /// already cached (they are trusted for the new time from when they
    /// were read).
    #[must_use]
    pub fn cache_for(self, ttl: Duration) -> Self {
        self.inner.ttl.store(nanos(ttl), Ordering::Relaxed);
        self
    }

    /// Removes the expired entries of the key-value role and returns how
    /// many there were ([`Kv::purge_expired`]).
    ///
    /// Expired entries already read as absent; purging frees the space
    /// they take, which matters for entries written with a TTL that are
    /// never read or overwritten again (such as the state of persistent
    /// views nobody clicks). A running bot with a gateway connection calls
    /// this every hour, and so does a running jobs [`Worker`]; in a process
    /// with neither (an HTTP-mode bot, a tool), call it now and then
    /// yourself, for example from a timer.
    ///
    /// # Errors
    ///
    /// The backend's error.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Worker`]: crate::jobs::Worker")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Worker`]: crate#feature-flags")]
    pub async fn purge_expired(&self) -> Result<u64, StoreError> {
        self.inner.kv.purge_expired().await
    }

    /// The cache TTL.
    fn ttl(&self) -> Duration {
        Duration::from_nanos(self.inner.ttl.load(Ordering::Relaxed))
    }

    /// The key-value role.
    pub fn kv(&self) -> &Arc<dyn Kv> {
        &self.inner.kv
    }

    /// The lease role.
    pub fn leases(&self) -> &Arc<dyn LeaseStore> {
        &self.inner.leases
    }

    /// The queue role.
    pub fn queues(&self) -> &Arc<dyn QueueStore> {
        &self.inner.queues
    }

    /// Keeps the store's [`blobs`](Self::blobs) as files in the directory
    /// `path`, creating it when it does not exist. Works with every store:
    /// the rest of the bot's state stays where it is.
    ///
    /// The files survive restarts and crashes, and a crash in the middle of
    /// a write leaves no half file. Several processes on one machine may use
    /// the same directory; for processes on several machines it must be on a
    /// disk that all of them see. See [`DirectoryBlobs`] for the details.
    ///
    /// It blocks for a moment, so call it at startup, before the client
    /// runs. In a container, put the directory on a volume.
    ///
    /// Clones of the store made before this call do not get the blobs.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with `Unavailable` when the
    /// directory cannot be created or written to.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> rda::Result {
    /// let store = Store::in_memory().blobs_in("data/blobs")?;
    /// Client::from_env()?.store(store).run().await
    /// # }
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn blobs_in(self, path: impl AsRef<std::path::Path>) -> Result<Self, StoreError> {
        // The file I/O runs on tokio's blocking pool; the tracker only
        // tracks that work, which the store finishes on its own.
        let runtime = Arc::new(rda_rt::tokio::TokioRuntime::new(
            rda_rt::tokio::TaskTracker::new(),
        ));
        let blobs = DirectoryBlobs::open(path, Arc::clone(&self.inner.clock), runtime)?;
        Ok(self.with_blobs(blobs))
    }

    /// Keeps the store's [`blobs`](Self::blobs) in `blobs`: an S3 bucket
    /// (`S3Blobs` of the crate `rda-store`, with its feature `blob-s3`), or a
    /// storage of your own, for which you implement [`BlobStore`] and test it
    /// with `rda_store::conformance::blobs`. For a directory on disk there is
    /// `Store::blobs_in`.
    ///
    /// Clones of the store made before this call do not get the blobs.
    // On wasm32 the backend need not be `Send`: everything runs on the one
    // JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    #[must_use]
    pub fn with_blobs(mut self, blobs: impl BlobStore) -> Self {
        self.blobs = Some(Blobs::new(Arc::new(blobs)));
        self
    }

    /// Storage for large data, such as transcripts, recordings, exports and
    /// backups: whole with [`put`](Blobs::put) and [`get`](Blobs::get), or
    /// piece by piece when it does not fit in memory. In a handler,
    /// `ctx.blobs()` is shorter.
    ///
    /// A store in memory has it from the start. Every other store needs to
    /// be told where to put the data, with `Store::blobs_in` or
    /// [`with_blobs`](Self::with_blobs): a database is the wrong place for
    /// large files, so they never go there by themselves.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with `Invalid` when the store
    /// has no place for blobs.
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn run(store: rda::store::Store) -> rda::Result {
    /// let blobs = store.blobs()?;
    /// blobs.put("transcripts/12.html", "<p>Hello</p>").await?;
    /// let saved = blobs.get("transcripts/12.html").await?;
    /// assert_eq!(saved.as_deref(), Some(&b"<p>Hello</p>"[..]));
    /// # Ok(()) }
    /// ```
    pub fn blobs(&self) -> Result<Blobs, StoreError> {
        self.blobs.clone().ok_or_else(|| {
            StoreError::invalid(
                "this store has no place for blobs: name a directory with \
                 `Store::blobs_in(\"data/blobs\")?`, or give it a storage of your own with \
                 `Store::with_blobs`",
            )
        })
    }

    /// This store with `kv` in place of its key-value role, for data that
    /// belongs in another backend than the rest. Take `kv` from a second
    /// store ([`Store::kv`]) or implement [`Kv`] yourself.
    ///
    /// The features of RDA that save something use this role: settings, saved
    /// sessions, persistent Views, cooldowns that all processes share.
    ///
    /// When several processes share this store (see
    /// [`with_identify_queue`](Self::with_identify_queue)), they must share
    /// `kv` too. Clones made before this call keep their own.
    ///
    /// # Examples
    ///
    /// Settings and leases in Postgres, jobs in Redis:
    ///
    /// ```no_run
    /// use rda::store::Store;
    ///
    /// # async fn run(postgres: Store, redis: Store) {
    /// let store = postgres.with_queues(redis.queues().clone());
    /// # }
    /// ```
    #[must_use]
    pub fn with_kv(self, kv: Arc<dyn Kv>) -> Self {
        self.changed(|inner| inner.kv = kv)
    }

    /// This store with `leases` in place of its lease role, which decides
    /// which process does a piece of work: singleton tasks, the command sync,
    /// concurrency limits of jobs. See [`with_kv`](Self::with_kv).
    #[must_use]
    pub fn with_leases(self, leases: Arc<dyn LeaseStore>) -> Self {
        self.changed(|inner| inner.leases = leases)
    }

    /// This store with `queues` in place of its queue role, which holds the
    /// bot's [jobs](crate#feature-flags). See [`with_kv`](Self::with_kv).
    ///
    /// Jobs that were added in a Postgres transaction of your own are in the
    /// queue of the `PostgresStore`, not in `queues`.
    #[must_use]
    pub fn with_queues(self, queues: Arc<dyn QueueStore>) -> Self {
        self.changed(|inner| {
            inner.queues = queues;
            inner.backend = "custom";
        })
    }

    /// Says that the processes of the bot share this store, and paces their
    /// IDENTIFYs with `queue`.
    ///
    /// For a backend of your own, given to [`Store::new`]. The processes then
    /// also share the count of session starts and reshard together, as with
    /// Redis and Postgres, which need no call of this. `queue` must be shared
    /// like the store: a
    /// [`MemoryIdentifyQueue`](identify::MemoryIdentifyQueue) only knows the
    /// shards of its own process.
    ///
    /// Without it, a store of your own counts as one that belongs to a single
    /// process.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rda::store::Store;
    /// use rda::store::identify::IdentifyQueue;
    ///
    /// fn shared(store: Store, queue: impl IdentifyQueue) -> Store {
    ///     store.with_identify_queue(Arc::new(queue))
    /// }
    /// ```
    #[must_use]
    pub fn with_identify_queue(self, queue: Arc<dyn IdentifyQueue>) -> Self {
        self.changed(|inner| inner.identify = Some(queue))
    }

    /// A store of its own with `change` made to this one's parts. The cache
    /// starts empty: it may hold what the changed part did not say.
    // On wasm32 the parts need not be `Send`: everything runs on the one
    // JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    fn changed(self, change: impl FnOnce(&mut Inner)) -> Self {
        let old = &self.inner;
        let mut inner = Inner {
            kv: Arc::clone(&old.kv),
            leases: Arc::clone(&old.leases),
            queues: Arc::clone(&old.queues),
            identify: old.identify.clone(),
            #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
            postgres: old.postgres.clone(),
            clock: Arc::clone(&old.clock),
            #[cfg(not(target_arch = "wasm32"))]
            follower: old.follower.clone(),
            backend: old.backend,
            ttl: AtomicU64::new(old.ttl.load(Ordering::Relaxed)),
            cache: Mutex::default(),
            toggleable: Mutex::default(),
        };
        change(&mut inner);
        Self {
            inner: Arc::new(inner),
            blobs: self.blobs,
        }
    }

    /// Notes the toggleable plugins of a client that uses this store.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn note_toggleable(&self, plugins: Vec<&'static str>) {
        self.inner
            .toggleable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .extend(plugins);
    }

    /// Whether clients use this store and none of them has a toggleable
    /// plugin called `plugin`.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn is_unknown_toggle(&self, plugin: &str) -> bool {
        self.inner
            .toggleable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|known| !known.contains(plugin))
    }

    /// Notes that the settings type `T` is kept under `name`. Returns the
    /// type that used the name first when `T` is another one, once per
    /// type.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn note_section<T: 'static>(&self, name: &'static str) -> Option<&'static str> {
        let mut cache = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let types = cache.sections.entry(name).or_default();
        let id = std::any::TypeId::of::<T>();
        if types.iter().any(|(known, _)| *known == id) {
            return None;
        }
        types.push((id, std::any::type_name::<T>()));
        types
            .first()
            .filter(|_| types.len() > 1)
            .map(|(_, first)| *first)
    }

    /// Names the kind of backend of a store just made.
    fn named(mut self, backend: &'static str) -> Self {
        // Just made, so not shared yet.
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.backend = backend;
        }
        self
    }

    /// The kind of backend: `memory`, `local`, `redis`, `postgres`, or
    /// `custom` for one given to [`Store::new`]. Job spans record it.
    #[cfg_attr(
        not(any(
            all(feature = "gateway", not(target_arch = "wasm32")),
            all(feature = "worker-09", target_arch = "wasm32")
        )),
        allow(dead_code)
    )]
    pub(crate) fn backend(&self) -> &'static str {
        self.inner.backend
    }

    /// The clock the store was made with.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// The cached entry for `key`, if it is still fresh.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn cached(&self, key: &str) -> Option<Cached> {
        let cache = self.cache();
        let entry = cache.entries.get(key)?;
        self.is_fresh(entry).then(|| entry.clone())
    }

    /// Whether `entry` is younger than the cache TTL.
    fn is_fresh(&self, entry: &Cached) -> bool {
        let age = self
            .inner
            .clock
            .mono()
            .saturating_duration_since(entry.read_at);
        age < self.ttl()
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Take this before reading `key` from the backend, and pass it to
    /// [`remember`](Self::remember) with the result.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn ticket(&self) -> Ticket {
        Ticket {
            forgets: self.cache().forgets,
            at: self.inner.clock.mono(),
        }
    }

    /// Remembers `value` at `version` for `key`, read or written by an
    /// operation that started when `ticket` was taken.
    ///
    /// Reads and writes of one key can finish out of order, so the value
    /// is not kept when it may be older than what is cached: when an
    /// entry remembered after `ticket` was taken (by an operation that
    /// ran at the same time) has a higher version (`None`, an absent
    /// value, counts as older than any version), or when the cache forgot
    /// any key since `ticket` was taken, since the value may have been
    /// deleted meanwhile. An entry remembered before `ticket` was taken
    /// is always replaced: this operation saw the backend later. Skipping
    /// costs one more backend read later; keeping a stale value would
    /// serve it for the whole cache TTL.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn remember(
        &self,
        key: &str,
        value: Arc<dyn Any + Send + Sync>,
        version: Option<u64>,
        ticket: Ticket,
    ) {
        let entry = Cached {
            value,
            version,
            read_at: self.inner.clock.mono(),
        };
        let ttl = self.ttl();
        let mut cache = self.cache();
        if cache.forgets != ticket.forgets {
            return;
        }
        if let Some(cached) = cache.entries.get(key)
            && cached.read_at >= ticket.at
            && cached.version > version
        {
            return;
        }
        // Bounded by the number of distinct keys read; drop stale entries
        // now and then so it does not grow with guilds that left. The next
        // look waits until the map has doubled: with many fresh entries, a
        // look at each insert would read the whole map every time.
        if cache.entries.len() >= cache.sweep_at.max(MIN_SWEEP) {
            let now = self.inner.clock.mono();
            cache
                .entries
                .retain(|_, cached| now.saturating_duration_since(cached.read_at) < ttl);
            cache.sweep_at = cache.entries.len() * 2;
        }
        cache.entries.insert(key.to_owned(), entry);
    }

    /// Forgets `key`, so the next read goes to the backend, and makes
    /// every [`remember`](Self::remember) whose ticket was taken before
    /// this call a no-op.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn forget(&self, key: &str) {
        let mut cache = self.cache();
        cache.entries.remove(key);
        cache.forgets = cache.forgets.wrapping_add(1);
    }
}

/// How long a [`LeaderLease`] is held unless [`LeaderLease::ttl`] says
/// otherwise: long enough to cover a rolling restart of every process.
pub const DEFAULT_LEADER_TTL: Duration = Duration::from_secs(10 * 60);

impl Store {
    /// A named lease on this store that elects one process as the leader
    /// for a piece of work, such as syncing the commands
    /// ([`CommandSyncPolicy::leader`]).
    ///
    /// Nothing is taken here: the lease is acquired by whatever uses it,
    /// under the key `rda:lease:{name}` (plus what that user appends). All
    /// processes of a bot must use the same `name` and share the backend,
    /// such as Redis; with a [`Memory`] store only clients of the same
    /// process see each other.
    ///
    /// ```
    /// use rda::client::CommandSyncPolicy;
    /// use rda::store::Store;
    ///
    /// fn policy(store: &Store) -> CommandSyncPolicy {
    ///     CommandSyncPolicy::leader(store.lease("command-sync"))
    /// }
    /// ```
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`CommandSyncPolicy::leader`]: crate::client::CommandSyncPolicy::leader"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`CommandSyncPolicy::leader`]: crate#feature-flags"
    )]
    pub fn lease(&self, name: impl Into<String>) -> LeaderLease {
        LeaderLease {
            store: self.clone(),
            name: name.into(),
            ttl: DEFAULT_LEADER_TTL,
        }
    }
}

/// A named lease that elects one leader among the processes sharing a
/// [`Store`]; made with [`Store::lease`].
///
/// The holder keeps it until its [TTL](Self::ttl) runs out (it is not
/// renewed), so work done "once per deployment", such as a command sync,
/// is done by the first process that starts and skipped by the others for
/// that long.
#[derive(Clone)]
pub struct LeaderLease {
    store: Store,
    name: String,
    ttl: Duration,
}

impl LeaderLease {
    /// Sets how long the leader holds the lease;
    /// [`DEFAULT_LEADER_TTL`] (10 minutes) by default. A zero TTL is
    /// raised to one second, since a lease that is already expired elects
    /// nobody.
    #[must_use]
    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.max(Duration::from_secs(1));
        self
    }

    /// The name given to [`Store::lease`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The store the lease lives in.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// How long the leader holds the lease.
    pub fn duration(&self) -> Duration {
        self.ttl
    }

    /// The lease key with `suffix` appended: `rda:lease:{name}:{suffix}`.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn key(&self, suffix: &str) -> String {
        format!("rda:lease:{}:{suffix}", self.name)
    }
}

impl fmt::Debug for LeaderLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeaderLease")
            .field("name", &self.name)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

/// `duration` in nanoseconds, saturating.
fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("cache_ttl", &self.ttl())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;
    use std::time::Duration;

    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;

    use super::Store;

    fn store() -> Store {
        Store::in_memory_with_clock(Arc::new(TestClock::new(Wall::from_unix_millis(
            1_800_000_000_000,
        ))))
    }

    fn value(n: u32) -> Arc<dyn Any + Send + Sync> {
        Arc::new(n)
    }

    fn cached(store: &Store, key: &str) -> Option<(u32, Option<u64>)> {
        let cached = store.cached(key)?;
        Some((*cached.value.downcast::<u32>().ok()?, cached.version))
    }

    #[tokio::test(start_paused = true)]
    async fn cache_for_applies_to_every_clone() {
        let store = store();
        let shared = store.clone();
        let _ = store.cache_for(Duration::ZERO);
        let ticket = shared.ticket();
        shared.remember("k", value(1), Some(1), ticket);
        assert!(shared.cached("k").is_none(), "a zero TTL caches nothing");
        assert!(format!("{shared:?}").contains("0ns"));
    }

    #[tokio::test(start_paused = true)]
    async fn stale_entries_are_dropped_when_the_cache_has_doubled() {
        let store = store();
        let fill = |from: usize, to: usize| {
            for n in from..to {
                store.remember(&n.to_string(), value(1), Some(1), store.ticket());
            }
        };
        fill(0, super::MIN_SWEEP + 1);
        // All were fresh: nothing went, and the next look comes later.
        assert_eq!(store.cache().entries.len(), super::MIN_SWEEP + 1);
        assert_eq!(store.cache().sweep_at, super::MIN_SWEEP * 2);
        rda_base::time::Clock::sleep(&*store.inner.clock, store.ttl()).await;
        fill(super::MIN_SWEEP + 1, super::MIN_SWEEP * 2);
        assert_eq!(store.cache().entries.len(), super::MIN_SWEEP * 2);
        fill(super::MIN_SWEEP * 2, super::MIN_SWEEP * 2 + 1);
        assert_eq!(store.cache().entries.len(), super::MIN_SWEEP);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_read_does_not_replace_a_newer_value() {
        let store = store();
        let read = store.ticket();
        // A write finishes while the read is still on its way.
        let write = store.ticket();
        store.remember("k", value(2), Some(20), write);
        store.remember("k", value(1), Some(10), read);
        assert_eq!(cached(&store, "k"), Some((2, Some(20))));
        // An absent value read at the same time is older too.
        store.remember("k", value(0), None, read);
        assert_eq!(cached(&store, "k"), Some((2, Some(20))));
        // A read that starts later replaces it, whatever its version: it
        // saw the backend after the write.
        rda_base::time::Clock::sleep(&*store.inner.clock, secs(1)).await;
        let later = store.ticket();
        store.remember("k", value(0), None, later);
        assert_eq!(cached(&store, "k"), Some((0, None)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_that_started_before_a_forget_is_not_kept() {
        let store = store();
        let read = store.ticket();
        store.forget("k");
        store.remember("k", value(1), Some(10), read);
        assert_eq!(cached(&store, "k"), None);
        let after = store.ticket();
        store.remember("k", value(1), Some(10), after);
        assert_eq!(cached(&store, "k"), Some((1, Some(10))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_role_comes_from_another_store() {
        use rda_store::Expect;

        let (one, other) = (store(), store());
        let ticket = one.ticket();
        one.remember("k", value(1), Some(1), ticket);
        let mixed = one.clone().with_kv(Arc::clone(other.kv()));
        assert!(mixed.cached("k").is_none(), "cached from the old role");
        let put = mixed.kv().put("k", b"x".to_vec(), None, Expect::Any);
        put.await.unwrap();
        assert!(other.kv().get("k").await.unwrap().is_some());
        assert!(one.kv().get("k").await.unwrap().is_none());
        assert_eq!(mixed.backend(), "memory");
        let mixed = mixed.with_queues(Arc::clone(other.queues()));
        assert!(Arc::ptr_eq(mixed.queues(), other.queues()));
        assert!(Arc::ptr_eq(mixed.leases(), one.leases()));
        assert_eq!(mixed.backend(), "custom");
    }

    #[test]
    fn a_store_with_an_identify_queue_counts_as_shared() {
        let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let own = Store::new(rda_store::Memory::new(clock.clone()), clock.clone());
        assert!(!own.is_shared());
        let queue = rda_store::identify::MemoryIdentifyQueue::new(clock);
        assert!(own.with_identify_queue(Arc::new(queue)).is_shared());
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_has_blobs_where_it_was_told_to_put_them() {
        let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let custom = Store::new(rda_store::Memory::new(clock.clone()), clock);
        let error = custom.blobs().unwrap_err();
        assert_eq!(error.kind(), rda_store::StoreErrorKind::Invalid);
        assert!(error.to_string().contains("blobs_in"), "{error}");

        // Clones share them, and the memory store has its own.
        let memory = store();
        let blobs = memory.clone().blobs().unwrap();
        blobs.put("a", "x").await.unwrap();
        let read = memory.blobs().unwrap().get("a").await.unwrap();
        assert_eq!(read.as_deref(), Some(&b"x"[..]));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn blobs_go_to_the_directory_given() {
        let path = std::env::temp_dir().join(format!("rda-blobs-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let store = store().blobs_in(&path).unwrap();
        store.blobs().unwrap().put("a/b.txt", "x").await.unwrap();
        assert_eq!(std::fs::read(path.join("a").join("b.txt")).unwrap(), b"x");
        drop(store);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn a_memory_store_shares_no_identify_queue() {
        assert!(store().identify_queue().is_none());
    }

    /// Runs only when `RDA_TEST_POSTGRES_URL` names a Postgres database.
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    #[tokio::test]
    async fn a_postgres_store_shares_state_and_identify_pacing() {
        use rda_store::Expect;
        use rda_store::identify::IdentifyRequest;

        let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
            return;
        };
        let clock = Arc::new(rda_rt::tokio::RealClock::new());
        let key = format!(
            "test:{}:{}",
            std::process::id(),
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let connect = || async {
            rda_postgres::PostgresStore::builder(&url)
                .schema("rda_test_store")
                .connect()
                .await
                .unwrap()
        };
        let (one, two) = (
            Store::from_postgres(connect().await),
            Store::from_postgres(connect().await),
        );
        one.kv()
            .put(&key, b"shared".to_vec(), None, Expect::Any)
            .await
            .unwrap();
        let entry = two.kv().get(&key).await.unwrap().unwrap();
        assert_eq!(entry.value, b"shared");
        let queue = one.identify_queue().unwrap();
        queue.acquire(IdentifyRequest::new(0, 1)).await.unwrap();
        two.kv().delete(&key, Expect::Any).await.unwrap();
        // Connecting fails without showing the password.
        let error = Store::postgres("postgres://user:hunter2@127.0.0.1:1/db")
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }

    /// Runs only when `RDA_TEST_REDIS_URL` names a Redis server.
    #[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
    #[tokio::test]
    async fn a_redis_store_shares_state_and_identify_pacing() {
        use rda_store::Expect;
        use rda_store::identify::IdentifyRequest;

        let Some(url) = crate::test_redis::url() else {
            return;
        };
        let prefix = crate::test_redis::prefix("store");
        let connect = || async {
            Store::from_redis(
                rda_redis::RedisStore::builder(&url)
                    .prefix(&prefix)
                    .connect()
                    .await
                    .unwrap(),
            )
        };
        let (one, two) = (connect().await, connect().await);
        one.kv()
            .put("k", b"shared".to_vec(), None, Expect::Any)
            .await
            .unwrap();
        let entry = two.kv().get("k").await.unwrap().unwrap();
        assert_eq!(entry.value, b"shared");
        let queue = one.identify_queue().unwrap();
        queue.acquire(IdentifyRequest::new(0, 1)).await.unwrap();
        two.kv().delete("k", Expect::Any).await.unwrap();
        crate::test_redis::delete_keys(&url, &prefix).await;
        // Connecting fails without showing the password.
        let error = Store::redis("redis://:hunter2@127.0.0.1:1")
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
}
