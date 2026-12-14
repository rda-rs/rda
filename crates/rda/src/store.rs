//! The bot's durable store: one backend for key-value data, leases and
//! queues, shared by the features that keep state across restarts.
//!
//! A [`Store`] wraps a backend from [`rda_store`]: [`Memory`] for tests
//! and single-process bots that can lose their state on restart, or
//! [`LocalStore`](rda_store::LocalStore) (feature `local` of `rda-store`)
//! for a file on disk. Give it to the client with
//! [`ClientBuilder::store`](crate::client::ClientBuilder::store); the
//! features that need one (such as [`GuildConfig`](crate::config::GuildConfig))
//! find it there.
//!
//! ```
//! use std::sync::Arc;
//! use rda::store::Store;
//! use rda_base::time::Clock;
//!
//! fn store(clock: Arc<dyn Clock>) -> Store {
//!     Store::memory(clock)
//! }
//! ```

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_store::{Kv, LeaseStore, Memory, QueueStore};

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
/// time.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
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
    clock: Arc<dyn Clock>,
    ttl: Duration,
    cache: Mutex<HashMap<String, Cached>>,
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
    /// A store on `backend`, which serves all three roles; `clock` times
    /// the cache.
    pub fn new<B>(backend: B, clock: Arc<dyn Clock>) -> Self
    where
        B: Kv + LeaseStore + QueueStore + Send + Sync,
    {
        let backend = Arc::new(backend);
        Self {
            inner: Arc::new(Inner {
                kv: backend.clone(),
                leases: backend.clone(),
                queues: backend,
                clock,
                ttl: DEFAULT_CACHE_TTL,
                cache: Mutex::default(),
            }),
        }
    }

    /// A store in memory ([`Memory`]): fast and gone when the process
    /// ends. For tests and for bots whose state may be lost.
    pub fn memory(clock: Arc<dyn Clock>) -> Self {
        Self::new(Memory::new(Arc::clone(&clock)), clock)
    }

    /// How long a cached value is trusted (default
    /// [`DEFAULT_CACHE_TTL`]); [`Duration::ZERO`] reads the backend every
    /// time. Set it before the store is shared.
    #[must_use]
    pub fn cache_for(mut self, ttl: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.ttl = ttl;
        }
        self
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
        let cache = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = cache.get(key)?;
        let age = self
            .inner
            .clock
            .mono()
            .saturating_duration_since(entry.read_at);
        (age < self.inner.ttl).then(|| entry.clone())
    }

    /// Remembers `value` at `version` for `key`.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn remember(
        &self,
        key: &str,
        value: Arc<dyn Any + Send + Sync>,
        version: Option<u64>,
    ) {
        let entry = Cached {
            value,
            version,
            read_at: self.inner.clock.mono(),
        };
        let mut cache = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Bounded by the number of distinct keys read; drop stale entries
        // now and then so it does not grow with guilds that left.
        if cache.len() >= 4096 {
            let now = self.inner.clock.mono();
            let ttl = self.inner.ttl;
            cache.retain(|_, cached| now.saturating_duration_since(cached.read_at) < ttl);
        }
        cache.insert(key.to_owned(), entry);
    }

    /// Forgets `key`, so the next read goes to the backend.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn forget(&self, key: &str) {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("cache_ttl", &self.inner.ttl)
            .finish_non_exhaustive()
    }
}
