//! The request that saves a job.

use std::fmt::Write as _;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_model::id::GuildId;
use rda_store::queue::{Enqueued, JobPriority, NewJob};
use tracing::Instrument as _;

use super::{JobHandler, MAX_PAYLOAD, Schedule, counters, envelope, queues, span};
use crate::error::{Error, Result};

/// The longest unique key that is saved as it is, in bytes.
pub(super) const MAX_UNIQUE_KEY: usize = 512;

/// The key of a job that is unique by its payload, given as JSON.
pub(super) fn args_key(payload: &[u8]) -> String {
    String::from_utf8_lossy(payload).into_owned()
}

/// The key that makes a job of the type `name` unique by `key` in the
/// store, where the jobs of every type share the keys.
///
/// A name may contain `:` too, so such a name is saved with its length:
/// the job `a` with the key `b:c` and the job `a:b` with the key `c` must
/// not look the same. (`#` is not valid in a name, so the two forms cannot
/// meet.) A long key is saved as its hash, as a store may index only short
/// ones: Postgres refuses keys of more than about 2.7 kB.
pub(super) fn unique_key(name: &str, key: &str) -> String {
    let prefix = if name.contains(':') {
        format!("{}#{name}", name.len())
    } else {
        name.to_owned()
    };
    if key.len() <= MAX_UNIQUE_KEY {
        return format!("{prefix}:{key}");
    }
    let mut out = format!("{prefix}:sha256=");
    for byte in rda_http::__private::sha256(key.as_bytes()) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// When a [`Schedule`]d job becomes due.
pub(super) enum When {
    Now,
    After(Duration),
    At(Wall),
}

impl<J: JobHandler> Schedule<'_, J> {
    /// Runs the job `delay` from now (by the store's clock).
    ///
    /// The run time is the store's current time plus `delay`, so a host
    /// whose wall clock is off does not move it. The store's time is
    /// estimated from the local clock and the difference to the store's
    /// clock last measured by this process (by its workers, or with a
    /// read of the store's clock when awaiting the schedule finds no
    /// measurement of the last ten minutes); the estimate is off by at
    /// most half a round trip to the store.
    /// `transactional` (feature `postgres`) does not measure and uses
    /// the last measurement, or the local clock when there is none.
    pub fn after(mut self, delay: Duration) -> Self {
        self.at = When::After(delay);
        self
    }

    /// Runs the job at `at` (at once if it has passed).
    pub fn at(mut self, at: impl Into<Wall>) -> Self {
        self.at = When::At(at.into());
        self
    }

    /// Enqueues the job only if no job of the same type with `key` is
    /// waiting or running; otherwise the existing job's ID is returned
    /// and this payload is dropped. The key is freed when that job
    /// completes, moves to the dead jobs or is cancelled. A job type with
    /// [`JobOptions::unique_args`] (`#[job(unique = args)]`) uses the
    /// payload's JSON as the key when none is given.
    ///
    /// The key is still taken while the job runs. A job that enqueues its
    /// own next run therefore needs another key for it, such as one with the
    /// time of the run in it; with the same key it gets itself back as
    /// [`Enqueued::Existing`] and the next run never comes.
    ///
    /// Every queue keeps its own keys. After the job type got another
    /// [`queue`](super::JobOptions::queue), or a bot with
    /// [shard-affine](super::Jobs::shard_affine) jobs another number of shards, a
    /// job from before is not found.
    ///
    /// When the new job is the one to keep, use [`replace`](Self::replace).
    ///
    /// [`JobOptions::unique_args`]: super::JobOptions::unique_args
    pub fn unique(mut self, key: impl Into<String>) -> Self {
        self.unique = Some(key.into());
        self.replace = false;
        self
    }

    /// Enqueues the job in place of the job of the same type that holds
    /// `key`, if there is one: the last one wins, where with
    /// [`unique`](Self::unique) the first one does. The new job holds the
    /// key then. Use it for a job whose time or payload changes, such as a
    /// reminder that is moved, or a summary that is sent once a channel has
    /// been quiet for a while.
    ///
    /// The result is [`Enqueued::Replaced`], or [`Enqueued::Created`] when
    /// there was no job with the key, so a bot can tell a reminder that was
    /// moved from a new one. All queues of the jobs are looked through, as
    /// the job type may have had another one before.
    ///
    /// # A job that is running
    ///
    /// When the replaced job is running in this process, that run goes on to
    /// its end, but is not retried when it fails and can no longer save a
    /// [checkpoint](super::JobCtx::checkpoint). The new job may run beside it. So a
    /// job can enqueue its own next run this way. A run in another process
    /// is stopped, as by [`Jobs::cancel`].
    ///
    /// [`Jobs::cancel_unique`] removes the job of a key without a new one.
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn demo(ctx: rda::interaction::ctx::Ctx, jobs: rda::jobs::Jobs) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// #[derive(serde::Serialize, serde::Deserialize)]
    /// struct Reminder { channel: ChannelId, text: String }
    ///
    /// #[job]
    /// async fn remind(ctx: JobCtx, Job(job): Job<Reminder>) -> Result {
    ///     job.channel.send(&ctx, job.text).await?;
    ///     Ok(())
    /// }
    ///
    /// // Asking again moves the reminder of this user.
    /// let channel = ctx.channel_id();
    /// jobs.enqueue(remind, Reminder { channel, text: "Tea!".into() })
    ///     .after(mins(5))
    ///     .replace(ctx.user_id().to_string())
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`Jobs::cancel`]: super::Jobs::cancel
    /// [`Jobs::cancel_unique`]: super::Jobs::cancel_unique
    pub fn replace(mut self, key: impl Into<String>) -> Self {
        self.unique = Some(key.into());
        self.replace = true;
        self
    }

    /// Gives this job `priority` instead of the job type's
    /// [`JobOptions::priority`].
    ///
    /// [`JobOptions::priority`]: super::JobOptions::priority
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Runs the job on the process that runs `shard`, when the jobs are
    /// [shard-affine](super::Jobs::shard_affine); otherwise this does nothing.
    pub fn shard(mut self, shard: u32) -> Self {
        self.shard = Some(shard);
        self
    }

    /// Marks the job as work for `guild`: it is in the guild's
    /// [partition](Self::partition) (unless another one is set), and it
    /// runs on the process that runs the shard of `guild` when the jobs
    /// are [shard-affine](super::Jobs::shard_affine) and the client has started
    /// (it knows the number of shards then).
    pub fn guild(mut self, guild: GuildId) -> Self {
        self.guild = Some(guild);
        self
    }

    /// Puts the job in the partition `partition`, for fairness: when a
    /// worker falls behind and catches up (see
    /// [catch-up](crate::jobs#catch-up-and-fairness)), it takes due jobs
    /// from the partitions in turn, so one partition with a large backlog
    /// cannot hold back the jobs of the others. Within a partition, jobs
    /// keep their order: priority, then run time.
    ///
    /// A partition is usually a guild (what [`guild`](Self::guild) sets),
    /// but any 64-bit key works, such as a user or channel ID for work
    /// outside guilds. Jobs without one share a single partition. The
    /// partition is saved with the job, so it applies whichever process
    /// runs it; it does not route the job to a process or queue.
    pub fn partition(mut self, partition: u64) -> Self {
        self.partition = Some(partition);
        self
    }

    /// The store queue and the saved form of the job, which keeps `trace`,
    /// the context of its enqueue span, for its runs to link to.
    fn prepare(self, trace: TraceContext) -> Result<(String, NewJob)> {
        let jobs = self.jobs;
        let Some(handler) = jobs.handler(J::NAME) else {
            return Err(Error::internal(format!(
                "job `{}` is not registered; add it with `Jobs::register`",
                J::NAME
            )));
        };
        let options = handler.options();
        let payload = rda_model::json::to_vec(&self.payload)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::internal(format!(
                "the payload of job `{}` is {} bytes, more than the {MAX_PAYLOAD} allowed; \
                 save large data elsewhere and enqueue a reference to it",
                J::NAME,
                payload.len()
            )));
        }
        let priority = self.priority.unwrap_or(options.priority);
        let unique = self
            .unique
            .or_else(|| options.unique_args.then(|| args_key(&payload)));
        // The runs link their traces back to the enqueue span.
        let partition = self.partition.or(self.guild.map(GuildId::get));
        let mut job = NewJob::new(envelope::encode(J::NAME, J::VERSION, partition, &payload))
            .priority(priority)
            .trace(Some(trace));
        match self.at {
            When::Now => {}
            // The store compares run times with its own clock.
            When::After(delay) => job = job.run_at(jobs.store_now().saturating_add(delay)),
            When::At(at) => job = job.run_at(at),
        }
        if let Some(key) = unique {
            job = job.unique(unique_key(J::NAME, &key));
        }
        let shard = match (self.shard, self.guild) {
            _ if !jobs.is_shard_affine() => None,
            (Some(shard), _) => Some(shard),
            (None, Some(guild)) => jobs.shard_of(guild),
            (None, None) => None,
        };
        Ok((queues::store_queue(options.queue, shard), job))
    }

    async fn save(self) -> Result<Enqueued> {
        let (span, trace) = span::enqueue_span(J::NAME, self.jobs.store().backend());
        let enqueued = trace
            .scope(self.save_in(&span, trace))
            .instrument(span.clone())
            .await;
        span::record_enqueued(&span, &enqueued);
        enqueued
    }

    /// Saves the job, with `trace` (the context of the enqueue `span`).
    async fn save_in(self, span: &tracing::Span, trace: TraceContext) -> Result<Enqueued> {
        let jobs = self.jobs;
        if matches!(self.at, When::After(_)) {
            jobs.shared.store_time.refresh(&jobs.shared.store).await;
        }
        let replace = self.replace;
        let (queue, job) = self.prepare(trace)?;
        span::record_queue(span, &queue);
        let enqueued = if replace {
            jobs.replace_in(&queue, job).await?
        } else {
            jobs.shared.store.queues().enqueue(&queue, job).await?
        };
        if enqueued.is_new() {
            counters::bump(&jobs.shared.counters.enqueued, 1);
            if let Some(sink) = jobs.shared.metrics.get() {
                sink.increment(rda_base::metrics::JOBS_ENQUEUED_TOTAL, &[J::NAME]);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        jobs.shared.wake(&queue).notify_one();
        Ok(enqueued)
    }
}

#[cfg(feature = "postgres")]
impl<J: JobHandler> Schedule<'_, J> {
    /// Prepares the job to be added inside a transaction of your own on
    /// the Postgres database of `postgres`, instead of saving it now: the
    /// job then exists exactly when your transaction's other writes do.
    /// It becomes visible to the workers (and wakes them) when the
    /// transaction commits, and is never added when it rolls back. Use
    /// this when a job must not run for data that was never saved, or go
    /// missing for data that was.
    ///
    /// `postgres` must be the store the [`Jobs`] use (the one given to
    /// [`Store::from_postgres`](crate::store::Store::from_postgres)). The
    /// job's type, payload, unique key, priority, run time and queue are
    /// resolved now, as when the schedule is awaited; a job without a run
    /// time is due when the transaction starts. Run the result in the
    /// transaction with `execute` (feature `tokio-postgres-07`) or with any
    /// other client through its statement and parameters; see
    /// [`TransactionalJob`](rda_postgres::TransactionalJob). The
    /// [counters](super::Jobs::counters) of this process do not count it.
    ///
    /// # Errors
    ///
    /// The errors of awaiting the schedule that come before the store: the
    /// job type is not registered, or the payload cannot be serialized or
    /// is too large. Also when the schedule is to
    /// [`replace`](Self::replace) a job, which this cannot do.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # #[derive(serde::Serialize, serde::Deserialize)]
    /// # struct Receipt { order: u64 }
    /// # struct SendReceipt;
    /// # impl rda::jobs::JobHandler for SendReceipt {
    /// #     type Payload = Receipt;
    /// #     const NAME: &'static str = "send_receipt";
    /// #     fn run(&self, _: rda::jobs::JobCtx, _: Receipt) -> rda::__private::BoxFuture<'static, rda::Result> {
    /// #         Box::pin(async { Ok(()) })
    /// #     }
    /// # }
    /// # async fn demo(
    /// #     jobs: rda::jobs::Jobs,
    /// #     postgres: rda::postgres::PostgresStore,
    /// #     client: &mut tokio_postgres::Client,
    /// # ) -> rda::Result {
    /// let transaction = client.transaction().await?;
    /// transaction.execute("INSERT INTO orders (id) VALUES (42)", &[]).await?;
    /// let job = jobs
    ///     .enqueue_as::<SendReceipt>(Receipt { order: 42 })
    ///     .unique("order:42")
    ///     .transactional(&postgres)?;
    /// let row = transaction
    ///     .query_one(
    ///         job.statement(),
    ///         &[&job.queue(), &job.payload(), &job.run_at_millis(), &job.unique_key(), &job.priority_level()],
    ///     )
    ///     .await?;
    /// let enqueued = job.outcome(row.get(0), row.get(1))?;
    /// transaction.commit().await?;
    /// # let _ = enqueued;
    /// # Ok(()) }
    /// ```
    ///
    /// [`Jobs`]: super::Jobs
    pub fn transactional(
        self,
        postgres: &rda_postgres::PostgresStore,
    ) -> Result<rda_postgres::TransactionalJob> {
        if self.replace {
            return Err(Error::internal(
                "a job added in a transaction cannot replace another one; use `unique`, or \
                 enqueue it after the commit",
            ));
        }
        // A short span: the job is saved later, by the caller's
        // transaction, so it has no outcome.
        let (span, trace) = span::enqueue_span(J::NAME, self.jobs.store().backend());
        let (queue, job) = span.in_scope(|| self.prepare(trace))?;
        span::record_queue(&span, &queue);
        Ok(postgres.transactional(&queue, job))
    }
}

impl<'a, J: JobHandler> IntoFuture for Schedule<'a, J> {
    type Output = Result<Enqueued>;
    type IntoFuture = BoxFuture<'a, Result<Enqueued>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.save())
    }
}

/// Whether `name` is a valid [`JobHandler::NAME`].
pub(super) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}
