//! Gateway sessions that outlive the process: [`SessionStore`] keeps one
//! [`SessionRecord`] per shard, [`SnapshotStore`] the cache snapshot that goes
//! with it.
//!
//! A bot that is stopped for a deploy and started again within Discord's
//! resume window can resume its gateway sessions instead of identifying: no
//! event is lost, and with a snapshot the cache is warm at once. To make that
//! safe when two processes overlap (a rolling deploy, or a development
//! instance started next to the real bot), every shard's session is guarded by
//! a lease ([`LeaseStore`]), and records are written *fenced*: a process that
//! lost the lease can no longer overwrite the record of the process that took
//! it over.
//!
//! The records here use plain values (strings, integers, bytes);
//! `rda-gateway` converts them to and from its own types.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;

use crate::engine::{Reader, Writer};
use crate::kv::{Expect, Kv};
use crate::lease::{Lease, LeaseStore};
use crate::{StoreError, StoreErrorKind};

/// The format version of an encoded [`SessionRecord`].
///
/// Version 2 changed the definition of the token fingerprint; a record of
/// an older version is read as no record (see [`SessionStore::load`]).
const RECORD_VERSION: u32 = 2;

/// The format version of a snapshot manifest.
const MANIFEST_VERSION: u32 = 1;

/// The largest piece a snapshot is split into, so that no single value in
/// the store grows unbounded.
pub const SNAPSHOT_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// What a shard needs to resume its gateway session in a new process.
///
/// Written by the process that held the session, when it shut down
/// gracefully, and read by the next process at startup. Fields are plain
/// values; `rda-gateway`'s `persist` module fills and checks them.
///
/// Create one with [`new`](Self::new) and set the fields.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionRecord {
    /// The gateway session ID from `READY`.
    pub session_id: Box<str>,
    /// How many sessions the shard started in the process that wrote the
    /// record (its session epoch); event positions in the cache snapshot
    /// are counted in this epoch.
    pub session_epoch: u64,
    /// The watermark: every event up to this sequence number was fully
    /// processed. A resume asks Discord to replay everything after it.
    pub watermark_seq: u64,
    /// The last sequence number the shard received; never below
    /// [`watermark_seq`](Self::watermark_seq). Events after the watermark
    /// and up to this one were received but not finished; a resume from the
    /// watermark replays them. `rda-gateway` refuses to resume a record
    /// whose watermark is past it.
    pub received_seq: u64,
    /// The session's resume URL from `READY`; empty when unknown (resume
    /// then goes to the regular gateway URL).
    pub resume_url: Box<str>,
    /// The shard number.
    pub shard: u32,
    /// The total shard count the session was opened with.
    pub total: u32,
    /// The gateway intents the session was opened with, as bits.
    pub intents_bits: u64,
    /// A fingerprint of the bot token, so a session is never resumed with a
    /// different token: `rda-gateway` stores a keyed SHA-256 digest
    /// (HMAC-SHA-256) of it. Never the token itself.
    pub token_hash: [u8; 32],
    /// The [`SnapshotStore`] ID of the cache snapshot written with this
    /// record, if any.
    pub snapshot: Option<u64>,
    /// When the session's connection closed (wall time of the writer). The
    /// session's age, which decides whether it is still resumed, counts from
    /// here; it is earlier than the write when the writer first waited for
    /// its event handlers to finish.
    pub saved_at: Wall,
    /// The fence of the lease the record was written under; set by
    /// [`SessionStore::save`].
    pub fence: u64,
}

impl SessionRecord {
    /// A record for session `session_id` of shard `shard` of `total`, with
    /// every other field zero or empty.
    pub fn new(session_id: impl Into<Box<str>>, shard: u32, total: u32) -> Self {
        Self {
            session_id: session_id.into(),
            session_epoch: 0,
            watermark_seq: 0,
            received_seq: 0,
            resume_url: "".into(),
            shard,
            total,
            intents_bits: 0,
            token_hash: [0; 32],
            snapshot: None,
            saved_at: Wall::from_unix_millis(0),
            fence: 0,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let snapshot = self.snapshot.map(u64::to_be_bytes);
        Writer::default()
            .u32(RECORD_VERSION)
            .bytes(self.session_id.as_bytes())
            .u64(self.session_epoch)
            .u64(self.watermark_seq)
            .u64(self.received_seq)
            .bytes(self.resume_url.as_bytes())
            .u32(self.shard)
            .u32(self.total)
            .u64(self.intents_bits)
            .bytes(&self.token_hash)
            .opt(snapshot.as_ref().map(<[u8; 8]>::as_slice))
            .wall(self.saved_at)
            .u64(self.fence)
            .0
    }

    /// Decodes a record; `None` for a record of an older format version,
    /// which this version of RDA no longer uses.
    fn decode(raw: &[u8]) -> Result<Option<Self>, StoreError> {
        let mut reader = Reader::new(raw);
        let version = reader.u32()?;
        if version < RECORD_VERSION {
            return Ok(None);
        }
        if version != RECORD_VERSION {
            return Err(StoreError::corrupt(format!(
                "the session record has format version {version}, this version of RDA reads \
                 {RECORD_VERSION}"
            )));
        }
        let session_id = reader.text()?;
        let session_epoch = reader.u64()?;
        let watermark_seq = reader.u64()?;
        let received_seq = reader.u64()?;
        let resume_url = reader.text()?;
        let shard = reader.u32()?;
        let total = reader.u32()?;
        let intents_bits = reader.u64()?;
        let token_hash = <[u8; 32]>::try_from(reader.bytes()?)
            .map_err(|_| StoreError::corrupt("the token fingerprint of a session is malformed"))?;
        let snapshot = match reader.opt()? {
            None => None,
            Some(raw) => Some(u64::from_be_bytes(<[u8; 8]>::try_from(raw).map_err(
                |_| StoreError::corrupt("the snapshot ID of a session is malformed"),
            )?)),
        };
        Ok(Some(Self {
            session_id,
            session_epoch,
            watermark_seq,
            received_seq,
            resume_url,
            shard,
            total,
            intents_bits,
            token_hash,
            snapshot,
            saved_at: reader.wall()?,
            fence: reader.u64()?,
        }))
    }
}

/// The session records of a bot's shards, one per shard number, each guarded
/// by a lease.
///
/// # Leases and fencing
///
/// A process [`acquire`](Self::acquire)s a shard's lease before it reads the
/// record or connects the shard, renews it while the shard runs, and
/// [`save`](Self::save)s the record only while it still holds the lease. A
/// save checks that the lease is live and that no record with a higher fence
/// exists, and then writes with compare-and-set, so a process that lost its
/// lease (it stalled, and another process took over) can never overwrite the
/// newer owner's record. Discord itself is the last fence: a second resume
/// of one session ends the first connection.
///
/// # Examples
///
/// ```
/// # async fn run(store: rda_store::Memory) -> Result<(), rda_store::StoreError> {
/// use std::sync::Arc;
/// use std::time::Duration;
/// use rda_store::session::{SessionRecord, SessionStore};
///
/// let store = Arc::new(store);
/// let sessions = SessionStore::new(store.clone(), store);
/// let ttl = Duration::from_secs(15);
/// let lease = sessions.acquire(0, "host-1:4242", ttl).await?.expect("free");
/// let mut record = SessionRecord::new("abc", 0, 1);
/// record.watermark_seq = 42;
/// sessions.save(&mut record, &lease, Duration::from_secs(600)).await?;
/// assert_eq!(sessions.load(0).await?.unwrap().watermark_seq, 42);
/// sessions.release(&lease).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct SessionStore {
    kv: Arc<dyn Kv>,
    leases: Arc<dyn LeaseStore>,
    /// The shard generation whose sessions this store reads and writes.
    generation: u64,
}

impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Session records in `kv`, guarded by leases in `leases`. Both are
    /// usually the same backend. The store reads and writes the sessions
    /// of shard generation 0; see [`generation`](Self::generation).
    pub fn new(kv: Arc<dyn Kv>, leases: Arc<dyn LeaseStore>) -> Self {
        Self {
            kv,
            leases,
            generation: 0,
        }
    }

    /// The same store for the sessions of shard generation `generation`.
    ///
    /// When a bot reshards, its new shards (a new *shard generation*, with
    /// another shard count) run next to the old ones for a while, and shard
    /// 0 of the new generation is a different session than shard 0 of the
    /// old one. Each generation therefore has records and leases of its
    /// own: a lease of one generation never blocks a shard of another, and
    /// a record of one is never resumed by another.
    ///
    /// Generation 0, the generation of a bot that never resharded, uses the
    /// keys [`new`](Self::new) uses (`rda:session:{shard}` and
    /// [`lease_key`](Self::lease_key)); generation `g > 0` uses
    /// `rda:session:g{g}:{shard}` and `rda:session-lease:g{g}:{shard}`.
    /// Cache snapshots ([`SnapshotStore`]) need no scoping: a record names
    /// its snapshot by ID.
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn run(store: rda_store::Memory) -> Result<(), rda_store::StoreError> {
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use rda_store::session::SessionStore;
    ///
    /// let store = Arc::new(store);
    /// let old = SessionStore::new(store.clone(), store);
    /// let new = old.clone().generation(1);
    /// let ttl = Duration::from_secs(15);
    /// assert!(old.acquire(0, "old-process", ttl).await?.is_some());
    /// // Shard 0 of the next generation has a lease of its own.
    /// assert!(new.acquire(0, "new-process", ttl).await?.is_some());
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn generation(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    /// The shard generation this store reads and writes.
    pub fn shard_generation(&self) -> u64 {
        self.generation
    }

    fn record_key(&self, shard: u32) -> String {
        match self.generation {
            0 => format!("rda:session:{shard}"),
            generation => format!("rda:session:g{generation}:{shard}"),
        }
    }

    /// The lease key of shard `shard` in shard generation 0. Use
    /// [`shard_lease_key`](Self::shard_lease_key) for the generation of a
    /// store.
    pub fn lease_key(shard: u32) -> String {
        format!("rda:session-lease:{shard}")
    }

    /// The lease key of shard `shard` in this store's
    /// [generation](Self::generation).
    pub fn shard_lease_key(&self, shard: u32) -> String {
        match self.generation {
            0 => Self::lease_key(shard),
            generation => format!("rda:session-lease:g{generation}:{shard}"),
        }
    }

    /// Tries to take the lease of shard `shard` for `owner` for `ttl`;
    /// `None` while another owner holds it. See [`LeaseStore::acquire`].
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    pub async fn acquire(
        &self,
        shard: u32,
        owner: &str,
        ttl: Duration,
    ) -> Result<Option<Lease>, StoreError> {
        self.leases
            .acquire(&self.shard_lease_key(shard), owner, ttl)
            .await
    }

    /// Extends `lease` by `ttl` from now.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](StoreErrorKind::Conflict) when the
    /// lease was lost: stop using the shard's session.
    pub async fn renew(&self, lease: &Lease, ttl: Duration) -> Result<Lease, StoreError> {
        self.leases.renew(lease, ttl).await
    }

    /// Gives `lease` up so the next process can take the shard at once.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    pub async fn release(&self, lease: &Lease) -> Result<(), StoreError> {
        self.leases.release(lease).await
    }

    /// The record of shard `shard`, if one was saved and has not expired.
    ///
    /// A record written by an older version of RDA in a format this version
    /// no longer reads is `None`, as if nothing was saved, and logged at
    /// INFO: the shard then identifies instead of resuming. The record is
    /// left to expire, or to be overwritten by the next [`save`](Self::save).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, or with
    /// [`Corrupt`](StoreErrorKind::Corrupt) when the stored record cannot be
    /// read (damaged, or written by a newer version of RDA); treat that
    /// like no record.
    pub async fn load(&self, shard: u32) -> Result<Option<SessionRecord>, StoreError> {
        let Some(entry) = self.kv.get(&self.record_key(shard)).await? else {
            return Ok(None);
        };
        let record = SessionRecord::decode(&entry.value)?;
        if record.is_none() {
            tracing::info!(
                shard,
                "the saved gateway session was written in an older format; not resuming it"
            );
        }
        Ok(record)
    }

    /// Checks that `lease` is still the live lease of its key and returns
    /// the version of the current record if no newer owner wrote it.
    async fn fenced(&self, shard: u32, lease: &Lease) -> Result<Expect, StoreError> {
        let live = self.leases.current(&lease.key).await?;
        if live.as_ref().is_none_or(|live| {
            live.fence != lease.fence || live.owner != lease.owner || *live.key != *lease.key
        }) || *lease.key != *self.shard_lease_key(shard)
        {
            return Err(StoreError::conflict(format!(
                "the session lease of shard {shard} (fence {}) has expired or been taken over; \
                 the session is left to its new owner",
                lease.fence
            )));
        }
        match self.kv.get(&self.record_key(shard)).await? {
            None => Ok(Expect::Absent),
            Some(entry) => {
                // An unreadable record is overwritten; only a newer fence wins.
                let fence = SessionRecord::decode(&entry.value)
                    .ok()
                    .flatten()
                    .map_or(0, |record| record.fence);
                if fence > lease.fence {
                    return Err(StoreError::conflict(format!(
                        "a newer owner (fence {fence}) wrote the session of shard {shard}"
                    )));
                }
                Ok(Expect::Version(entry.version))
            }
        }
    }

    /// Writes `record` for its shard under `lease`, setting
    /// [`fence`](SessionRecord::fence) to the lease's. The record expires
    /// after `ttl`: a session older than Discord's resume window is useless,
    /// and an expired one cannot linger on disk.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](StoreErrorKind::Conflict) when
    /// `lease` is no longer live, belongs to another shard, or a record with
    /// a newer fence exists (nothing is written), or another kind when the
    /// backend fails.
    pub async fn save(
        &self,
        record: &mut SessionRecord,
        lease: &Lease,
        ttl: Duration,
    ) -> Result<(), StoreError> {
        let expect = self.fenced(record.shard, lease).await?;
        record.fence = lease.fence;
        self.kv
            .put(
                &self.record_key(record.shard),
                record.encode(),
                Some(ttl),
                expect,
            )
            .await
            .map(drop)
    }

    /// Deletes the record of shard `shard` under `lease`, so the next start
    /// identifies. Returns whether a record was removed.
    ///
    /// # Errors
    ///
    /// Like [`save`](Self::save).
    pub async fn delete(&self, shard: u32, lease: &Lease) -> Result<bool, StoreError> {
        match self.fenced(shard, lease).await? {
            Expect::Absent => Ok(false),
            expect => self.kv.delete(&self.record_key(shard), expect).await,
        }
    }
}

/// Cache snapshots, stored as numbered chunks of at most
/// [`SNAPSHOT_CHUNK_BYTES`] plus a manifest that lists them.
///
/// A snapshot is written chunks first and manifest last, so a write that is
/// cut off midway leaves no manifest and is never read; and the session
/// record that refers to a snapshot is saved only after its manifest. Every
/// part expires after the TTL given to [`put`](Self::put): an expired
/// snapshot reads as gone at once, and a backend with native expiry (Redis)
/// drops it by itself. A backend without it ([`Memory`](crate::Memory),
/// `LocalStore` and Postgres) keeps the bytes until
/// [`Kv::purge_expired`] runs, so whoever owns such a store must call that
/// now and then; RDA's client does at every start with persisted sessions.
/// Delete a snapshot that no session record refers to with
/// [`delete`](Self::delete) rather than waiting for it to expire. The bytes
/// are opaque here: their format, version and checksum belong to the
/// cache.
#[derive(Clone)]
pub struct SnapshotStore {
    kv: Arc<dyn Kv>,
}

impl std::fmt::Debug for SnapshotStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotStore").finish_non_exhaustive()
    }
}

impl SnapshotStore {
    /// Snapshots in `kv`.
    pub fn new(kv: Arc<dyn Kv>) -> Self {
        Self { kv }
    }

    fn manifest_key(shard: u32, id: u64) -> String {
        format!("rda:snapshot:{shard}:{id}")
    }

    fn chunk_key(shard: u32, id: u64, index: u32) -> String {
        format!("rda:snapshot:{shard}:{id}:{index}")
    }

    /// Stores `bytes` as a new snapshot of shard `shard` that expires after
    /// `ttl`, and returns its ID for the session record.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails; parts already written expire
    /// on their own.
    pub async fn put(&self, shard: u32, bytes: &[u8], ttl: Duration) -> Result<u64, StoreError> {
        // IDs are the store time in milliseconds, moved on past one in use.
        let mut id = u64::try_from(self.kv.now().await?.as_unix_millis()).unwrap_or(0);
        while self.kv.get(&Self::manifest_key(shard, id)).await?.is_some() {
            id += 1;
        }
        let chunks = bytes.chunks(SNAPSHOT_CHUNK_BYTES);
        let count = u32::try_from(chunks.len()).map_err(|_| {
            StoreError::new(StoreErrorKind::Unavailable, "the snapshot is too large")
        })?;
        for (index, chunk) in (0..).zip(chunks) {
            self.kv
                .put(
                    &Self::chunk_key(shard, id, index),
                    chunk.to_vec(),
                    Some(ttl),
                    Expect::Any,
                )
                .await?;
        }
        let manifest = Writer::default()
            .u32(MANIFEST_VERSION)
            .u32(count)
            .u64(bytes.len() as u64)
            .0;
        self.kv
            .put(
                &Self::manifest_key(shard, id),
                manifest,
                Some(ttl),
                Expect::Absent,
            )
            .await?;
        Ok(id)
    }

    /// Reads snapshot `id` of shard `shard` back, or `None` when it is gone
    /// (expired, deleted, or its write never finished).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, or with
    /// [`Corrupt`](StoreErrorKind::Corrupt) when a chunk is missing, the
    /// manifest's length is more than its chunks can hold, or the length
    /// does not match the manifest.
    pub async fn get(&self, shard: u32, id: u64) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(manifest) = self.kv.get(&Self::manifest_key(shard, id)).await? else {
            return Ok(None);
        };
        let mut reader = Reader::new(&manifest.value);
        if reader.u32()? != MANIFEST_VERSION {
            return Err(StoreError::corrupt(
                "the snapshot manifest has an unknown format version",
            ));
        }
        let count = reader.u32()?;
        let len = reader.u64()?;
        // Checked before anything is reserved for it: a damaged manifest
        // must not allocate more than its chunks can hold.
        if len > u64::from(count).saturating_mul(SNAPSHOT_CHUNK_BYTES as u64) {
            return Err(StoreError::corrupt(format!(
                "the manifest of snapshot {id} of shard {shard} gives {len} bytes for {count} \
                 chunks"
            )));
        }
        let reserve =
            usize::try_from(len).map_or(SNAPSHOT_CHUNK_BYTES, |len| len.min(SNAPSHOT_CHUNK_BYTES));
        let mut bytes = Vec::with_capacity(reserve);
        for index in 0..count {
            let Some(chunk) = self.kv.get(&Self::chunk_key(shard, id, index)).await? else {
                return Err(StoreError::corrupt(format!(
                    "chunk {index} of snapshot {id} of shard {shard} is missing"
                )));
            };
            bytes.extend_from_slice(&chunk.value);
        }
        if bytes.len() as u64 != len {
            return Err(StoreError::corrupt(format!(
                "snapshot {id} of shard {shard} has {} bytes, its manifest says {len}",
                bytes.len()
            )));
        }
        Ok(Some(bytes))
    }

    /// Deletes snapshot `id` of shard `shard` (manifest first, so a partly
    /// deleted snapshot is never read). Deleting a missing one does nothing.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    pub async fn delete(&self, shard: u32, id: u64) -> Result<(), StoreError> {
        let Some(manifest) = self.kv.get(&Self::manifest_key(shard, id)).await? else {
            return Ok(());
        };
        let count = {
            let mut reader = Reader::new(&manifest.value);
            reader.u32()?;
            reader.u32()?
        };
        self.kv
            .delete(&Self::manifest_key(shard, id), Expect::Any)
            .await?;
        for index in 0..count {
            self.kv
                .delete(&Self::chunk_key(shard, id, index), Expect::Any)
                .await?;
        }
        Ok(())
    }
}
