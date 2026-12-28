//! Shard generations: which shard count a bot's processes run, and the
//! hand-over to a new one.
//!
//! When Discord requires more shards (close code 4011, sharding required),
//! a bot whose shards are split across processes moves to a new *shard
//! generation*: a new set of shards with a larger count, started next to
//! the running one and taking over once all of it is connected. The
//! processes agree on the generations through one record,
//! [`GenerationRecord`], kept in the bot's shared store by
//! [`GenerationStore`]. Every change is a compare-and-set, so the record
//! itself is the coordinator and no process needs to be elected leader:
//!
//! 1. A process that needs more shards [`request`](GenerationStore::request)s
//!    the next generation. Of several processes asking at once, one write
//!    wins and the others get the winner's record.
//! 2. Every process starts its part of the new generation. Once all of its
//!    new shards are connected, it reports them
//!    [ready](GenerationStore::mark_ready).
//! 3. The report that makes the whole new generation ready also cuts over:
//!    the new generation becomes the current one.
//! 4. A preparation that does not finish by its deadline (a process
//!    crashed, the store was unreachable) is
//!    [aborted](GenerationStore::abort_expired), and may be asked for again.
//!
//! `rda-gateway` builds the process side on top of this.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;

use crate::engine::{Reader, Writer};
use crate::kv::{Expect, Kv};
use crate::{StoreError, StoreErrorKind};

/// The format version of an encoded [`GenerationRecord`].
const RECORD_VERSION: u32 = 1;

/// How often a change retries after losing a compare-and-set to another
/// process before it reports the conflict.
const ATTEMPTS: usize = 16;

/// The shard generation a bot runs, and the next one while it is being
/// prepared.
///
/// Read it with [`GenerationStore::load`]; it changes only through the
/// other methods of [`GenerationStore`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GenerationRecord {
    /// The current shard generation: 0 until the bot first resharded, then
    /// one more with every cut-over.
    pub generation: u64,
    /// The shard count of the current generation.
    pub total: u32,
    /// The generation being prepared, if a reshard is under way.
    pub next: Option<NextGeneration>,
}

impl GenerationRecord {
    /// Generation `generation` with `total` shards and nothing prepared:
    /// what an absent record reads as (generation 0 with the bot's
    /// configured shard count).
    pub fn new(generation: u64, total: u32) -> Self {
        Self {
            generation,
            total,
            next: None,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut writer = Writer::default()
            .u32(RECORD_VERSION)
            .u64(self.generation)
            .u32(self.total);
        match &self.next {
            None => writer = writer.u32(0),
            Some(next) => {
                writer = writer
                    .u32(1)
                    .u64(next.generation)
                    .u32(next.total)
                    .wall(next.requested_at)
                    .wall(next.deadline)
                    .u32(u32::try_from(next.ready.len()).unwrap_or(u32::MAX));
                for &(start, end) in &next.ready {
                    writer = writer.u32(start).u32(end);
                }
            }
        }
        writer.0
    }

    fn decode(raw: &[u8]) -> Result<Self, StoreError> {
        let mut reader = Reader::new(raw);
        let version = reader.u32()?;
        if version != RECORD_VERSION {
            return Err(StoreError::corrupt(format!(
                "the shard generation record has format version {version}, this version of RDA \
                 reads {RECORD_VERSION}"
            )));
        }
        let generation = reader.u64()?;
        let total = reader.u32()?;
        let next = match reader.u32()? {
            0 => None,
            _ => {
                let next_generation = reader.u64()?;
                let next_total = reader.u32()?;
                let requested_at = reader.wall()?;
                let deadline = reader.wall()?;
                let count = reader.u32()?;
                let mut ready = Vec::new();
                for _ in 0..count {
                    ready.push((reader.u32()?, reader.u32()?));
                }
                Some(NextGeneration {
                    generation: next_generation,
                    total: next_total,
                    requested_at,
                    deadline,
                    ready,
                })
            }
        };
        Ok(Self {
            generation,
            total,
            next,
        })
    }
}

/// A shard generation being prepared: its shards are connecting next to the
/// current generation's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NextGeneration {
    /// Its number: one more than the current generation.
    pub generation: u64,
    /// Its shard count.
    pub total: u32,
    /// When it was requested (store time).
    pub requested_at: Wall,
    /// When it is given up unless it is ready (store time).
    pub deadline: Wall,
    /// The shards reported ready, as sorted, merged, non-overlapping
    /// ranges `start..end`.
    pub ready: Vec<(u32, u32)>,
}

impl NextGeneration {
    /// Whether every shard of the generation was reported ready.
    pub fn is_ready(&self) -> bool {
        matches!(self.ready.as_slice(), [(0, end)] if *end >= self.total)
    }

    /// How many shards were reported ready.
    pub fn ready_shards(&self) -> u32 {
        self.ready
            .iter()
            .map(|&(start, end)| end.saturating_sub(start))
            .sum()
    }
}

/// The result of a change to the generation record: the record as it is
/// now, and whether this call changed it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Change {
    /// The record after the call.
    pub record: GenerationRecord,
    /// Whether this call wrote it. `false` when the change no longer
    /// applied (another process got there first, or the record is in
    /// another state); `record` then shows why.
    pub changed: bool,
}

/// The shard generation record of a bot, in a [`Kv`] shared by all of its
/// processes; see the [module docs](self).
///
/// # Examples
///
/// ```
/// # async fn run(store: rda_store::Memory) -> Result<(), rda_store::StoreError> {
/// use std::sync::Arc;
/// use std::time::Duration;
/// use rda_store::generation::GenerationStore;
///
/// let generations = GenerationStore::new(Arc::new(store));
/// let current = generations.load(16).await?;
/// assert_eq!((current.generation, current.total), (0, 16));
///
/// // Discord asked for more shards: prepare generation 1 with 32.
/// let asked = generations.request(&current, 32, Duration::from_secs(300)).await?;
/// assert!(asked.changed);
/// // Two processes run 16 new shards each and report them.
/// generations.mark_ready(1, 0, 16).await?;
/// let done = generations.mark_ready(1, 16, 32).await?;
/// assert_eq!((done.record.generation, done.record.total), (1, 32));
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct GenerationStore {
    kv: Arc<dyn Kv>,
}

impl std::fmt::Debug for GenerationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerationStore").finish_non_exhaustive()
    }
}

impl GenerationStore {
    /// The key of the record.
    pub const KEY: &'static str = "rda:shard-generation";

    /// The record in `kv`.
    pub fn new(kv: Arc<dyn Kv>) -> Self {
        Self { kv }
    }

    /// The current record; generation 0 with `initial_total` shards when
    /// none was written yet (nothing is written then).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, or with
    /// [`Corrupt`](StoreErrorKind::Corrupt) when the record cannot be read
    /// (damaged, or written by a newer version of RDA).
    pub async fn load(&self, initial_total: u32) -> Result<GenerationRecord, StoreError> {
        Ok(self.read(initial_total).await?.0)
    }

    /// Asks for the next generation with `total` shards, to be ready within
    /// `lead` (store time).
    ///
    /// `seen` is the record the caller acts on. The request is written only
    /// if the record still shows that generation and nothing is prepared;
    /// otherwise the current record comes back unchanged, and the caller
    /// joins the generation it shows. Asking twice is harmless.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, the record is corrupt, or
    /// other processes kept changing the record (a
    /// [`Conflict`](StoreErrorKind::Conflict) after several attempts).
    pub async fn request(
        &self,
        seen: &GenerationRecord,
        total: u32,
        lead: Duration,
    ) -> Result<Change, StoreError> {
        let now = self.kv.now().await?;
        self.change(seen.total, |record| {
            if record.generation != seen.generation || record.next.is_some() || total == 0 {
                return None;
            }
            let mut next = record.clone();
            next.next = Some(NextGeneration {
                generation: record.generation.saturating_add(1),
                total,
                requested_at: now,
                deadline: now.saturating_add(lead),
                ready: Vec::new(),
            });
            Some(next)
        })
        .await
    }

    /// Reports shards `start..end` of generation `generation` ready (every
    /// one of them is connected). When that makes every shard of the
    /// generation ready, the generation becomes the current one (the
    /// cut-over) in the same write.
    ///
    /// Nothing changes when `generation` is not being prepared (it was
    /// aborted, or already cut over).
    ///
    /// # Errors
    ///
    /// Like [`request`](Self::request).
    pub async fn mark_ready(
        &self,
        generation: u64,
        start: u32,
        end: u32,
    ) -> Result<Change, StoreError> {
        self.report(generation, None, start, end).await
    }

    /// Like [`mark_ready`](Self::mark_ready), for shards that connected with
    /// a shard count of `total`: nothing changes when the generation being
    /// prepared has another count.
    ///
    /// A generation that was given up and asked for again has the same
    /// number, but may have more shards. Shards that connected with the
    /// earlier count must not count for it: they would serve other guilds
    /// than their number says.
    ///
    /// # Errors
    ///
    /// Like [`request`](Self::request).
    pub async fn mark_ready_of(
        &self,
        generation: u64,
        total: u32,
        start: u32,
        end: u32,
    ) -> Result<Change, StoreError> {
        self.report(generation, Some(total), start, end).await
    }

    async fn report(
        &self,
        generation: u64,
        total: Option<u32>,
        start: u32,
        end: u32,
    ) -> Result<Change, StoreError> {
        self.change(0, |record| {
            let next = record.next.as_ref()?;
            if next.generation != generation
                || total.is_some_and(|total| total != next.total)
                || start >= end.min(next.total)
            {
                return None;
            }
            let mut ready = next.ready.clone();
            ready.push((start, end.min(next.total)));
            let ready = merge(ready);
            if ready == next.ready {
                return None;
            }
            let mut updated = next.clone();
            updated.ready = ready;
            Some(if updated.is_ready() {
                GenerationRecord::new(updated.generation, updated.total)
            } else {
                GenerationRecord {
                    next: Some(updated),
                    ..record.clone()
                }
            })
        })
        .await
    }

    /// Gives up the preparation of generation `generation` if its deadline
    /// has passed (store time). The current generation stays.
    ///
    /// # Errors
    ///
    /// Like [`request`](Self::request).
    pub async fn abort_expired(&self, generation: u64) -> Result<Change, StoreError> {
        let now = self.kv.now().await?;
        self.change(0, |record| {
            let next = record.next.as_ref()?;
            (next.generation == generation && now >= next.deadline)
                .then(|| GenerationRecord::new(record.generation, record.total))
        })
        .await
    }

    /// Gives up the preparation of generation `generation` now, whatever its
    /// deadline: for example because Discord closed one of its shards with
    /// 4011 again, so it would not be enough either. The current generation
    /// stays.
    ///
    /// # Errors
    ///
    /// Like [`request`](Self::request).
    pub async fn abort(&self, generation: u64) -> Result<Change, StoreError> {
        self.change(0, |record| {
            let next = record.next.as_ref()?;
            (next.generation == generation)
                .then(|| GenerationRecord::new(record.generation, record.total))
        })
        .await
    }

    /// The record and how to overwrite it.
    async fn read(&self, initial_total: u32) -> Result<(GenerationRecord, Expect), StoreError> {
        match self.kv.get(Self::KEY).await? {
            None => Ok((GenerationRecord::new(0, initial_total), Expect::Absent)),
            Some(entry) => Ok((
                GenerationRecord::decode(&entry.value)?,
                Expect::Version(entry.version),
            )),
        }
    }

    /// Applies `update` to the record with compare-and-set, retrying when
    /// another process wrote in between; `update` returns `None` when the
    /// change does not apply to the record it sees.
    async fn change(
        &self,
        initial_total: u32,
        update: impl Fn(&GenerationRecord) -> Option<GenerationRecord>,
    ) -> Result<Change, StoreError> {
        let mut last = None;
        for _ in 0..ATTEMPTS {
            let (record, expect) = self.read(initial_total).await?;
            let Some(updated) = update(&record) else {
                return Ok(Change {
                    record,
                    changed: false,
                });
            };
            match self.kv.put(Self::KEY, updated.encode(), None, expect).await {
                Ok(_) => {
                    return Ok(Change {
                        record: updated,
                        changed: true,
                    });
                }
                Err(error) if error.kind() == StoreErrorKind::Conflict => last = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| {
            StoreError::conflict("the shard generation record kept changing; try again")
        }))
    }
}

/// Sorts `ranges` and merges the ones that overlap or touch.
fn merge(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.retain(|&(start, end)| start < end);
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_when_they_touch_or_overlap() {
        assert_eq!(merge(vec![(16, 32), (0, 16)]), vec![(0, 32)]);
        assert_eq!(
            merge(vec![(0, 8), (4, 6), (10, 12)]),
            vec![(0, 8), (10, 12)]
        );
        assert_eq!(merge(vec![(3, 3)]), Vec::new());
    }

    #[test]
    fn a_record_survives_encoding() {
        let record = GenerationRecord {
            generation: 2,
            total: 48,
            next: Some(NextGeneration {
                generation: 3,
                total: 64,
                requested_at: Wall::from_unix_millis(10),
                deadline: Wall::from_unix_millis(20),
                ready: vec![(0, 16), (32, 48)],
            }),
        };
        assert_eq!(GenerationRecord::decode(&record.encode()).unwrap(), record);
        let plain = GenerationRecord::new(0, 1);
        assert_eq!(GenerationRecord::decode(&plain.encode()).unwrap(), plain);
        assert!(GenerationRecord::decode(&[0, 0, 0, 9]).is_err());
    }
}
