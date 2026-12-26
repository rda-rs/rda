//! Resumable bulk jobs: work done in chunks, with the position saved as
//! a checkpoint after each, so a retry, a restart or a shutdown continues
//! where the job left off.

use std::future::Future;

use rda_model::json::{DeserializeOwned, Serialize};

use super::JobCtx;
use crate::error::Result;

/// What one chunk of a [bulk job](JobCtx::bulk) did, returned by the
/// chunk closure.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Chunk<C> {
    /// The chunk handled `done` items and the work continues at `cursor`.
    Next {
        /// Where the next chunk starts.
        cursor: C,
        /// How many items this chunk handled.
        done: u64,
    },
    /// The chunk handled the last `done` items: the work is complete.
    Finished {
        /// How many items this chunk handled.
        done: u64,
    },
}

impl<C> Chunk<C> {
    /// `done` items handled; the next chunk starts at `cursor`.
    pub fn next(cursor: C, done: u64) -> Self {
        Self::Next { cursor, done }
    }

    /// The last `done` items handled; the work is complete.
    pub fn finished(done: u64) -> Self {
        Self::Finished { done }
    }
}

/// How far a [bulk job](JobCtx::bulk) has got: saved as its checkpoint
/// after every chunk but the last, and returned when the work is complete.
///
/// The checkpoint is the JSON array `[done, total, cursor]` (`total` and
/// `cursor` may be `null`); read it with
/// [`QueuedJob::bulk_progress`](super::QueuedJob::bulk_progress).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkProgress<C> {
    /// Where the next chunk starts; `None` before the first chunk.
    pub cursor: Option<C>,
    /// How many items were handled, over all runs of the job.
    pub done: u64,
    /// How many items there are in all, when the job said so.
    pub total: Option<u64>,
}

/// How far a job has got, from its saved [`BulkProgress`] without the
/// cursor; see [`QueuedJob::progress`](super::QueuedJob::progress).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobProgress {
    /// How many items were handled.
    pub done: u64,
    /// How many items there are in all, if known.
    pub total: Option<u64>,
}

impl<C: Serialize + DeserializeOwned> BulkProgress<C> {
    /// The checkpoint form, `[done, total, cursor]`.
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let mut out = match self.total {
            Some(total) => format!("[{},{total},", self.done),
            None => format!("[{},null,", self.done),
        }
        .into_bytes();
        out.extend(rda_model::json::to_vec(&self.cursor)?);
        out.push(b']');
        Ok(out)
    }

    /// Reads the [checkpoint form](Self::encode).
    pub(crate) fn decode(saved: &[u8]) -> Result<Self> {
        let mut bytes = saved.to_vec();
        let (done, total, cursor) =
            rda_model::json::from_slice::<(u64, Option<u64>, Option<C>)>(&mut bytes)?;
        Ok(Self {
            cursor,
            done,
            total,
        })
    }
}

impl JobProgress {
    /// The counts of a [`BulkProgress`] checkpoint, whatever its cursor;
    /// `None` when `saved` is not one.
    pub(crate) fn decode(saved: &[u8]) -> Option<Self> {
        let rest = std::str::from_utf8(saved)
            .ok()?
            .trim_start()
            .strip_prefix('[')?;
        let mut fields = rest.splitn(3, ',');
        let done = fields.next()?.trim().parse().ok()?;
        let total = match fields.next()?.trim() {
            "null" => None,
            total => Some(total.parse().ok()?),
        };
        // The cursor follows; the array must be closed after it.
        fields.next()?.trim_end().strip_suffix(']')?;
        Some(Self { done, total })
    }

    /// The share of the work done, from 0.0 to 1.0, when the total is
    /// known (and not zero).
    #[allow(clippy::cast_precision_loss)]
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total.filter(|&total| total > 0)?;
        Some((self.done as f64 / total as f64).min(1.0))
    }
}

impl JobCtx {
    /// Runs a bulk job in chunks: calls `chunk` with the cursor to start at
    /// (`None` the first time) until it returns [`Chunk::Finished`],
    /// saving a [`BulkProgress`] [checkpoint](Self::checkpoint) after every
    /// [`Chunk::Next`]. A later run of the job (after a failure, a restart
    /// or a shutdown) starts again from the last saved cursor, so a chunk
    /// may run twice but finished chunks never do: make chunks idempotent
    /// (Discord's PUT endpoints for roles and bans are).
    ///
    /// When the worker is shutting down, it saves the progress and returns
    /// [`interrupted`](Self::interrupted) before the next chunk: return
    /// that error from the job (`?` does) and it continues later without
    /// using up an attempt. An error from `chunk` fails the run as usual;
    /// the retry continues from the last checkpoint.
    ///
    /// `total` is the number of items, if known, for
    /// [`QueuedJob::progress`](super::QueuedJob::progress); the one of the
    /// first run is kept when a later run passes `None`. The cursor's JSON
    /// form, with the counts, must fit in [`MAX_PAYLOAD`](super::MAX_PAYLOAD):
    /// keep a position (an ID, an index), not the data.
    ///
    /// Each chunk should be short (well under the job's
    /// [timeout](super::JobOptions::timeout)); the job's timeout covers the
    /// whole run, so give a long bulk job a long timeout.
    ///
    /// # Errors
    ///
    /// `chunk`'s error; [`interrupted`](Self::interrupted) when the worker
    /// stops; the errors of [`checkpoint`](Self::checkpoint) and
    /// [`saved`](Self::saved) (a saved checkpoint that is not a
    /// `BulkProgress<C>`).
    ///
    /// # Examples
    ///
    /// Gives a role to every member of a list, 100 at a time:
    ///
    /// ```
    /// use rda::jobs::{Chunk, Job, JobCtx};
    /// use rda::prelude::*;
    ///
    /// #[derive(serde::Serialize, serde::Deserialize)]
    /// struct GrantRole { guild: GuildId, role: RoleId, members: Vec<UserId> }
    ///
    /// #[rda::job(timeout = hours(1))]
    /// async fn grant_role(ctx: JobCtx, Job(task): Job<GrantRole>) -> Result {
    ///     let total = task.members.len() as u64;
    ///     ctx.bulk(Some(total), |cursor: Option<usize>| {
    ///         let (ctx, task) = (ctx.clone(), &task);
    ///         async move {
    ///             let start = cursor.unwrap_or(0);
    ///             let end = (start + 100).min(task.members.len());
    ///             for &member in &task.members[start..end] {
    ///                 let _ = (&ctx, member); // ... add the role ...
    ///             }
    ///             let done = (end - start) as u64;
    ///             Ok(if end == task.members.len() {
    ///                 Chunk::finished(done)
    ///             } else {
    ///                 Chunk::next(end, done)
    ///             })
    ///         }
    ///     })
    ///     .await?;
    ///     Ok(())
    /// }
    /// # let _ = grant_role;
    /// ```
    pub async fn bulk<C, F, Fut>(&self, total: Option<u64>, mut chunk: F) -> Result<BulkProgress<C>>
    where
        C: Serialize + DeserializeOwned + Clone,
        F: FnMut(Option<C>) -> Fut,
        Fut: Future<Output = Result<Chunk<C>>>,
    {
        let mut progress = match self.saved_bytes() {
            Some(saved) => {
                BulkProgress::decode(saved).map_err(|error| self.unreadable_checkpoint(error))?
            }
            None => BulkProgress {
                cursor: None,
                done: 0,
                total: None,
            },
        };
        if total.is_some() {
            progress.total = total;
        }
        loop {
            if self.is_stopping() {
                self.checkpoint_bytes(progress.encode()?).await?;
                return Err(self.interrupted());
            }
            match chunk(progress.cursor.clone()).await? {
                Chunk::Next { cursor, done } => {
                    progress.cursor = Some(cursor);
                    progress.done = progress.done.saturating_add(done);
                    self.checkpoint_bytes(progress.encode()?).await?;
                }
                Chunk::Finished { done } => {
                    progress.done = progress.done.saturating_add(done);
                    return Ok(progress);
                }
            }
        }
    }
}
