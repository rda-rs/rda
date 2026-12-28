//! Zero-downtime deploys: a restarted bot resumes its gateway sessions
//! instead of identifying, so no event is lost while it was down.
//!
//! Turn it on with
//! [`ClientBuilder::persist_sessions`](crate::client::ClientBuilder::persist_sessions)
//! and a durable [`Store`] (for one machine, a
//! `LocalStore` file). Then:
//!
//! - **At shutdown** (ctrl-c, SIGTERM or [`Client::shutdown`](crate::client::Client::shutdown)),
//!   each shard closes its connection with code 4000, which keeps the
//!   session valid on Discord's side. Once the running handlers have
//!   finished, the client stores per shard the session ID, its resume URL
//!   and the *watermark*: the sequence number up to which every event was
//!   fully handled.
//! - **At startup**, each shard takes its lease in the store (waiting while
//!   another process still holds it, so two processes never use one
//!   session), reads the saved session, and resumes it if it is recent
//!   enough ([`Persistence::max_session_age`]) and the token, intents and
//!   shard count did not change. Discord then replays every event after the
//!   watermark, including the ones that were received but not finished
//!   before the shutdown.
//!
//! # Deploys and the store
//!
//! Waiting for another process's lease needs a store both processes can
//! open at once. A `LocalStore` file cannot be: the process that has it
//! open holds an exclusive lock on it, so a second process fails to open
//! the store (and so to build its client) until the first one has exited.
//! With a `LocalStore`, deploy by stopping the old process and then
//! starting the new one, within [`Persistence::max_session_age`].
//! Overlapping deploys (rolling updates, a new container started before
//! the old one stops) need a shared store such as Redis or PostgreSQL; the
//! new process then waits for each shard's lease as described above.
//!
//! # The cache
//!
//! A resumed session does not send `GUILD_CREATE` again, so with a cache
//! the client also saves, per shard, a snapshot of the cached guilds
//! ([`rda_cache::snapshot`]) before the session record, and restores it at
//! the next start before any replayed event is applied. Each guild keeps
//! the position of the last event it applied, so a replayed event the
//! snapshot already contains is not applied twice (handlers still receive
//! it). Presences and messages are never written. A shard whose snapshot is
//! missing or damaged identifies instead of resuming with an incomplete
//! cache; snapshots expire after [`Persistence::max_snapshot_age`] (not
//! before the session itself may no longer be resumed) and are
//! deleted once used, or when the session record that should point at one
//! could not be saved. Each start also purges the store's expired entries,
//! so a snapshot or record nobody used does not stay on disk.
//!
//! A shard whose session is too old, or that Discord no longer knows,
//! identifies as before. A process that crashes saves nothing: the next
//! start identifies.
//!
//! # Losing a lease
//!
//! While a shard runs, the client renews its lease. If the lease is lost
//! (the store reports it expired or taken by another process, or no
//! renewal succeeded for 0.6 of [`Persistence::lease_ttl`], for example
//! during a store outage), another process may start the same shard, and
//! two connections would deliver the same events twice. So the client
//! *fences* the shard itself, well before the lease can pass to anyone
//! else:
//!
//! 1. The shard stops at once. It closes its connection with close code
//!    1000, which ends its session on Discord's side, so neither this nor
//!    another process can resume it. Nothing is saved for it, now or at
//!    shutdown. Events its handlers are still running finish; Discord
//!    does not send that shard's events to this process any more.
//! 2. The loss is logged as an error and counted in
//!    `rda_gateway_session_lease_lost_total{shard,reason}`, and the shard
//!    reports as disconnected in the client's health.
//! 3. The client waits for the lease like at startup (while another
//!    process holds it, until that one stops). Once it has the lease
//!    again, it deletes any session saved for the shard in the meantime
//!    and starts the shard with a new session (IDENTIFY).
//!
//! The rest of the process goes on: the other shards are not affected.
//! The same rule holds for jobs, whose worker stops a job whose claim it
//! can no longer renew.
//!
//! # Shard generations
//!
//! When the bot's shards run in several processes that share a store, the
//! processes reshard together (a 4011 close makes them start a new
//! *generation* of shards and cut over to it), and every generation keeps
//! its sessions and leases apart from the others: shard 0 of the old and
//! of the new generation never share a lease or a saved session.
//!
//! - A process that starts reads which generation the bot runs and resumes
//!   that generation's saved sessions, so a deploy after a reshard
//!   resumes the new shards.
//! - The shards a process starts for a generation being prepared take
//!   their leases in that generation first and connect with new sessions
//!   (a session saved for them earlier is removed, not resumed). At
//!   shutdown their sessions are saved like the serving ones', so a
//!   process that stops during a reshard resumes them if the new
//!   generation took over while it was down.
//! - After a cut-over the old generation's shards close with code 1000,
//!   which ends their sessions, and its leases are released without
//!   saving anything.
//!
//! A client that runs every shard itself (no shard range) reshards on its
//! own: it takes the leases of the shards the new count adds, starts the new
//! shards with new sessions, and cuts over once all are connected. The
//! leases pass to the new shards, the old ones close with code 1000, and a
//! later shutdown saves the sessions of the new shards. The next start
//! resumes them when Discord still recommends that shard count, and
//! identifies otherwise. A lease that is lost while the new shards connect
//! stops the client ([`FatalReason::ShardingRequired`]); start it again.
//!
//! [`FatalReason::ShardingRequired`]: rda_gateway::shard::close::FatalReason::ShardingRequired

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_gateway::persist::generation::GENERATION_EPOCHS;
use rda_gateway::persist::lease::{self, LeaseKeeper};
use rda_gateway::persist::{self, SessionPark, StoredSession};
use rda_gateway::shard::session::ShardId;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::tokio::Cancellation;
use rda_rt::tokio::TaskTracker;
use rda_store::session::SessionStore;
use rda_store::{Kv, Lease};
use tokio::sync::mpsc;

use crate::config::ShardRange;
use crate::store::Store;

/// The settings of session persistence; see the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Persistence {
    /// How old a saved session may be and still be resumed, counted from
    /// when the shard's connection closed at shutdown (not from when the
    /// session was written after the handlers drained). Default 2
    /// minutes ([`persist::DEFAULT_MAX_SESSION_AGE`]): Discord does not
    /// document how long it keeps a closed session, and trying a session it
    /// dropped only costs one extra round trip before identifying. The cache
    /// snapshot of the session is kept at least as long.
    pub max_session_age: Duration,
    /// How long a saved cache snapshot is kept. Default 10 minutes. A
    /// snapshot is only used together with a resumable session, so this
    /// mostly bounds how long cached data stays on disk.
    ///
    /// A session is not resumed without its snapshot, so a snapshot is kept
    /// for at least [`max_session_age`](Self::max_session_age), also when
    /// this is shorter.
    pub max_snapshot_age: Duration,
    /// How long a shard's lease lasts without renewal. Default 15 s; it is
    /// renewed every third of that. When a process stops without releasing
    /// its leases (a crash), the next one waits this long before it starts
    /// the affected shards.
    ///
    /// A renewal that fails because the store is unavailable is retried
    /// every tenth of the TTL. A lease the store reports as lost, or one
    /// without a confirmed renewal for 0.6 of the TTL, is given up, before
    /// another process could take the shard over: the shard stops at once
    /// (see [Losing a lease](crate::persist#losing-a-lease)).
    pub lease_ttl: Duration,
}

impl Default for Persistence {
    fn default() -> Self {
        Self {
            max_session_age: persist::DEFAULT_MAX_SESSION_AGE,
            max_snapshot_age: Duration::from_secs(600),
            lease_ttl: Duration::from_secs(15),
        }
    }
}

impl Persistence {
    /// The default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`max_session_age`](Self::max_session_age).
    #[must_use]
    pub fn max_session_age(mut self, age: Duration) -> Self {
        self.max_session_age = age;
        self
    }

    /// Sets [`max_snapshot_age`](Self::max_snapshot_age).
    #[must_use]
    pub fn max_snapshot_age(mut self, age: Duration) -> Self {
        self.max_snapshot_age = age;
        self
    }

    /// How long a snapshot is kept: a session that may still be resumed
    /// needs its own.
    #[cfg(feature = "cache")]
    fn snapshot_ttl(&self) -> Duration {
        self.max_snapshot_age.max(self.max_session_age)
    }

    /// Sets [`lease_ttl`](Self::lease_ttl); at least one second.
    #[must_use]
    pub fn lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_secs(1));
        self
    }
}

/// What one run of the client needs to save its sessions.
pub(crate) struct Persister {
    sessions: SessionStore,
    /// The key-value side of the store, purged of expired entries at
    /// startup.
    kv: Arc<dyn Kv>,
    #[cfg(feature = "cache")]
    snapshots: rda_store::session::SnapshotStore,
    /// The client's cache, saved and restored with the sessions.
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
    options: Persistence,
    owner: String,
    clock: Arc<dyn Clock>,
    token: Token,
    intents: Intents,
}

/// The shards of one run: their leases (`None` once lost), the sessions
/// to resume and where the shards leave theirs.
pub(crate) struct Started {
    /// The shards of the run; the vectors below are indexed from its
    /// first shard.
    range: ShardRange,
    /// The sessions and leases of the shards' generation.
    sessions: SessionStore,
    /// The client's number of the shard generation these shards belong to.
    /// The same as that of `sessions` when processes reshard together; a
    /// client that reshards on its own counts here and keeps every session
    /// in the same place, where the next start looks for it.
    number: Arc<AtomicU64>,
    /// Keeps the leases (by index from the first shard) renewed until
    /// [`Persister::finish`] is done; shared with the tasks that take a
    /// lost lease again.
    leases: Arc<LeaseKeeper>,
    pub(crate) resume: Vec<Option<StoredSession>>,
    pub(crate) parks: Vec<SessionPark>,
}

impl Started {
    /// The shard generation of these shards.
    pub(crate) fn generation(&self) -> u64 {
        self.number.load(Ordering::Acquire)
    }

    /// For a client that reshards on its own: the generation its resumed
    /// sessions were opened in (0 without any), which becomes the number
    /// of these shards. The next generation then counts its session epochs
    /// above theirs, so the cache takes its events for newer ones.
    pub(crate) fn continue_generation(&self) -> u64 {
        let number = self
            .resume
            .iter()
            .flatten()
            .map(|stored| stored.epoch / GENERATION_EPOCHS)
            .max()
            .unwrap_or(0);
        self.number.store(number, Ordering::Release);
        number
    }

    /// The shards of generation `number`, which has all shards of `range`,
    /// take the place of these after [`Persister::grow`]: their sessions
    /// (left in `parks`) are the ones saved at shutdown.
    pub(crate) fn cut_over(&mut self, number: u64, range: ShardRange, parks: Vec<SessionPark>) {
        self.number.store(number, Ordering::Release);
        self.range = range;
        self.resume = parks.iter().map(|_| None).collect();
        self.parks = parks;
    }

    /// The shards these leases are for.
    pub(crate) fn range(&self) -> ShardRange {
        self.range
    }

    /// Whether the run holds the lease of shard `shard` now.
    pub(crate) fn holds(&self, shard: u32) -> bool {
        self.leases.get(self.index(shard)).is_some()
    }

    /// The index of shard `shard` in the run's vectors.
    pub(crate) fn index(&self, shard: u32) -> usize {
        (shard - self.range.start()) as usize
    }
}

/// A shard whose session lease the run gave up: the client stops the
/// shard, so that it never runs in two processes at once.
#[derive(Debug)]
pub(crate) struct LostLease {
    /// The shard generation of the shard.
    pub(crate) generation: u64,
    /// The shard number.
    pub(crate) shard: u32,
    /// The `reason` label of the lost-lease metric: `conflict` or
    /// `unconfirmed`.
    pub(crate) reason: &'static str,
}

impl Persister {
    pub(crate) fn new(
        store: &Store,
        options: Persistence,
        clock: Arc<dyn Clock>,
        owner: String,
        token: Token,
        intents: Intents,
        #[cfg(feature = "cache")] cache: Option<Arc<rda_cache::Cache>>,
    ) -> Self {
        Self {
            sessions: SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases())),
            kv: Arc::clone(store.kv()),
            #[cfg(feature = "cache")]
            snapshots: rda_store::session::SnapshotStore::new(Arc::clone(store.kv())),
            #[cfg(feature = "cache")]
            cache,
            options,
            owner,
            clock,
            token,
            intents,
        }
    }

    /// Takes the lease of every shard of `range` in shard generation
    /// `generation` (waiting for leases held by another process) and reads
    /// their saved sessions: kept for resuming when `resume` is set,
    /// removed otherwise (the shards of a generation being prepared start
    /// with new sessions). `None` if `cancel` fired first; the leases
    /// taken so far are released. Leases the renewal later gives up are
    /// reported on `lost`.
    ///
    /// The leases are renewed from the moment they are taken until
    /// [`finish`](Self::finish) has saved the sessions, so neither waiting
    /// here for another shard's lease nor a long drain at shutdown lets
    /// them expire.
    pub(crate) async fn start(
        self: Arc<Self>,
        range: ShardRange,
        generation: u64,
        resume: bool,
        lost: mpsc::UnboundedSender<LostLease>,
        cancel: Cancellation,
    ) -> Option<Started> {
        // Snapshots and records that were never used (a crash, a failed
        // save, a restart after they expired) are only dropped from a store
        // without native expiry when expired entries are purged.
        match self.kv.purge_expired().await {
            Ok(0) => {}
            Ok(purged) => tracing::debug!(purged, "purged expired store entries"),
            Err(error) => tracing::warn!(%error, "could not purge expired store entries"),
        }
        let total = range.total();
        let sessions = self.sessions.clone().generation(generation);
        // A lease given up stops its shard: the client is told which.
        let first = range.start();
        let number = Arc::new(AtomicU64::new(generation));
        let current = Arc::clone(&number);
        let on_loss = Box::new(move |index: usize, loss: lease::LeaseLoss| {
            let _ = lost.send(LostLease {
                generation: current.load(Ordering::Acquire),
                shard: first + u32::try_from(index).unwrap_or(u32::MAX - first),
                reason: loss.label(),
            });
        });
        let (leases, renewal) = LeaseKeeper::new(
            sessions.clone(),
            self.options.lease_ttl,
            Arc::clone(&self.clock),
            on_loss,
        );
        // On its own rather than with the client's tasks: the leases must
        // outlive the drain at shutdown, until the sessions are saved. It
        // ends when the leases are released or the keeper is dropped.
        tokio::spawn(renewal);
        let leases = Arc::new(leases);
        let mut resumed = Vec::new();
        for number in range.shards() {
            let Some((lease, confirmed)) = self.acquire(&sessions, number, &cancel).await else {
                leases.release().await;
                return None;
            };
            // Renewed from here on: restoring a large cache snapshot may
            // take a while.
            leases.push(lease.clone(), confirmed);
            if resume {
                resumed.push(self.take_session(&sessions, number, total, &lease).await);
            } else {
                self.discard_session(&sessions, number, &lease).await;
                resumed.push(None);
            }
        }
        Some(Started {
            range,
            sessions,
            number,
            leases,
            resume: resumed,
            parks: range.shards().map(|_| SessionPark::new()).collect(),
        })
    }

    /// Before a client that runs every shard starts a new generation next
    /// to the shards of `started`: called with the new shard count, it takes
    /// the leases of the shards the larger count adds (waiting like at
    /// startup while another process holds one) and removes sessions saved
    /// for them. The leases of the shard numbers both generations have stay
    /// as they are, so no other process can start one of them meanwhile. Use
    /// it once per `started`; [`Started::cut_over`] then hands the leases on.
    ///
    /// The future never completes once `cancel` fired. It fails with the
    /// number of a shard whose lease this process does not hold now.
    pub(crate) fn grow(
        self: &Arc<Self>,
        started: &Started,
        cancel: &Cancellation,
    ) -> impl FnOnce(u32) -> BoxFuture<'static, Result<(), u32>> + Send + use<> {
        let this = Arc::clone(self);
        let leases = Arc::clone(&started.leases);
        let sessions = started.sessions.clone();
        let held = started.range.total();
        let cancel = cancel.clone();
        move |total| {
            Box::pin(async move {
                for shard in held..total {
                    let Some((lease, confirmed)) = this.acquire(&sessions, shard, &cancel).await
                    else {
                        return std::future::pending().await;
                    };
                    // Renewed from here on, and released with the others.
                    leases.push(lease.clone(), confirmed);
                    this.discard_session(&sessions, shard, &lease).await;
                }
                match (0..total).find(|&shard| leases.get(shard as usize).is_none()) {
                    Some(shard) => Err(shard),
                    None => Ok(()),
                }
            })
        }
    }

    /// After shard `shard` of `started` stopped because its lease was
    /// lost (it had reached session epoch `epoch`): takes the lease again
    /// in a task on `tracker`, waiting like at startup while another
    /// process holds it, deletes any session saved for the shard meanwhile,
    /// and then sends `(generation, shard, epoch)` on `done` for the
    /// client to start the shard with a new session. Gives up when
    /// `cancel` fires.
    pub(crate) fn reacquire_later(
        self: &Arc<Self>,
        started: &Started,
        shard: u32,
        epoch: u64,
        cancel: &Cancellation,
        tracker: &TaskTracker,
        done: mpsc::UnboundedSender<(u64, u32, u64)>,
    ) {
        let this = Arc::clone(self);
        let leases = Arc::clone(&started.leases);
        let sessions = started.sessions.clone();
        let number = started.generation();
        let index = started.index(shard);
        let cancel = cancel.clone();
        // Tracked: shutdown waits for it, and it ends with `cancel`.
        let _ = tracker.spawn(async move {
            let Some((lease, confirmed)) = this.acquire(&sessions, shard, &cancel).await else {
                return;
            };
            // Renewed from here on.
            leases.restore(index, lease.clone(), confirmed);
            this.discard_session(&sessions, shard, &lease).await;
            tracing::info!(
                shard,
                "holding this shard's session lease again; starting the shard with a new session"
            );
            let _ = done.send((number, shard, epoch));
        });
    }

    /// Deletes the session saved for `shard`, and its cache snapshot, under
    /// `lease`: written by another process that held the shard while this
    /// one did not, it is not resumed here (the shard identifies).
    async fn discard_session(&self, sessions: &SessionStore, shard: u32, lease: &Lease) {
        let record = match sessions.load(shard).await {
            Ok(Some(record)) => record,
            Ok(None) => return,
            Err(error) => {
                // Overwritten or expired in time; never resumed by this run.
                tracing::debug!(shard, %error, "the saved session is unreadable");
                return;
            }
        };
        if let Err(error) = sessions.delete(shard, lease).await {
            tracing::warn!(shard, %error, "could not remove the saved session");
            return;
        }
        #[cfg(feature = "cache")]
        if let Some(snapshot) = record.snapshot
            && let Err(error) = self.snapshots.delete(shard, snapshot).await
        {
            tracing::warn!(shard, %error, "could not delete an unused cache snapshot");
        }
        #[cfg(not(feature = "cache"))]
        let _ = record;
        tracing::info!(
            shard,
            generation = sessions.shard_generation(),
            "removed a session saved earlier for this shard; not resuming it"
        );
    }

    /// Takes the lease of `shard`, waiting while another process holds it;
    /// returns it with the time it was asked for, from when it surely
    /// lasts its TTL. `None` if `cancel` fired first.
    async fn acquire(
        &self,
        sessions: &SessionStore,
        shard: u32,
        cancel: &Cancellation,
    ) -> Option<(Lease, Mono)> {
        lease::acquire(
            sessions,
            shard,
            &self.owner,
            self.options.lease_ttl,
            &*self.clock,
            cancel,
        )
        .await
    }

    async fn take_session(
        &self,
        sessions: &SessionStore,
        number: u32,
        total: u32,
        lease: &Lease,
    ) -> Option<StoredSession> {
        let record = match sessions.load(number).await {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(shard = number, %error, "the saved session is unreadable; identifying");
                return None;
            }
        };
        // A record is used at most once: a crash later in this run must not
        // resume from this old watermark.
        if let Err(error) = sessions.delete(number, lease).await {
            tracing::warn!(shard = number, %error, "could not remove the saved session; identifying");
            return None;
        }
        // A shard of the client's range, so below its total.
        let shard = ShardId::new(number, total)?;
        let eligible = persist::resume_from(
            &record,
            shard,
            self.intents,
            &self.token,
            self.clock.wall(),
            self.options.max_session_age,
        );
        // The snapshot is loaded only for a session that is resumed, and
        // used once either way.
        #[cfg(feature = "cache")]
        let restored = self
            .restore_cache(shard, record.snapshot, eligible.is_ok())
            .await;
        #[cfg(not(feature = "cache"))]
        let restored: Result<(), String> = Ok(());
        let stored = match (eligible, restored) {
            (Ok(stored), Ok(())) => stored,
            (Err(reason), _) => {
                tracing::info!(shard = number, %reason, "not resuming the saved session; identifying");
                return None;
            }
            (Ok(_), Err(reason)) => {
                // Without the cache's contents a resume would leave it
                // incomplete: GUILD_CREATE is not sent again.
                tracing::info!(shard = number, %reason, "not resuming the saved session; identifying");
                return None;
            }
        };
        tracing::info!(
            shard = number,
            seq = stored.seq,
            unfinished = record.received_seq.saturating_sub(record.watermark_seq),
            "resuming the gateway session saved by the previous process"
        );
        Some(stored)
    }

    /// Loads cache snapshot `id` of `shard` into the cache when `wanted`,
    /// and deletes it. Without a cache there is nothing to load.
    #[cfg(feature = "cache")]
    async fn restore_cache(
        &self,
        shard: ShardId,
        id: Option<u64>,
        wanted: bool,
    ) -> Result<(), String> {
        let Some(id) = id else {
            return match self.cache {
                Some(_) => Err("the session has no cache snapshot".to_owned()),
                None => Ok(()),
            };
        };
        let Some(cache) = &self.cache else {
            // Written by a run with a cache; nothing will read it now.
            if let Err(error) = self.snapshots.delete(shard.number(), id).await {
                tracing::warn!(shard = shard.number(), %error, "could not delete an unused cache snapshot");
            }
            return Ok(());
        };
        let loaded = if wanted {
            self.snapshots.get(shard.number(), id).await
        } else {
            Ok(None)
        };
        if let Err(error) = self.snapshots.delete(shard.number(), id).await {
            tracing::warn!(shard = shard.number(), %error, "could not delete the used cache snapshot");
        }
        let bytes = match loaded {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err("the cache snapshot is gone".to_owned()),
            Err(error) => return Err(format!("the cache snapshot is unreadable: {error}")),
        };
        let cache = Arc::clone(cache);
        let (number, total) = (shard.number(), shard.total());
        let report = tokio::task::spawn_blocking(move || cache.restore(&bytes, number, total))
            .await
            .map_err(|error| format!("restoring the cache snapshot failed: {error}"))?
            .map_err(|error| error.to_string())?;
        tracing::info!(
            shard = number,
            guilds = report.guilds,
            members = report.members,
            "restored the cache from the snapshot"
        );
        Ok(())
    }

    /// Writes a snapshot of `shard`'s part of the cache; returns its ID,
    /// `None` without a cache, or an error saying why it failed.
    #[cfg(feature = "cache")]
    async fn save_cache(&self, shard: ShardId) -> Result<Option<u64>, String> {
        let Some(cache) = &self.cache else {
            return Ok(None);
        };
        // The processing tasks have stopped: no event is half applied.
        let snapshot = cache.snapshot(shard.number(), shard.total());
        let bytes = tokio::task::spawn_blocking(move || snapshot.encode())
            .await
            .map_err(|error| format!("encoding the cache snapshot failed: {error}"))?;
        self.snapshots
            .put(shard.number(), &bytes, self.options.snapshot_ttl())
            .await
            .map(Some)
            .map_err(|error| format!("writing the cache snapshot failed: {error}"))
    }

    /// After the drain: saves the parked session of every shard that still
    /// holds its lease (unless `save` is false), then stops renewing the
    /// leases and releases them.
    pub(crate) async fn finish(&self, started: Started, save: bool) {
        let mut saved = 0;
        for (index, shard) in started.range.shards().enumerate() {
            // Renewed once more right before the save, so the lease is
            // surely ours for a whole TTL while the snapshot is written.
            let lease = match started.leases.confirm(index).await {
                Ok(Some(lease)) => lease,
                Ok(None) => continue,
                Err(error) => {
                    tracing::error!(shard, %error, "lost this shard's session lease; not saving it");
                    continue;
                }
            };
            let parked = started.parks[index].take();
            if let (true, Some(mut parked)) = (save, parked) {
                // A shard of the started range, so below its total.
                let Some(id) = ShardId::new(shard, started.range.total()) else {
                    continue;
                };
                let mut record = parked.record(id, self.intents, &self.token, self.clock.mono());
                // The snapshot first: the record must only ever point at a
                // complete one.
                #[cfg(feature = "cache")]
                match self.save_cache(id).await {
                    Ok(snapshot) => record.snapshot = snapshot,
                    Err(reason) => {
                        tracing::warn!(shard, %reason, "not saving the session");
                        continue;
                    }
                }
                match started
                    .sessions
                    .save(&mut record, &lease, self.options.max_session_age)
                    .await
                {
                    Ok(()) => saved += 1,
                    Err(error) => {
                        tracing::warn!(shard, %error, "could not save the session");
                        // No record points at the snapshot: nothing would
                        // ever read or delete it.
                        #[cfg(feature = "cache")]
                        if let Some(snapshot) = record.snapshot
                            && let Err(error) = self.snapshots.delete(shard, snapshot).await
                        {
                            tracing::warn!(shard, %error, "could not delete the unused cache snapshot");
                        }
                    }
                }
            }
        }
        // The renewal stops before the release: a renewal after it would
        // only fail.
        started.leases.release().await;
        if saved > 0 {
            tracing::info!(
                shards = saved,
                "saved the gateway sessions; a restart within {} s resumes them",
                self.options.max_session_age.as_secs()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU8;

    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_gateway::persist::ParkedSession;
    use rda_gateway::pipeline::watermark::Watermark;
    use rda_rt::test::TestClock;
    use rda_store::{LeaseStore, Memory, StoreError};

    use super::*;

    const TTL: Duration = Duration::from_secs(15);

    /// What [`Flaky`] answers to a renewal.
    const RENEW: u8 = 0;
    const UNAVAILABLE: u8 = 1;
    const CONFLICT: u8 = 2;

    /// Leases in memory whose renewal (and, with `current` set, the check
    /// of a fenced write) fails on demand.
    struct Flaky {
        inner: Arc<Memory>,
        renew: AtomicU8,
        current: AtomicU8,
    }

    impl LeaseStore for Flaky {
        fn acquire<'a>(
            &'a self,
            key: &'a str,
            owner: &'a str,
            ttl: Duration,
        ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
            self.inner.acquire(key, owner, ttl)
        }

        fn renew<'a>(
            &'a self,
            lease: &'a Lease,
            ttl: Duration,
        ) -> BoxFuture<'a, Result<Lease, StoreError>> {
            match self.renew.load(Ordering::SeqCst) {
                UNAVAILABLE => Box::pin(async { Err(StoreError::unavailable("down")) }),
                CONFLICT => Box::pin(async { Err(StoreError::conflict("taken over")) }),
                _ => self.inner.renew(lease, ttl),
            }
        }

        fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.release(lease)
        }

        fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
            match self.current.load(Ordering::SeqCst) {
                UNAVAILABLE => Box::pin(async { Err(StoreError::unavailable("down")) }),
                _ => self.inner.current(key),
            }
        }
    }

    /// A persister on leases whose renewal the test controls.
    fn flaky() -> (TestClock, SessionStore, Arc<Flaky>, Arc<Persister>) {
        let (clock, memory, leases, persister) = flaky_with(None);
        let sessions = SessionStore::new(memory, leases.clone());
        (clock, sessions, leases, persister)
    }

    /// Like [`flaky`], with the given cache (when the feature is on) and
    /// the memory store itself.
    fn flaky_with(
        #[cfg(feature = "cache")] cache: Option<Arc<rda_cache::Cache>>,
        #[cfg(not(feature = "cache"))] _cache: Option<()>,
    ) -> (TestClock, Arc<Memory>, Arc<Flaky>, Arc<Persister>) {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
        let leases = Arc::new(Flaky {
            inner: Arc::clone(&memory),
            renew: AtomicU8::new(RENEW),
            current: AtomicU8::new(RENEW),
        });
        let sessions = SessionStore::new(memory.clone(), leases.clone());
        let persister = Arc::new(Persister {
            sessions,
            kv: memory.clone(),
            #[cfg(feature = "cache")]
            snapshots: rda_store::session::SnapshotStore::new(memory.clone()),
            #[cfg(feature = "cache")]
            cache,
            options: Persistence::new().lease_ttl(TTL),
            owner: "test-owner".to_owned(),
            clock: Arc::new(clock.clone()),
            token: Token::new("a.b").unwrap(),
            intents: Intents::GUILDS,
        });
        (clock, memory, leases, persister)
    }

    /// Runs one shard whose renewals answer `answer` for `failing`, then
    /// saves; returns whether the session was saved.
    async fn saved_after(answer: u8, failing: Duration) -> bool {
        let (clock, sessions, leases, persister) = flaky();
        let started = start_shards(&persister, ShardRange::full(1).unwrap()).await;
        pass(&clock, Duration::from_secs(4)).await;
        leases.renew.store(answer, Ordering::SeqCst);
        pass(&clock, failing).await;
        leases.renew.store(RENEW, Ordering::SeqCst);
        pass(&clock, Duration::from_secs(1)).await;
        park(&started, 0, 3, &clock);
        persister.finish(started, true).await;
        sessions.load(0).await.unwrap().is_some()
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_is_briefly_down_keeps_the_lease() {
        assert!(saved_after(UNAVAILABLE, Duration::from_secs(3)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_taken_over_is_given_up() {
        assert!(!saved_after(CONFLICT, Duration::from_secs(3)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_not_confirmed_for_most_of_its_ttl_is_given_up() {
        // Unconfirmed for 0.6 of the TTL: given up, although the store
        // answers again before the lease expires there.
        assert!(!saved_after(UNAVAILABLE, TTL * 3 / 5).await);
    }

    fn setup() -> (TestClock, Store, Arc<Persister>) {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        let persister = Arc::new(Persister::new(
            &store,
            Persistence::new().lease_ttl(TTL),
            Arc::new(clock.clone()),
            "test-owner".to_owned(),
            Token::new("a.b").unwrap(),
            Intents::GUILDS,
            #[cfg(feature = "cache")]
            None,
        ));
        (clock, store, persister)
    }

    /// Starts the shards of `range` in shard generation 0, resuming their
    /// saved sessions.
    async fn start_shards(persister: &Arc<Persister>, range: ShardRange) -> Started {
        start_in(persister, range, 0, true).await
    }

    /// Starts the shards of `range` in shard generation `generation`.
    async fn start_in(
        persister: &Arc<Persister>,
        range: ShardRange,
        generation: u64,
        resume: bool,
    ) -> Started {
        Arc::clone(persister)
            .start(
                range,
                generation,
                resume,
                mpsc::unbounded_channel().0,
                Cancellation::new(),
            )
            .await
            .unwrap()
    }

    /// Lets `duration` pass a second at a time, so the renewal task runs
    /// in between like it would in real time.
    async fn pass(clock: &TestClock, duration: Duration) {
        let mut left = duration;
        while !left.is_zero() {
            let step = left.min(Duration::from_secs(1));
            clock.advance(step).await;
            tokio::task::yield_now().await;
            left -= step;
        }
    }

    /// Parks a session of shard `index` of `started` whose events up to
    /// `seq` are done.
    fn park(started: &Started, index: usize, seq: u64, clock: &TestClock) {
        let mut watermark = Watermark::new(64);
        watermark.new_session();
        for seq in 1..=seq {
            drop(watermark.issue(seq, clock.mono()));
        }
        started.parks[index].park(ParkedSession::new(
            "session-a".to_owned(),
            Some("wss://gateway-us-east1-b.discord.gg".to_owned()),
            seq,
            watermark,
            clock.wall(),
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_longer_than_the_lease_still_saves_the_session() {
        let (clock, store, persister) = setup();
        let range = ShardRange::full(1).unwrap();
        let started = start_shards(&persister, range).await;
        park(&started, 0, 7, &clock);
        let parked_at = clock.wall();
        // The handlers drain for longer than a lease lasts.
        pass(&clock, TTL * 2).await;
        persister.finish(started, true).await;
        let sessions = SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()));
        let record = sessions
            .load(0)
            .await
            .unwrap()
            .expect("the session was saved");
        assert_eq!(record.watermark_seq, 7);
        assert_eq!(record.saved_at, parked_at, "its age counts from the park");
        assert!(
            sessions.acquire(0, "next", TTL).await.unwrap().is_some(),
            "the lease was released"
        );
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn a_snapshot_whose_session_could_not_be_saved_is_deleted() {
        use rda_store::session::SnapshotStore;

        let cache = Arc::new(rda_cache::Cache::new());
        let (clock, memory, leases, persister) = flaky_with(Some(cache));
        let started = start_shards(&persister, ShardRange::full(1).unwrap()).await;
        park(&started, 0, 3, &clock);
        // The snapshot is written, then the fenced save of the record fails.
        leases.current.store(UNAVAILABLE, Ordering::SeqCst);
        let before = clock.wall().as_unix_millis() as u64;
        persister.finish(started, true).await;
        let after = clock.wall().as_unix_millis() as u64;
        let snapshots = SnapshotStore::new(memory.clone());
        for id in before..=after + 10 {
            assert_eq!(
                snapshots.get(0, id).await.unwrap(),
                None,
                "snapshot {id} was left behind"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expired_entries_are_purged_at_startup() {
        use rda_store::kv::{Expect, Kv};

        let (clock, memory, _, persister) = flaky_with(None);
        memory
            .put(
                "rda:snapshot:0:1",
                vec![1],
                Some(Duration::from_secs(1)),
                Expect::Any,
            )
            .await
            .unwrap();
        clock.advance(Duration::from_secs(2)).await;
        let started = start_shards(&persister, ShardRange::full(1).unwrap()).await;
        assert_eq!(memory.purge_expired().await.unwrap(), 0, "already purged");
        persister.finish(started, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn each_generation_keeps_its_own_sessions() {
        let (clock, store, persister) = setup();
        let range = ShardRange::full(2).unwrap();
        let generation_zero = SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()));
        let generation_one = generation_zero.clone().generation(1);
        // The serving and the prepared generation run side by side: shard 0
        // of each has a lease of its own.
        let serving = start_shards(&persister, ShardRange::full(1).unwrap()).await;
        let prepared = start_in(&persister, range, 1, false).await;
        assert_eq!((serving.generation(), prepared.generation()), (0, 1));
        park(&prepared, 0, 4, &clock);
        persister.finish(serving, false).await;
        persister.finish(prepared, true).await;
        assert!(generation_zero.load(0).await.unwrap().is_none());
        assert_eq!(
            generation_one
                .load(0)
                .await
                .unwrap()
                .expect("saved in generation 1")
                .watermark_seq,
            4
        );
        // A process started after the cut-over resumes generation 1.
        let resumed = start_in(&persister, range, 1, true).await;
        assert!(resumed.resume[0].is_some(), "the saved session is resumed");
        assert!(resumed.resume[1].is_none());
        persister.finish(resumed, false).await;
        // The shards of a generation being prepared start anew: a session
        // saved for them is removed.
        let before = start_in(&persister, range, 1, false).await;
        park(&before, 1, 2, &clock);
        persister.finish(before, true).await;
        assert!(generation_one.load(1).await.unwrap().is_some());
        let prepared = start_in(&persister, range, 1, false).await;
        assert!(prepared.resume.iter().all(Option::is_none));
        assert!(generation_one.load(1).await.unwrap().is_none(), "removed");
        persister.finish(prepared, false).await;
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn a_snapshot_lives_as_long_as_its_session_may_be_resumed() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        let process = || {
            Arc::new(Persister::new(
                &store,
                Persistence::new()
                    .lease_ttl(TTL)
                    .max_session_age(Duration::from_secs(30 * 60)),
                Arc::new(clock.clone()),
                "test-owner".to_owned(),
                Token::new("a.b").unwrap(),
                Intents::GUILDS,
                Some(Arc::new(rda_cache::Cache::new())),
            ))
        };
        let range = ShardRange::full(1).unwrap();
        let old = process();
        let started = start_shards(&old, range).await;
        park(&started, 0, 3, &clock);
        old.finish(started, true).await;
        // Longer than a snapshot is kept by default.
        clock.advance(Duration::from_secs(15 * 60)).await;
        let new = process();
        let started = start_shards(&new, range).await;
        assert!(started.resume[0].is_some(), "the session is resumed");
        new.finish(started, false).await;
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn a_snapshot_is_kept_for_the_time_that_was_set() {
        use rda_store::session::SnapshotStore;

        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        let persister = Arc::new(Persister::new(
            &store,
            Persistence::new()
                .lease_ttl(TTL)
                .max_snapshot_age(minutes(20)),
            Arc::new(clock.clone()),
            "test-owner".to_owned(),
            Token::new("a.b").unwrap(),
            Intents::GUILDS,
            Some(Arc::new(rda_cache::Cache::new())),
        ));
        let started = start_shards(&persister, ShardRange::full(1).unwrap()).await;
        park(&started, 0, 3, &clock);
        persister.finish(started, true).await;
        let sessions = SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()));
        let record = sessions.load(0).await.unwrap().unwrap();
        let id = record.snapshot.unwrap();
        let snapshots = SnapshotStore::new(Arc::clone(store.kv()));
        clock.advance(minutes(19)).await;
        assert!(snapshots.get(0, id).await.unwrap().is_some());
        clock.advance(minutes(2)).await;
        assert_eq!(snapshots.get(0, id).await.unwrap(), None);
    }
}
