//! Background jobs: typed work that is saved in the bot's [`Store`] and
//! runs later, retried until it succeeds.
//!
//! A job is a [`JobHandler`]: a name, a serde payload type and an async
//! function. The [`job`](crate::job) attribute writes one from a function:
//!
//! ```
//! use rda::jobs::{Job, JobCtx};
//! use rda::prelude::*;
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Reminder {
//!     channel: ChannelId,
//!     text: String,
//! }
//!
//! /// Sends a reminder.
//! #[rda::job(max_attempts = 5, timeout = secs(30))]
//! async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
//!     reminder.channel.send(ctx.http(), reminder.text).await?;
//!     Ok(())
//! }
//! # let _ = remind;
//! ```
//!
//! Give the job functions to the client with
//! [`ClientBuilder::jobs`](crate::client::ClientBuilder::jobs) (alone, in
//! a tuple, or registered on a [`Jobs`] made from a store); the client
//! saves them in the bot's [`store`](crate::client::ClientBuilder::store).
//! Enqueue from any handler that takes `State<Jobs>`:
//!
//! ```
//! # use rda::jobs::{Job, JobCtx, Jobs};
//! # use rda::prelude::*;
//! # #[derive(serde::Serialize, serde::Deserialize)]
//! # struct Reminder { channel: ChannelId, text: String }
//! # #[rda::job]
//! # async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result { Ok(()) }
//! /// Reminds you of something
//! #[command]
//! async fn remindme(ctx: Ctx, State(jobs): State<Jobs>, minutes: u64, text: String) -> Result {
//!     let channel = ctx.channel_id();
//!     jobs.enqueue(remind, Reminder { channel, text }).after(mins(minutes)).await?;
//!     ctx.reply("I'll remind you.").await?;
//!     Ok(())
//! }
//! # let _ = remindme;
//! ```
//!
//! # Durable timers
//!
//! A job enqueued with [`after`](Schedule::after) or [`at`](Schedule::at)
//! is RDA's durable timer: "remind me in three days", "close this poll
//! on Friday", "retry the sync in an hour". Nothing is kept in memory
//! while it waits; the time is saved in the store with the job, so it
//! fires after restarts and deploys, and in a bot of several processes
//! sharing a store, exactly one of them picks it up. There is no separate
//! timer API: a timer that must survive a restart is a delayed job.
//!
//! Times are wall-clock times of the store. A [`Worker`] sleeps until the
//! next job is due, so a timer fires about a second after its time while
//! the worker is idle; it is late when every worker is busy or none runs
//! (see [late jobs](#late-jobs)). A jump of the wall clock (a suspend, an
//! NTP correction) makes the worker look again at once. For short,
//! in-memory waits that may be lost on restart (a View timeout, a
//! cooldown), use the client's clock and timers instead: they are
//! cheaper and more precise.
//!
//! # Delivery
//!
//! A job runs **at least once**: a worker that stops in the middle of a
//! job (a crash, a lost lease) leaves it to run again. Make the effects
//! of a job safe to repeat. A failed run is retried with exponential
//! backoff ([`Backoff`]) until [`max_attempts`](JobOptions::max_attempts)
//! runs have failed; then the job moves to the dead set and the error is
//! logged. The attempt is counted when a run starts, so a job that crashes
//! the process (an abort, a stack overflow, the process being killed) still
//! uses up its attempts: once a job is claimed with more attempts counted
//! than it has, it moves to the dead set without running. A panic counts as
//! a failed run.
//!
//! A worker runs a job at most once at a time: if it claims a job it is
//! still running (its claim lapsed while the run went on, for example
//! after the wall clock jumped forward or the store was unreachable for a
//! while), it keeps the running attempt under the new claim instead of
//! starting a second one.
//!
//! # Outages
//!
//! A run that fails because its request to Discord was never carried out
//! uses no attempt, so a due reminder outlives an outage. That is the case
//! when the connection could not be opened, a
//! [circuit breaker](rda_http::client::Http) or a rate limit held the
//! request back, or the REST proxy could not pass it on. The job is put back
//! and tried again after a wait that grows with the outage, up to five
//! minutes, and never sooner than the error asks for. Once this has gone on
//! for [`outage_limit`](JobOptions::outage_limit) (24 hours by default),
//! the job moves to the dead jobs.
//!
//! A request that ends with a `5xx` status or a timeout may have been
//! carried out, so it does use an attempt: `max_attempts` bounds how often
//! its effect, such as a message, can appear. When Discord did carry it out
//! and only the answer cannot be read, the job moves to the dead jobs at
//! once ([`DeadReason::AnswerUnreadable`]), unless the request only read
//! something.
//!
//! A job runs again from its start. One that sends a message and then waits
//! for a long rate limit in its next step sends the message again in every
//! run, so let a job with several steps save its progress with
//! [`JobCtx::checkpoint`], or give it an `outage_limit` of zero.
//!
//! The job's errors say since when Discord could not be reached. A store
//! that keeps no errors does not know, so there the time is not limited;
//! and a job that was not tried for more than an hour (no worker ran)
//! starts a new count.
//!
//! # Payload versions
//!
//! A job is saved with its payload's version ([`JobHandler::VERSION`], 1
//! by default), so a newer build can still read jobs an older one saved.
//! Compatible changes (a new field with `#[serde(default)]`) need no new
//! version. For a change that is not compatible, raise the version and
//! name the payload types of the older versions; each converts into the
//! next with `From`:
//!
//! ```
//! use rda::jobs::{Job, JobCtx};
//! use rda::prelude::*;
//!
//! /// Version 1 saved only the channel.
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct ReminderV1(ChannelId);
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Reminder {
//!     channel: ChannelId,
//!     text: String,
//! }
//!
//! impl From<ReminderV1> for Reminder {
//!     fn from(old: ReminderV1) -> Self {
//!         Self { channel: old.0, text: "Reminder!".into() }
//!     }
//! }
//!
//! /// Sends a reminder.
//! #[rda::job(version = 2, migrate_from = ReminderV1)]
//! async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
//!     reminder.channel.send(ctx.http(), reminder.text).await?;
//!     Ok(())
//! }
//! # let _ = remind;
//! ```
//!
//! A job saved with a newer version than the worker knows (by a newer
//! build, during a rolling deploy) is left on the queue, without using an
//! attempt, for a worker that knows it. A job whose type no worker has
//! registered is put back the same way, and moves to the dead jobs once it
//! has waited a day since a worker first met it. The first sighting is
//! noted in the job's errors in the store, so the day counts across
//! workers, drains and restarts (with a store that keeps no errors, such a
//! job is put back for ever).
//!
//! # Priorities
//!
//! When more jobs are due than the worker can run, it takes them by
//! [`JobPriority`]: `High` first, then `Normal` (the default), `Low` and
//! `Bulk`. A job waiting for its turn moves up one level for every 10
//! minutes it is overdue, so urgent jobs go first but never starve the
//! others. Set a job type's priority with
//! [`JobOptions::priority`] (`#[job(priority = Low)]`) and override it for
//! one job with [`Schedule::priority`].
//!
//! # Queues
//!
//! Every job type belongs to a queue: [`DEFAULT_QUEUE`] unless it names
//! another with [`JobOptions::queue`] (`#[job(queue = "mail")]`). Each
//! queue has workers of its own (the client starts one per queue, with
//! its own [concurrency](Worker::concurrency), which
//! [`Jobs::configure_workers`] sets), so a flood of slow jobs in one queue
//! does not hold up the jobs of the others. Management calls
//! ([`Jobs::list`], [`Jobs::stats`], [`Jobs::cancel`], dead jobs) cover
//! all queues; [`JobFilter::queue`] and [`Jobs::queue_stats`] look at
//! one.
//!
//! # Global limits
//!
//! A worker runs at most its [concurrency](Worker::concurrency) of jobs,
//! but a bot with several processes runs that many in each.
//! [`Jobs::global_limit`] caps a queue across all processes, for work
//! limited by an outside service:
//!
//! ```
//! # use rda::jobs::Jobs;
//! # fn demo(store: rda::store::Store) {
//! let jobs = Jobs::new(store).global_limit("exports", 2);
//! # let _ = jobs; }
//! ```
//!
//! The slots are leases in the store, so a worker waiting for one finds it
//! within a few seconds of another process's job ending.
//! A worker renews its slots with its job claims. One that cannot renew a
//! slot for three fifths of its [visibility](Worker::visibility) (the
//! store fails or does not answer) gives the slot up before its lease can
//! lapse, and stops its most recently started job, which runs again later,
//! so the queue stays within its limit.
//!
//! # Shard affinity
//!
//! A job that needs a guild's cache or its shard's gateway connection
//! should run in the process that runs the guild's shard. With
//! [`Jobs::shard_affine`], a job enqueued with [`Schedule::guild`] (or
//! [`Schedule::shard`]) is saved in its queue's part for that shard, and
//! only workers of a client that runs the shard pick it up: the client
//! starts one per queue and shard it runs. Jobs enqueued without a guild
//! go to the queue itself, which every process runs.
//!
//! ```
//! # use rda::jobs::{Job, JobCtx, Jobs};
//! # use rda::prelude::*;
//! # #[rda::job]
//! # async fn refresh(ctx: JobCtx, Job(guild): Job<GuildId>) -> Result { Ok(()) }
//! # async fn demo(store: rda::store::Store, guild: GuildId) -> rda::Result {
//! let jobs = Jobs::new(store).register(refresh).shard_affine();
//! // ... once the client runs:
//! jobs.enqueue(refresh, guild).guild(guild).await?;
//! # Ok(()) }
//! ```
//!
//! A shard's part of a queue is only worked on while some process runs
//! the shard, and a job's [unique](Schedule::unique) key is unique within
//! the part it is saved in. A bot restarted with fewer shards still works
//! on the parts of its former shards: the process that runs shard
//! `part % shards` does, which is where those guilds are when the old count
//! is a multiple of the new one.
//!
//! # Catch-up and fairness
//!
//! After an outage, thousands of jobs can be overdue at once. A worker
//! whose oldest due job has waited longer than twice its
//! [poll interval](Worker::poll_interval) enters *catch-up mode*: it
//! starts jobs at a paced rate (20 per second at most, and no more than
//! half of what the REST budget leaves for background work, so replies
//! to users keep their share), and takes due jobs partition by partition
//! in turn. A partition is usually a guild: [`Schedule::guild`] puts a job
//! in its guild's partition, [`Schedule::partition`] in any other. So one
//! guild with 100,000 overdue reminders does not hold back the reminders
//! of the others, and within a guild jobs keep their order. The worker
//! leaves the mode once it has caught up; [`Jobs::is_catching_up`] and the
//! [`JOBS_CATCH_UP`](crate::metrics::JOBS_CATCH_UP) gauge report it. Tune
//! or turn it off with [`Jobs::catch_up`] and [`CatchUp`]:
//!
//! ```
//! # use std::time::Duration;
//! # use rda::jobs::{CatchUp, Jobs};
//! # fn demo(store: rda::store::Store) {
//! let jobs = Jobs::new(store).catch_up(CatchUp::new().rate(5, Duration::from_secs(1)));
//! # let _ = jobs; }
//! ```
//!
//! Fairness applies to the jobs a worker has claimed: in catch-up mode it
//! claims a [window](CatchUp::window) of due jobs ahead (64 by default)
//! and chooses among them. A partition whose backlog fills the whole
//! window, ahead of every other partition's due jobs, still goes first
//! until the others come into view; a larger window widens the view.
//!
//! # Late jobs
//!
//! A job can be picked up long after it was due: the bot was down, or
//! every worker was busy. [`JobCtx::late_by`] tells the run how late it
//! is, and the job's [`Misfire`] policy decides whether a late job still
//! runs: by default it does, however late; a reminder that makes no sense
//! an hour late uses [`Misfire::fire_within`], a job that only matters on
//! time uses [`Misfire::skip`]. A job that is too late *expires*: it is
//! removed without running (it is not a failure, so it does not move to
//! the dead jobs) and the expiry is logged.
//!
//! # Shutdown
//!
//! When a worker stops, it signals its running jobs
//! ([`JobCtx::stopping`]). `Ok(())` always means the job is done and
//! completes it. A long job that cannot finish in time saves a
//! [checkpoint](JobCtx::checkpoint) and returns
//! [`JobCtx::interrupted`]; it is put back without using up an attempt and
//! continues from the checkpoint. Runs still going after the
//! [grace period](Worker::shutdown_grace) are dropped and put back the
//! same way.
//!
//! # Bulk jobs
//!
//! Work over many items (giving a role to every member, a mass ban, a
//! migration) runs as one job in chunks with [`JobCtx::bulk`]: the
//! position is saved after every chunk, so a failure, a restart or a
//! shutdown costs at most one chunk, and [`QueuedJob::progress`] shows how
//! far each bulk job has got. Give such jobs [`JobPriority::Bulk`] so
//! they yield to other work, and a [timeout](JobOptions::timeout) long
//! enough for the whole run.
//!
//! # Dead jobs
//!
//! A job that cannot succeed (its attempts are used up, it returned
//! [`GiveUp`], or its saved payload cannot be read) is not dropped: it
//! moves to the dead set (a dead-letter queue) with its payload, the
//! reason ([`DeadReason`]) and its newest errors. [`Jobs::dead`] lists the
//! dead jobs, [`Jobs::retry_dead`] runs one again once the cause is fixed,
//! and [`Jobs::delete_dead`] removes one. [`Jobs::list_dead`] pages
//! through them, optionally of one job type, and [`Jobs::retry_all_dead`]
//! puts them all back at once. The worker deletes dead jobs after a
//! [retention](Worker::dead_retention) of 30 days.
//!
//! # Looking into the queue
//!
//! [`Jobs::list`] pages through the jobs waiting or running, filtered by
//! name and [`JobState`] with a [`JobFilter`]; [`Jobs::stats`] counts
//! them by state with the lag of the oldest due job, and
//! [`Jobs::counters`] tells what the workers of this process did. A
//! completed job is removed from the store at once; the counters keep
//! track of how many there were.
//!
//! Jobs are kept by the store: with [`Store::in_memory`] they are lost when
//! the process ends; a durable backend keeps them across restarts.
//!
//! # Tracing
//!
//! Enqueueing is a short `job.enqueue` span (OpenTelemetry kind
//! `producer`) inside the work that enqueues (the handler's, for a job
//! enqueued from a command), and the trace context of that span is saved
//! with the job. Outside any trace the span starts a trace of its own.
//! It records the job's type (`name`), `queue`, the kind of
//! [store](Store) (`store`), its `trace_id` and, once the store
//! answered, the job's ID (`job`) and the `outcome`: `created`,
//! `existing` (a job with the same [unique](Schedule::unique) key was
//! already waiting) or `failed`, with the span status `ERROR`.
//! Transactional jobs (`Schedule::transactional`, feature `postgres`)
//! get the span too, without an outcome: their transaction saves them
//! later.
//!
//! Every run gets a `job.run` span (kind `consumer`): a new trace of its
//! own, not a continuation of the enqueuer's, with an OpenTelemetry
//! *link* to the enqueue span. A job may run long after it was enqueued,
//! several times and in another process; linking keeps each attempt a
//! short, complete trace while a tracing backend still leads from the
//! run to the enqueue span, and from it to the enqueuer, and back, as the
//! OpenTelemetry conventions for messaging recommend for deferred work.
//!
//! The run span records the job's type (`name`), ID (`job`), `attempt`,
//! `queue`, the kind of store (`store`: `memory`, `local`, `redis`,
//! `postgres` or `custom`), its own `trace_id`, the enqueue's trace ID
//! (`linked_trace_id`, the enqueuer's trace) and, once the run is over,
//! its `outcome`: `completed`, `retry`, `dead`, `snoozed`, `expired`,
//! `released`, `lost` (the claim was taken over) or `interrupted` (by a
//! shutdown). A run that failed has the span status `ERROR`. The job's
//! log lines and REST requests carry the run's trace, and errors take
//! their reference from it. Without OpenTelemetry export (feature
//! `otel-033`) there are no exported spans or links, but
//! `linked_trace_id` still names the enqueuer's trace in the log lines.
//!
//! # Without a worker
//!
//! Where nothing stays up between events (a Cloudflare Worker, a
//! serverless function), [`Jobs::drain`] runs the jobs that are due now,
//! one at a time with the same retries and dead set, and tells when the
//! next one is due, so the platform's timer can call it again then. On
//! Cloudflare Workers (feature `worker-09`, wasm32), a Durable Object does
//! this from its alarm: see `rda::workers::JobQueue`. There the module has
//! no [`Worker`] and no [`Pacer`], and jobs run one after the other.

// On wasm32 (Cloudflare Workers) jobs run through `Drain`; the parts the
// gateway client uses are compiled but unused there.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

mod bulk;
mod cap;
mod catch_up;
mod counters;
mod ctx;
mod drain;
#[cfg(not(target_arch = "wasm32"))]
mod fair;
mod manage;
#[cfg(not(target_arch = "wasm32"))]
mod pacer;
mod queues;
mod runs;
mod settle;
mod span;
mod store_time;
#[cfg(not(target_arch = "wasm32"))]
mod worker;

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::future::IntoFuture;
use std::hash::{BuildHasher, RandomState};
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_http::client::Priority;
use rda_model::id::GuildId;
use rda_model::json::{DeserializeOwned, Serialize};
use rda_model::timestamp::Timestamp;
use rda_store::queue::NewJob;
pub use rda_store::queue::{AttemptError, Enqueued, JobId, JobPriority};
use tracing::Instrument as _;

pub use self::bulk::{BulkProgress, Chunk, JobProgress};
pub use self::cap::MAX_GLOBAL_LIMIT;
pub use self::catch_up::CatchUp;
pub use self::counters::JobCounters;
pub use self::ctx::JobCtx;
pub use self::drain::{Drain, DrainReport};
pub use self::manage::{JobFilter, JobPage, JobState, JobStats, MAX_PAGE, QueuedJob};
#[cfg(not(target_arch = "wasm32"))]
pub use self::pacer::{MAX_CONCURRENCY, Pacer};
pub use self::queues::DEFAULT_QUEUE;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) use self::queues::Leftover;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) use self::settle::already_done;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) use self::worker::PURGE_INTERVAL;
#[cfg(not(target_arch = "wasm32"))]
pub use self::worker::Worker;
use crate::context::timestamp;
use crate::error::{Error, Result};
use crate::store::Store;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::tasks::TaskOccurrences;
use crate::unwind::late_panic;

/// The store queue of the [default queue](DEFAULT_QUEUE); other queues
/// and shard queues are named after it.
pub(crate) const QUEUE: &str = "rda:jobs";

/// The largest encoded payload [`Schedule`] accepts, in bytes, and the
/// largest progress [`JobCtx::checkpoint`] saves.
pub const MAX_PAYLOAD: usize = 64 * 1024;

/// A typed job: what runs, with which payload, under which name. Usually
/// written by the [`job`](crate::job) attribute; see the
/// [module docs](self).
///
/// Implement it by hand on a unit struct when the attribute does not fit:
///
/// ```
/// use rda::jobs::{JobCtx, JobHandler, JobOptions};
/// use rda_base::rt::BoxFuture;
///
/// struct Prune;
///
/// impl JobHandler for Prune {
///     type Payload = u32;
///     const NAME: &'static str = "prune";
///
///     fn options(&self) -> JobOptions {
///         JobOptions::new().max_attempts(3)
///     }
///
///     fn run(&self, _ctx: JobCtx, days: u32) -> BoxFuture<'static, rda::Result> {
///         Box::pin(async move {
///             let _ = days;
///             Ok(())
///         })
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a job",
    label = "expected a `#[job]` function",
    note = "put `#[job]` on the function; several jobs go in as a tuple of up to 16, and tuples nest"
)]
pub trait JobHandler: Send + Sync + 'static {
    /// The data a job carries, saved as JSON. Keep its form backward
    /// compatible (new fields with `#[serde(default)]`): jobs enqueued by
    /// an older build run with the newer type. For a change that cannot be
    /// compatible, raise [`VERSION`](Self::VERSION) and read the older
    /// forms in [`migrate`](Self::migrate).
    type Payload: Serialize + DeserializeOwned + Send + 'static;

    /// The version of the payload's saved form, from 1 (the default). It
    /// is saved with every job. A worker reads jobs of this version as
    /// [`Payload`](Self::Payload), older ones with
    /// [`migrate`](Self::migrate), and leaves newer ones (saved by a newer
    /// build during a rolling deploy) to workers that know them.
    const VERSION: u32 = 1;

    /// The name the job is saved under, unique among the bot's jobs:
    /// ASCII letters, digits, `_`, `-`, `.` and `:`, at most 64
    /// characters. It is saved with every job: a job that gets another name
    /// lists the old one in [`FORMER_NAMES`](Self::FORMER_NAMES).
    const NAME: &'static str;

    /// Names this job had before (none by default): jobs saved under one of
    /// them run as this job. Keep a name here until no job saved under it is
    /// left; `former_names = [".."]` in `#[job]`.
    ///
    /// Two things still go by the name a job was saved with: its
    /// [unique](Schedule::unique) key, so a job saved under the old name
    /// does not hold back one of the new name, and [`JobFilter::name`].
    /// An older build that knows only the old name leaves the jobs saved
    /// under the new one alone.
    const FORMER_NAMES: &'static [&'static str] = &[];

    /// How the job is retried and timed. The default is
    /// [`JobOptions::new`].
    fn options(&self) -> JobOptions {
        JobOptions::new()
    }

    /// Runs one attempt of the job. An `Err` (or a panic) makes it run
    /// again later, unless the error is a [`GiveUp`] or the attempts are
    /// used up.
    fn run(&self, ctx: JobCtx, payload: Self::Payload) -> BoxFuture<'static, Result>;

    /// Reads `payload`, the JSON of a job saved with an older payload
    /// `version` (below [`VERSION`](Self::VERSION)), as the current
    /// [`Payload`](Self::Payload). The [`job`](crate::job) attribute writes
    /// it from `migrate_from`.
    ///
    /// # Errors
    ///
    /// An error when the version is not supported or the payload does not
    /// parse; the job then moves to the dead jobs. The default refuses
    /// every older version.
    fn migrate(&self, version: u32, payload: Vec<u8>) -> Result<Self::Payload> {
        let _ = payload;
        Err(unsupported_version(Self::NAME, version))
    }
}

/// The error of [`JobHandler::migrate`] for a payload `version` that job
/// `name` cannot read.
pub(crate) fn unsupported_version(name: &str, version: u32) -> Error {
    Error::internal(format!(
        "job `{name}` cannot read a payload saved as version {version}; \
         read it in `JobHandler::migrate` (`migrate_from` in `#[job]`)"
    ))
}

/// The payload of a job, as the second parameter of a [`job`](crate::job)
/// function: `Job(reminder): Job<Reminder>`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Job<T>(pub T);

/// An error that ends a job without retrying it, for failures that
/// another attempt cannot fix (the channel was deleted, the input is
/// invalid). Return it with `Err(GiveUp::new("..").into())`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiveUp(Box<str>);

impl GiveUp {
    /// A give-up error with `reason`, which is logged.
    pub fn new(reason: impl Into<Box<str>>) -> Self {
        Self(reason.into())
    }
}

impl fmt::Display for GiveUp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "gave up: {}", self.0)
    }
}

impl std::error::Error for GiveUp {}

/// The error of [`JobCtx::interrupted`]: the run stopped early and the job
/// continues later without using up an attempt.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Interrupted;

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the job was interrupted and continues later")
    }
}

impl std::error::Error for Interrupted {}

/// The error of a run that found out that this process does not know the
/// thing named here: the job is treated like one of an unregistered type
/// and waits for a runner that knows it.
#[derive(Clone, Debug)]
pub(crate) struct Unregistered(pub(crate) String);

impl fmt::Display for Unregistered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is not registered in this process", self.0)
    }
}

impl std::error::Error for Unregistered {}

/// Why a job moved to the dead set; see [`DeadJob`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeadReason {
    /// Every attempt failed ([`JobOptions::max_attempts`]), or the runs
    /// that used them up never finished (the process stopped while they
    /// ran), or an outage held the job back for longer than its limit.
    AttemptsExhausted,
    /// A run returned [`GiveUp`].
    GaveUp,
    /// Discord carried out a request that changes something, but its
    /// answer could not be read
    /// ([`HttpError::Json`](rda_http::error::HttpError::Json)). Another run
    /// would do it again, such as send the same message, so the job ends
    /// with the first such answer. Look at what it did before you call
    /// [`Jobs::retry_dead`].
    AnswerUnreadable,
    /// The saved job could not be read: it is not in a known format, or
    /// its payload does not parse as the job's payload type.
    Undecodable,
    /// No worker had the job's type registered for a day (see
    /// [`Jobs::register`]).
    UnknownKind,
    /// A reason this version of RDA does not know, as saved by another
    /// one.
    Other(Box<str>),
}

impl DeadReason {
    /// The reason as it is saved in the store.
    pub fn as_str(&self) -> &str {
        match self {
            Self::AttemptsExhausted => "attempts_exhausted",
            Self::GaveUp => "gave_up",
            Self::AnswerUnreadable => "answer_unreadable",
            Self::Undecodable => "undecodable",
            Self::UnknownKind => "unknown_kind",
            Self::Other(reason) => reason,
        }
    }

    /// The reason saved as `text`.
    fn parse(text: &str) -> Self {
        match text {
            "attempts_exhausted" => Self::AttemptsExhausted,
            "gave_up" => Self::GaveUp,
            "answer_unreadable" => Self::AnswerUnreadable,
            "undecodable" => Self::Undecodable,
            "unknown_kind" => Self::UnknownKind,
            other => Self::Other(other.into()),
        }
    }
}

impl fmt::Display for DeadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AttemptsExhausted => "its attempts are used up",
            Self::GaveUp => "it gave up",
            Self::AnswerUnreadable => {
                "Discord did what it asked for, but the answer could not be read"
            }
            Self::Undecodable => "its saved form cannot be read",
            Self::UnknownKind => "no worker knows its type",
            Self::Other(reason) => reason,
        })
    }
}

/// A job in the dead set, from [`Jobs::dead`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeadJob {
    /// The job's ID; give it to [`Jobs::retry_dead`] or
    /// [`Jobs::delete_dead`].
    pub id: JobId,
    /// The job's [name](JobHandler::NAME), or `None` when the saved job is
    /// not in a known format.
    pub name: Option<String>,
    /// The version of the payload's saved form
    /// ([`JobHandler::VERSION`]), or 0 when [`name`](Self::name) is
    /// `None`.
    pub version: u32,
    /// The payload as JSON, or the saved bytes as they are when
    /// [`name`](Self::name) is `None`. Read it with
    /// [`payload_as`](Self::payload_as).
    pub payload: Vec<u8>,
    /// How many attempts the job used.
    pub attempt: u32,
    /// Why the job is dead.
    pub reason: DeadReason,
    /// The newest failed attempts, oldest first, at most
    /// [`MAX_ERRORS`](rda_store::queue::MAX_ERRORS).
    pub errors: Vec<AttemptError>,
    /// When the job died (store time).
    pub died_at: Timestamp,
}

impl DeadJob {
    fn from_store(dead: rda_store::queue::DeadJob) -> Self {
        let (name, version, payload) = manage::split(dead.payload);
        Self {
            id: dead.id,
            name,
            version,
            payload,
            attempt: dead.attempt,
            reason: DeadReason::parse(&dead.reason),
            errors: dead.errors,
            died_at: timestamp(dead.died_at),
        }
    }

    /// The payload parsed as `T`, usually the job's
    /// [`Payload`](JobHandler::Payload) type.
    ///
    /// # Errors
    ///
    /// An error when the payload does not parse as `T`.
    pub fn payload_as<T: DeserializeOwned>(&self) -> Result<T> {
        let mut bytes = self.payload.clone();
        Ok(rda_model::json::from_slice(&mut bytes)?)
    }
}

/// What a worker does with a job it picks up later than it was due; see
/// the [module docs](self#late-jobs). The lateness is the time between the
/// moment the job became due (its run time, or its retry time) and the
/// moment a worker claimed it.
///
/// One-off jobs know two policies: run anyway ([`fire_now`](Self::fire_now),
/// the default, or [`fire_within`](Self::fire_within) a limit), or
/// [`skip`](Self::skip) the job once it is late at all.
///
/// # Examples
///
/// ```
/// use rda::jobs::{Job, JobCtx};
/// use rda::prelude::*;
///
/// /// Reminds a channel of something; pointless when more than an hour late.
/// #[rda::job(misfire = fire_within(hours(1)))]
/// async fn remind(ctx: JobCtx, Job((channel, text)): Job<(ChannelId, String)>) -> Result {
///     let text = if ctx.late_by() > mins(5) {
///         format!("{text} (sorry, this reminder is late)")
///     } else {
///         text
///     };
///     channel.send(ctx.http(), text).await?;
///     Ok(())
/// }
/// # let _ = remind;
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Misfire {
    /// Runs the job however late it is, unless it is later than
    /// `max_late`: then it expires without running.
    FireNow {
        /// The latest a run still makes sense, or `None` for no limit.
        max_late: Option<Duration>,
    },
    /// Expires the job without running it when it is later than
    /// `threshold`.
    Skip {
        /// How late a job may be before it counts as missed.
        threshold: Duration,
    },
}

impl Misfire {
    /// How late a job may be before [`skip`](Self::skip) counts it as
    /// missed, and before a late run is logged: 60 seconds, so ordinary
    /// delays (a busy worker, a short restart) do not count.
    pub const THRESHOLD: Duration = Duration::from_secs(60);

    /// Runs the job however late it is (the default).
    pub const fn fire_now() -> Self {
        Self::FireNow { max_late: None }
    }

    /// Runs the job if it is at most `max_late` late; otherwise it expires.
    /// For work that is pointless after a while, like a reminder.
    pub const fn fire_within(max_late: Duration) -> Self {
        Self::FireNow {
            max_late: Some(max_late),
        }
    }

    /// Expires the job when it is more than [`THRESHOLD`](Self::THRESHOLD)
    /// late. For work that only matters on time.
    pub const fn skip() -> Self {
        Self::skip_after(Self::THRESHOLD)
    }

    /// Expires the job when it is more than `threshold` late.
    pub const fn skip_after(threshold: Duration) -> Self {
        Self::Skip { threshold }
    }

    /// Whether a job that is `late` expires instead of running.
    pub fn expires(&self, late: Duration) -> bool {
        match *self {
            Self::FireNow { max_late } => max_late.is_some_and(|max| late > max),
            Self::Skip { threshold } => late > threshold,
        }
    }
}

impl Default for Misfire {
    fn default() -> Self {
        Self::fire_now()
    }
}

/// How long to wait before retrying a failed job.
///
/// The wait after the `n`th failed attempt is `base · 2^(n−1)`, at most
/// `cap`. With jitter (the default) the actual wait is a random time
/// between zero and that value ("full jitter"), so jobs that failed
/// together do not all retry at the same moment.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    jitter: bool,
}

impl Backoff {
    /// Doubling waits from `base` up to `cap`, with jitter.
    pub const fn exponential(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            cap,
            jitter: true,
        }
    }

    /// The same wait after every failure, with jitter.
    pub const fn fixed(wait: Duration) -> Self {
        Self::exponential(wait, wait)
    }

    /// Waits exactly the computed time, without jitter (for tests, or
    /// when retries must be predictable).
    #[must_use]
    pub const fn without_jitter(self) -> Self {
        self.without_jitter_if(true)
    }

    /// Waits exactly the computed time like
    /// [`without_jitter`](Self::without_jitter) if `condition` is true and
    /// adds jitter (the default) if it is false, such as
    /// `.without_jitter_if(cfg!(test))`.
    #[must_use]
    pub const fn without_jitter_if(mut self, condition: bool) -> Self {
        self.jitter = !condition;
        self
    }

    /// The longest wait after failed attempt `attempt` (counting from 1).
    pub fn ceiling(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(31);
        self.base
            .checked_mul(1 << doublings)
            .unwrap_or(self.cap)
            .min(self.cap)
    }

    /// The wait after failed attempt `attempt`; `random` (any value) picks
    /// the point within the jitter range.
    pub(crate) fn delay(&self, attempt: u32, random: u64) -> Duration {
        let ceiling = self.ceiling(attempt);
        if !self.jitter {
            return ceiling;
        }
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(random % millis.saturating_add(1))
    }

    /// The wait before a job tries again that could not reach Discord for
    /// `elapsed` so far: as long as that, from the first wait up to
    /// [`OUTAGE_WAIT`], so it doubles without a count of tries. With
    /// jitter it is at least half of it: such jobs cost no attempt, so a
    /// wait near zero would only repeat the failure.
    pub(crate) fn outage_delay(&self, elapsed: Duration, random: u64) -> Duration {
        let ceiling = elapsed.min(OUTAGE_WAIT).max(self.ceiling(1));
        if !self.jitter {
            return ceiling;
        }
        let half = u64::try_from(ceiling.as_millis() / 2).unwrap_or(u64::MAX);
        Duration::from_millis(half.saturating_add(random % half.saturating_add(1)))
    }
}

/// The longest a job waits between two tries while Discord cannot be
/// reached (unless its first wait, or the wait the error asks for, is
/// longer): short, so work goes on soon after the outage.
const OUTAGE_WAIT: Duration = Duration::from_secs(5 * 60);

/// How a job is retried and timed.
///
/// # Examples
///
/// ```
/// use rda::jobs::{Backoff, JobOptions, Misfire};
/// use rda::prelude::*;
///
/// let options = JobOptions::new()
///     .max_attempts(3)
///     .backoff(Backoff::exponential(secs(1), mins(1)))
///     .timeout(secs(30))
///     .misfire(Misfire::fire_within(mins(10)));
/// assert_eq!(options.max_attempts, 3);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobOptions {
    /// How many attempts a job gets before it moves to the dead jobs (at
    /// least 1).
    /// Default 8.
    pub max_attempts: u32,
    /// The wait before each retry. Default: from 5 seconds, doubling up to
    /// an hour, with jitter.
    pub backoff: Backoff,
    /// How long one attempt may run before it is stopped and counted as
    /// failed. Default 5 minutes.
    pub timeout: Duration,
    /// What happens when the job is picked up late. Default
    /// [`Misfire::fire_now`]: it runs however late.
    pub misfire: Misfire,
    /// The priority of the job type's jobs; one job can be given another
    /// with [`Schedule::priority`]. Default [`JobPriority::Normal`].
    pub priority: JobPriority,
    /// Whether every job is enqueued as if with
    /// [`Schedule::unique`]`(payload)`: a job is not enqueued while one of
    /// the same type with an equal payload (the same JSON) is waiting or
    /// running. An explicit [`Schedule::unique`] key takes precedence.
    /// Default `false`.
    ///
    /// The payload's JSON is the key (its hash when it is long), so use
    /// types whose JSON does not depend on chance: a `HashMap` lists its
    /// entries in random order, a `BTreeMap` does not.
    pub unique_args: bool,
    /// The queue the job type's jobs are saved in and run from (default
    /// [`DEFAULT_QUEUE`]); see [queues](self#queues). A name of 1 to 64
    /// ASCII letters, digits, `_`, `-`, `.` and `:`.
    pub queue: &'static str,
    /// How long failures because Discord cannot be reached use no attempt
    /// (see [outages](self#outages)). When they go on for longer, the job
    /// moves to the dead jobs. Default 24 hours; zero counts them like
    /// every other failure.
    pub outage_limit: Duration,
}

impl JobOptions {
    /// The default options.
    pub const fn new() -> Self {
        Self {
            max_attempts: 8,
            backoff: Backoff::exponential(Duration::from_secs(5), Duration::from_secs(3600)),
            timeout: Duration::from_secs(300),
            misfire: Misfire::fire_now(),
            priority: JobPriority::Normal,
            unique_args: false,
            queue: DEFAULT_QUEUE,
            outage_limit: Duration::from_secs(24 * 3600),
        }
    }

    /// Sets [`max_attempts`](Self::max_attempts) (0 counts as 1).
    #[must_use]
    pub const fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = if attempts == 0 { 1 } else { attempts };
        self
    }

    /// Sets [`backoff`](Self::backoff).
    #[must_use]
    pub const fn backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Sets [`timeout`](Self::timeout).
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets [`misfire`](Self::misfire).
    #[must_use]
    pub const fn misfire(mut self, misfire: Misfire) -> Self {
        self.misfire = misfire;
        self
    }

    /// Sets [`priority`](Self::priority).
    #[must_use]
    pub const fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Sets [`unique_args`](Self::unique_args).
    #[must_use]
    pub const fn unique_args(mut self, unique: bool) -> Self {
        self.unique_args = unique;
        self
    }

    /// Sets [`queue`](Self::queue).
    #[must_use]
    pub const fn queue(mut self, queue: &'static str) -> Self {
        self.queue = queue;
        self
    }

    /// Sets [`outage_limit`](Self::outage_limit).
    #[must_use]
    pub const fn outage_limit(mut self, limit: Duration) -> Self {
        self.outage_limit = limit;
        self
    }
}

impl Default for JobOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// A registered job with its payload type erased.
trait Erased: Send + Sync {
    fn options(&self) -> JobOptions;
    fn former_names(&self) -> &'static [&'static str];
    fn version(&self) -> u32;
    /// Decodes `payload`, saved as `version` (at most [`version`]), and
    /// starts a run; `Err` when it does not decode.
    ///
    /// [`version`]: Erased::version
    fn start(
        &self,
        ctx: JobCtx,
        version: u32,
        payload: &mut [u8],
    ) -> Result<BoxFuture<'static, Result>>;
    /// The handler as the one that runs cluster tasks, if it is that one.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn occurrences(&self) -> Option<&TaskOccurrences>;
}

impl<J: JobHandler> Erased for J {
    fn options(&self) -> JobOptions {
        JobHandler::options(self)
    }

    fn former_names(&self) -> &'static [&'static str] {
        J::FORMER_NAMES
    }

    fn version(&self) -> u32 {
        J::VERSION
    }

    fn start(
        &self,
        ctx: JobCtx,
        version: u32,
        payload: &mut [u8],
    ) -> Result<BoxFuture<'static, Result>> {
        // The worker calls this outside the run it guards, so a panic here
        // would end the worker and with it the whole queue.
        let decode = AssertUnwindSafe(|| {
            if version == J::VERSION {
                Ok(rda_model::json::from_slice::<J::Payload>(payload)?)
            } else {
                self.migrate(version, payload.to_vec())
            }
        });
        let payload = catch_unwind(decode)
            .unwrap_or_else(|_| Err(Error::internal("reading the payload of the job panicked")))?;
        let run = late_panic(|| self.run(ctx, payload));
        // Nobody waits on a job: its requests yield to event handlers
        // under contention unless they set a priority themselves.
        Ok(Box::pin(Priority::Background.scope(run)))
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn occurrences(&self) -> Option<&TaskOccurrences> {
        (self as &dyn std::any::Any).downcast_ref()
    }
}

/// Adds `job` as `name`. The occurrences of cluster tasks may be registered
/// more than once, by the bot and its plugins: they are joined.
///
/// # Panics
///
/// When the name is taken by another job.
fn insert(
    registry: &mut HashMap<&'static str, Arc<dyn Erased>>,
    name: &'static str,
    job: Arc<dyn Erased>,
) {
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    if let Some(known) = registry.get(name).and_then(|known| known.occurrences())
        && let Some(more) = job.occurrences()
    {
        let joined = known.join(more);
        registry.insert(name, Arc::new(joined));
        return;
    }
    let previous = registry.insert(name, job);
    assert!(
        previous.is_none(),
        "two jobs are named `{name}`; give one another name"
    );
}

/// Jobs to give the client
/// ([`ClientBuilder::jobs`](crate::client::ClientBuilder::jobs)): one
/// [`job`](crate::job) function (any [`JobHandler`]), a tuple of up to 16
/// (tuples nest, so `((a, b), c)` works for more), or a [`Jobs`]
/// registry.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a job",
    label = "expected a `#[job]` function",
    note = "put `#[job]` on the function; several jobs go in as a tuple of up to 16, and tuples nest"
)]
pub trait IntoJobs {
    /// Adds the jobs to `jobs`: registers a job function, or
    /// [merges](Jobs::merge) a registry.
    ///
    /// # Panics
    ///
    /// As for [`Jobs::register`]: an invalid or taken name, or a payload
    /// version of 0.
    fn add_to(self, jobs: Jobs) -> Jobs;
}

impl<J: JobHandler> IntoJobs for J {
    fn add_to(self, jobs: Jobs) -> Jobs {
        jobs.register(self)
    }
}

impl IntoJobs for Jobs {
    fn add_to(self, jobs: Jobs) -> Jobs {
        jobs.merge(self)
    }
}

macro_rules! job_tuples {
    ($first:ident $($rest:ident)*) => {
        impl<$first: IntoJobs, $($rest: IntoJobs),*> IntoJobs for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn add_to(self, jobs: Jobs) -> Jobs {
                let ($first, $($rest,)*) = self;
                let jobs = $first.add_to(jobs);
                $(let jobs = $rest.add_to(jobs);)*
                jobs
            }
        }

        job_tuples!($($rest)*);
    };
    () => {};
}

job_tuples!(A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15 A16);

/// The bot's jobs: the registered job types and the store they are saved
/// in. Enqueue with [`enqueue`](Self::enqueue); run them with a
/// [`Worker`] (the client starts one). Cheap to clone.
#[derive(Clone)]
pub struct Jobs {
    shared: Arc<Shared>,
    registry: Arc<HashMap<&'static str, Arc<dyn Erased>>>,
    settings: Arc<Settings>,
    /// Whether the store was chosen: false only for the jobs the client
    /// builder collects from job functions before it knows the bot's
    /// store, which it binds at `build`.
    bound: bool,
}

/// What is set up with the builder methods of [`Jobs`].
#[derive(Clone, Default)]
struct Settings {
    shard_affine: bool,
    /// The global limits of running jobs, by queue.
    limits: HashMap<&'static str, u32>,
    /// How the workers catch up when they fall behind, when set.
    catch_up: Option<CatchUp>,
    /// Adjusts the workers the client runs, when set.
    #[cfg(not(target_arch = "wasm32"))]
    configure: Option<Arc<ConfigureWorker>>,
}

/// Adjusts the worker of the named queue
/// ([`Jobs::configure_workers`]).
#[cfg(not(target_arch = "wasm32"))]
type ConfigureWorker = dyn Fn(&str, Worker) -> Worker + Send + Sync;

struct Shared {
    store: Store,
    counters: counters::Counters,
    /// Wakes the waiting workers of this process, by store queue, when a
    /// job is enqueued.
    #[cfg(not(target_arch = "wasm32"))]
    wakes: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// The bot's number of shards, for shard routing; 0 until known.
    shard_total: AtomicU32,
    /// The highest number of shards the bot was run with, as read from the
    /// store; 0 until known.
    shard_parts: AtomicU32,
    /// The names of the queues the bot ever used, as read from the store;
    /// empty until known.
    saved_queues: Mutex<std::collections::BTreeSet<String>>,
    /// Where enqueues are recorded, once attached.
    metrics: std::sync::OnceLock<Arc<dyn rda_base::metrics::MetricsSink>>,
    /// How far the store's clock is from the local one.
    store_time: store_time::StoreTime,
    /// How many workers of this process are in catch-up mode, by job
    /// queue.
    catching_up: Mutex<HashMap<String, usize>>,
    /// The jobs this process runs now.
    runs: Arc<runs::Runs>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Shared {
    /// The in-process wake-up of the workers of `store_queue`.
    fn wake(&self, store_queue: &str) -> Arc<tokio::sync::Notify> {
        let mut wakes = self.wakes.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(wakes.entry(store_queue.to_owned()).or_default())
    }
}

impl Jobs {
    /// No jobs yet, saved in `store`.
    pub fn new(store: Store) -> Self {
        Self {
            shared: Arc::new(Shared {
                store,
                counters: counters::Counters::default(),
                #[cfg(not(target_arch = "wasm32"))]
                wakes: Mutex::default(),
                shard_total: AtomicU32::new(0),
                shard_parts: AtomicU32::new(0),
                saved_queues: Mutex::default(),
                metrics: std::sync::OnceLock::new(),
                store_time: store_time::StoreTime::default(),
                catching_up: Mutex::default(),
                runs: Arc::default(),
            }),
            registry: Arc::default(),
            settings: Arc::default(),
            bound: true,
        }
    }

    /// No jobs yet, with no store chosen: what the client builder adds job
    /// functions to before it knows the bot's store. The store given here
    /// is a placeholder that [`bind`](Self::bind) replaces.
    pub(crate) fn unbound(clock: Arc<dyn rda_base::time::Clock>) -> Self {
        Self {
            bound: false,
            ..Self::new(Store::in_memory_with_clock(clock))
        }
    }

    /// Whether the store of these jobs was chosen (see
    /// [`unbound`](Self::unbound)).
    pub(crate) fn is_bound(&self) -> bool {
        self.bound
    }

    /// These jobs, saved in `store`: binds [unbound](Self::unbound) jobs
    /// to the bot's store.
    pub(crate) fn bind(self, store: Store) -> Self {
        Self {
            registry: self.registry,
            settings: self.settings,
            ..Self::new(store)
        }
    }

    /// The names of the registered jobs, sorted.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.registry.keys().copied().collect();
        names.sort_unstable();
        names
    }

    /// These jobs without the ones named in `names`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn without(mut self, names: &[&'static str]) -> Self {
        if !names.is_empty() {
            Arc::make_mut(&mut self.registry).retain(|name, _| !names.contains(name));
        }
        self
    }

    /// The settings of this registry that apply to every job of the bot
    /// once it is merged, as the calls that made them.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn shared_settings(&self) -> Vec<&'static str> {
        let settings = &self.settings;
        [
            (settings.shard_affine, "`shard_affine`"),
            (settings.catch_up.is_some(), "`catch_up`"),
            (settings.configure.is_some(), "`configure_workers`"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }

    /// Adds every job of `other` and its settings: the queues `other`
    /// gives a [global limit](Self::global_limit) that these jobs do not,
    /// and [shard affinity](Self::shard_affine) when `other` has it. The
    /// store stays the one of `self`. Merge before the `Jobs` is cloned or
    /// given to the client.
    ///
    /// # Panics
    ///
    /// When a job of `other` has the name, or a
    /// [former name](JobHandler::FORMER_NAMES), of one already registered.
    /// The [occurrences](crate::tasks::Tasks::occurrences) of cluster tasks
    /// may be in both.
    #[must_use]
    pub fn merge(self, other: Jobs) -> Self {
        // Jobs the client builder collected without a store take the
        // store of the first registry merged into them.
        let (mut base, other) = if !self.bound && other.bound {
            (other, self)
        } else {
            (self, other)
        };
        let registry = Arc::make_mut(&mut base.registry);
        for (name, job) in other.registry.iter() {
            insert(registry, name, Arc::clone(job));
        }
        base.check_former_names();
        let settings = Arc::make_mut(&mut base.settings);
        settings.shard_affine |= other.settings.shard_affine;
        for (queue, limit) in &other.settings.limits {
            settings.limits.entry(queue).or_insert(*limit);
        }
        settings.catch_up = settings.catch_up.or(other.settings.catch_up);
        #[cfg(not(target_arch = "wasm32"))]
        if settings.configure.is_none() {
            settings.configure.clone_from(&other.settings.configure);
        }
        base
    }

    /// Records enqueues in `sink` from now on, as
    /// [`JOBS_ENQUEUED_TOTAL`](crate::metrics::JOBS_ENQUEUED_TOTAL) by job
    /// name, for every clone of these jobs. The client attaches its
    /// [registry](crate::client::Client::metrics) when it starts; attach
    /// your own sink to jobs you enqueue without a client. Returns whether
    /// the sink was attached: only the first one is.
    ///
    /// A [`Worker`] or [`Drain`] records the metrics of the jobs it runs
    /// (claims, outcomes, durations, schedule lag and attempts) in the
    /// sink of its REST client ([`JobCtx::http`]), and in this sink when
    /// the client has no sink.
    pub fn attach_metrics(&self, sink: Arc<dyn rda_base::metrics::MetricsSink>) -> bool {
        self.shared.metrics.set(sink).is_ok()
    }

    /// The sink a runner with the REST client `http` records job metrics
    /// in: the client's, else the [attached](Self::attach_metrics) one.
    pub(super) fn runner_sink<'a>(
        &'a self,
        http: Option<&'a rda_http::client::Http>,
    ) -> Option<&'a Arc<dyn rda_base::metrics::MetricsSink>> {
        http.and_then(rda_http::client::Http::metrics)
            .or_else(|| self.shared.metrics.get())
    }

    /// Registers `job`, so it can be enqueued and run. Register every job
    /// before the `Jobs` is cloned or given to the client.
    ///
    /// # Panics
    ///
    /// When `J::NAME` is not a valid job name (see
    /// [`JobHandler::NAME`]), another job has the same name or
    /// [had](JobHandler::FORMER_NAMES) it, or `J::VERSION` is 0.
    #[must_use]
    pub fn register<J: JobHandler>(mut self, job: J) -> Self {
        assert!(
            valid_name(J::NAME),
            "job name `{}` is invalid: use 1 to 64 ASCII letters, digits, `_`, `-`, `.` or `:`",
            J::NAME
        );
        assert!(
            J::VERSION >= 1,
            "job `{}` has payload version 0; versions start at 1",
            J::NAME
        );
        let queue = job.options().queue;
        assert!(
            valid_name(queue),
            "job `{}` names the queue `{queue}`, which is invalid: use 1 to 64 ASCII letters, \
             digits, `_`, `-`, `.` or `:`",
            J::NAME
        );
        insert(Arc::make_mut(&mut self.registry), J::NAME, Arc::new(job));
        self.check_former_names();
        self
    }

    /// Runs the occurrences of the cluster tasks in `tasks` too, before
    /// those of the sets registered already.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn run_tasks(mut self, tasks: &crate::tasks::Tasks) -> Self {
        let registry = Arc::make_mut(&mut self.registry);
        let mut occurrences = tasks.occurrences();
        let known = registry.get(TaskOccurrences::NAME);
        if let Some(known) = known.and_then(|known| known.occurrences()) {
            occurrences = occurrences.join(known);
        }
        registry.insert(TaskOccurrences::NAME, Arc::new(occurrences));
        self
    }

    /// Panics when a former name of a job stands for two jobs, so that a
    /// saved job never runs as the wrong one.
    fn check_former_names(&self) {
        let mut owners = HashMap::new();
        for (&name, job) in self.registry.iter() {
            for &former in job.former_names() {
                let other = self
                    .registry
                    .get_key_value(former)
                    .map(|(&other, _)| other)
                    .or_else(|| owners.insert(former, name));
                assert!(
                    other.is_none(),
                    "`{former}` is a former name of the job `{name}`, but also a name of the \
                     job `{}`",
                    other.unwrap_or_default()
                );
            }
        }
    }

    /// Routes jobs to the process that runs a shard: a job enqueued with
    /// [`Schedule::guild`] or [`Schedule::shard`] is saved in its queue's
    /// part for that shard, and only a worker of a client that runs the
    /// shard picks it up (the client starts one per queue and shard it
    /// runs). For jobs that need the shard's cache or its gateway
    /// connection. See [shard affinity](self#shard-affinity).
    ///
    /// Every process of the bot must make the same choice. Without it,
    /// [`Schedule::guild`] and [`Schedule::shard`] do nothing.
    #[must_use]
    pub fn shard_affine(self) -> Self {
        self.shard_affine_if(true)
    }

    /// Routes jobs to their shard's process like
    /// [`shard_affine`](Self::shard_affine) if `condition` is true and
    /// lets any process run them if it is false. Use it when the
    /// deployment decides; every process of the bot must still make the
    /// same choice.
    #[must_use]
    pub fn shard_affine_if(mut self, condition: bool) -> Self {
        Arc::make_mut(&mut self.settings).shard_affine = condition;
        self
    }

    /// Lets at most `limit` jobs of the queue `queue` run at the same time
    /// across all processes (and all shard parts of the queue), for work
    /// that an outside service rate-limits or that must not run too often
    /// at once. `limit` is clamped to 1..=[`MAX_GLOBAL_LIMIT`].
    ///
    /// Each worker still runs at most its own
    /// [concurrency](Worker::concurrency). The limit is kept with leases in
    /// the store: a worker takes a slot before it claims a job and gives it
    /// back when the job ends; a slot of a process that died is free again
    /// once its lease lapses (the worker's
    /// [visibility](Worker::visibility)). Every process should set the same
    /// limit. See [global limits](self#global-limits).
    #[must_use]
    pub fn global_limit(mut self, queue: &'static str, limit: u32) -> Self {
        let limit = limit.clamp(1, MAX_GLOBAL_LIMIT);
        Arc::make_mut(&mut self.settings)
            .limits
            .insert(queue, limit);
        self
    }

    /// The [global limit](Self::global_limit) of `queue`, if it has one.
    pub fn global_limit_of(&self, queue: &str) -> Option<u32> {
        self.settings.limits.get(queue).copied()
    }

    /// Sets how the workers of every queue behave when they fall behind
    /// (default [`CatchUp::new`]); a worker's own
    /// [`Worker::catch_up`] takes precedence. See
    /// [catch-up and fairness](self#catch-up-and-fairness).
    #[must_use]
    pub fn catch_up(mut self, catch_up: CatchUp) -> Self {
        Arc::make_mut(&mut self.settings).catch_up = Some(catch_up);
        self
    }

    /// Sets up the workers that the client starts for these jobs:
    /// `configure` gets the name of a queue and the worker about to run it,
    /// and returns the worker with your settings, such as its
    /// [concurrency](Worker::concurrency), its
    /// [visibility](Worker::visibility) or its
    /// [shutdown grace](Worker::shutdown_grace). Without it they run with
    /// the defaults of [`Worker`].
    ///
    /// It is called once per queue and, for
    /// [shard-affine](Self::shard_affine) jobs, once more per queue and
    /// shard of this process. Leave the worker's
    /// [queue](Worker::queue) and [shard](Worker::shard) as they are. A
    /// later call replaces an earlier one. Workers you make yourself with
    /// [`worker`](Self::worker) are not changed. Not on wasm32, which has
    /// no workers.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// # use rda::jobs::Jobs;
    /// # fn demo(store: rda::store::Store) {
    /// let jobs = Jobs::new(store).configure_workers(|queue, worker| match queue {
    ///     // Rendering is heavy: one at a time, and it may finish at shutdown.
    ///     "render" => worker.concurrency(1).shutdown_grace(Duration::from_secs(30)),
    ///     _ => worker.concurrency(32),
    /// });
    /// # let _ = jobs; }
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn configure_workers(
        mut self,
        configure: impl Fn(&str, Worker) -> Worker + Send + Sync + 'static,
    ) -> Self {
        Arc::make_mut(&mut self.settings).configure = Some(Arc::new(configure));
        self
    }

    /// The [catch-up settings](Self::catch_up) the workers use unless told
    /// otherwise.
    pub fn catch_up_settings(&self) -> CatchUp {
        self.settings.catch_up.unwrap_or_default()
    }

    /// Whether a worker of this process is in catch-up mode: it fell
    /// behind its queue and paces job starts until it has caught up (see
    /// [`CatchUp`]). A health check can report this as degraded rather
    /// than failing: the bot works, but its jobs run late.
    pub fn is_catching_up(&self) -> bool {
        let catching_up = self
            .shared
            .catching_up
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        catching_up.values().any(|&workers| workers > 0)
    }

    /// Records that a worker of `queue` entered (`active`) or left catch-up
    /// mode; returns whether any worker of the queue is in it now.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn set_catching_up(&self, queue: &str, active: bool) -> bool {
        let mut catching_up = self
            .shared
            .catching_up
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let workers = catching_up.entry(queue.to_owned()).or_default();
        if active {
            *workers += 1;
        } else {
            *workers = workers.saturating_sub(1);
        }
        *workers > 0
    }

    /// Starts enqueueing a `job` run with `payload`: due at once unless
    /// [`after`](Schedule::after) or [`at`](Schedule::at) says otherwise.
    /// Await the result to save it.
    pub fn enqueue<J: JobHandler>(&self, job: J, payload: J::Payload) -> Schedule<'_, J> {
        let _ = job;
        self.enqueue_as::<J>(payload)
    }

    /// [`enqueue`](Self::enqueue) naming the job by its type, for a
    /// [`JobHandler`] that is not a unit struct (one that holds data).
    pub fn enqueue_as<J: JobHandler>(&self, payload: J::Payload) -> Schedule<'_, J> {
        Schedule {
            jobs: self,
            payload,
            at: When::Now,
            unique: None,
            replace: false,
            priority: None,
            shard: None,
            guild: None,
            partition: None,
            job: PhantomData,
        }
    }

    /// Removes job `id` before it runs and returns whether it was there.
    /// When it is running already, its worker stops the run when it next
    /// renews its claims, which is within a third of the worker's
    /// `visibility` (10 seconds by default), and the job is not retried.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn cancel(&self, id: JobId) -> Result<bool> {
        for queue in self.store_queues(None) {
            if self.shared.store.queues().remove(&queue, id).await? {
                counters::bump(&self.shared.counters.cancelled, 1);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes the job of the type `J` that holds the unique key `key` (see
    /// [`Schedule::unique`] and [`Schedule::replace`]) and returns whether
    /// there was one, so the ID of a job that can be cancelled by its key
    /// need not be kept. What happens to a run already in progress is said
    /// at [`cancel`](Self::cancel).
    ///
    /// # Errors
    ///
    /// The store's error.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[rda::job]
    /// # async fn remind(_ctx: rda::jobs::JobCtx, _text: rda::jobs::Job<String>) -> rda::Result { Ok(()) }
    /// # async fn demo(ctx: rda::interaction::ctx::Ctx, jobs: rda::jobs::Jobs) -> rda::Result {
    /// let found = jobs.cancel_unique::<remind>(&ctx.user().id.to_string()).await?;
    /// ctx.reply(if found { "Cancelled." } else { "You have no reminder." }).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// For a job that is unique by its payload, use
    /// [`cancel_unique_args`](Self::cancel_unique_args).
    pub async fn cancel_unique<J: JobHandler>(&self, key: &str) -> Result<bool> {
        let key = unique_key(J::NAME, key);
        let queues = self.shared.store.queues();
        let mut found = false;
        // Every queue keeps its keys, so more than one may have the job.
        for queue in self.store_queues(None) {
            for _ in 0..CANCEL_ATTEMPTS {
                let Some(id) = queues.find_unique(&queue, &key).await? else {
                    break;
                };
                if queues.remove(&queue, id).await? {
                    found = true;
                    break;
                }
                // It ended meanwhile, or another job took its place.
            }
        }
        if found {
            counters::bump(&self.shared.counters.cancelled, 1);
        }
        Ok(found)
    }

    /// Removes the job of the type `J` that was enqueued with a payload equal
    /// to `payload` and returns whether there was one. Only for a job that is
    /// unique by its payload, `#[job(unique = args)]`
    /// ([`JobOptions::unique_args`]); one with a
    /// [key of its own](Schedule::unique) is cancelled with
    /// [`cancel_unique`](Self::cancel_unique). What happens to a run already
    /// in progress is said at [`cancel`](Self::cancel).
    ///
    /// # Errors
    ///
    /// The store's error, or when the payload cannot be written as JSON.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{Job, JobCtx, Jobs};
    /// use rda::model::id::UserId;
    /// use rda::prelude::*;
    ///
    /// #[rda::job(unique = args)]
    /// async fn end_trial(ctx: JobCtx, user: Job<UserId>) -> Result {
    ///     Ok(())
    /// }
    ///
    /// async fn bought(jobs: Jobs, user: UserId) -> Result {
    ///     jobs.cancel_unique_args::<end_trial>(&user).await?;
    ///     Ok(())
    /// }
    /// # let _ = bought;
    /// ```
    pub async fn cancel_unique_args<J: JobHandler>(&self, payload: &J::Payload) -> Result<bool> {
        let key = args_key(&rda_model::json::to_vec(payload)?);
        self.cancel_unique::<J>(&key).await
    }

    /// Adds `job` to the store queue `queue` in place of the one with its
    /// unique key, wherever that is.
    async fn replace_in(&self, queue: &str, job: NewJob) -> Result<Enqueued> {
        let queues = self.shared.store.queues();
        let key = job.unique_key.clone();
        let replacing = self.shared.runs.replace();
        let mut enqueued = queues.replace(queue, job).await?;
        if let Enqueued::Replaced { old, .. } = enqueued {
            replacing.gone(old);
        }
        let Some(key) = key else {
            return Ok(enqueued);
        };
        // The new job is saved first: a stop in between leaves two jobs
        // rather than none.
        for other in self.store_queues(None) {
            if other != queue
                && let Some(old) = queues.find_unique(&other, &key).await?
                && queues.remove(&other, old).await?
            {
                replacing.gone(old);
                let id = enqueued.id();
                enqueued = Enqueued::Replaced { id, old };
            }
        }
        Ok(enqueued)
    }

    /// Up to `limit` jobs of the dead set, oldest ID first: jobs that ran
    /// out of attempts, gave up or could not be read. See the
    /// [module docs](self#dead-jobs); page through all of them, or only
    /// those of one job type, with [`list_dead`](Self::list_dead).
    ///
    /// # Errors
    ///
    /// The store's error.
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn demo(jobs: rda::jobs::Jobs) -> rda::Result {
    /// for job in jobs.dead(50).await? {
    ///     let last = job.errors.last().map_or("", |error| &*error.message);
    ///     println!("{} ({:?}): {} after {} attempts: {last}", job.id, job.name, job.reason, job.attempt);
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn dead(&self, limit: usize) -> Result<Vec<DeadJob>> {
        let store = self.shared.store.queues();
        let queues = self.store_queues(None);
        let dead = queues::merged(
            &queues,
            None,
            limit,
            |queue, _, limit| store.dead(queue, limit),
            |job| job.id,
        )
        .await?;
        Ok(dead.into_iter().map(DeadJob::from_store).collect())
    }

    /// Puts dead job `id` back on the queue to run at once, with all its
    /// attempts available again and its last checkpoint kept.
    ///
    /// Gives `None` when there is no dead job `id`, and
    /// [`Enqueued::Created`] with the job's own ID when it was put back.
    /// When the job had a [unique](Schedule::unique) key that another job
    /// holds now, the job stays dead and [`Enqueued::Existing`] names the
    /// other job.
    ///
    /// # Errors
    ///
    /// The store's error, also when the dead job's record is damaged
    /// (delete it with [`delete_dead`](Self::delete_dead)).
    pub async fn retry_dead(&self, id: JobId) -> Result<Option<Enqueued>> {
        let now = self.store_now();
        for queue in self.store_queues(None) {
            let retried = self
                .shared
                .store
                .queues()
                .retry_dead(&queue, id, now)
                .await?;
            if retried.is_some() {
                #[cfg(not(target_arch = "wasm32"))]
                if matches!(retried, Some(Enqueued::Created(_))) {
                    self.shared.wake(&queue).notify_one();
                }
                return Ok(retried);
            }
        }
        Ok(None)
    }

    /// Puts dead job `id` back on the queue like
    /// [`retry_dead`](Self::retry_dead), but without its last checkpoint:
    /// the job starts from its beginning.
    ///
    /// Use it for a job that died because a newer version of its code
    /// cannot read the [checkpoint](JobCtx::checkpoint) an older one saved.
    /// What the job did before that checkpoint is done again.
    ///
    /// Gives what `retry_dead` gives. When it is [`Enqueued::Existing`],
    /// the job stays dead, and its checkpoint is gone already.
    ///
    /// # Errors
    ///
    /// The store's error, also when the dead job's record is damaged or the
    /// store cannot remove a checkpoint
    /// ([`QueueStore::forget_dead_checkpoint`](rda_store::QueueStore::forget_dead_checkpoint)).
    pub async fn restart_dead(&self, id: JobId) -> Result<Option<Enqueued>> {
        for queue in self.store_queues(None) {
            let store = self.shared.store.queues();
            if store.forget_dead_checkpoint(&queue, id).await? {
                return self.retry_dead(id).await;
            }
        }
        Ok(None)
    }

    /// Deletes dead job `id` and returns whether it was there.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn delete_dead(&self, id: JobId) -> Result<bool> {
        for queue in self.store_queues(None) {
            if self.shared.store.queues().delete_dead(&queue, id).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Deletes the dead jobs that died more than `age` ago (and damaged
    /// dead records) and returns how many there were. The worker does
    /// this hourly with its [retention](Worker::dead_retention).
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn purge_dead(&self, age: Duration) -> Result<u64> {
        let before = self.store_now().saturating_sub(age);
        let mut purged = 0;
        for queue in self.store_queues(None) {
            purged += self
                .shared
                .store
                .queues()
                .purge_dead(&queue, before)
                .await?;
        }
        Ok(purged)
    }

    /// A worker that runs these jobs, which reach Discord through `http`
    /// ([`JobCtx::http`]); see [`Worker`]. Not on wasm32, where no task
    /// stays up to run one: use [`drain`](Self::drain) there.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn worker(&self, http: rda_http::client::Http) -> Worker {
        Worker::new(self.clone(), http)
    }

    /// The store the jobs are saved in.
    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    /// The store's current time, as far as this process knows its clock
    /// (see [`store_time`]): what run times written to the store are
    /// measured from.
    pub(crate) fn store_now(&self) -> Wall {
        self.shared.store_time.now(&**self.shared.store.clock())
    }

    /// Whether a job type named `name` is registered.
    pub(crate) fn is_registered(&self, name: &str) -> bool {
        self.handler(name).is_some()
    }

    fn handler(&self, name: &str) -> Option<&Arc<dyn Erased>> {
        self.lookup(name).map(|(_, job)| job)
    }

    /// The registered job that `name`, as saved with a job, stands for:
    /// its current name and handler.
    fn lookup(&self, name: &str) -> Option<(&'static str, &Arc<dyn Erased>)> {
        let current = self.registry.get_key_value(name);
        current
            .or_else(|| {
                self.registry
                    .iter()
                    .find(|(_, job)| job.former_names().contains(&name))
            })
            .map(|(&name, job)| (name, job))
    }
}

impl fmt::Debug for Jobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.registry.keys().collect();
        names.sort_unstable();
        f.debug_struct("Jobs").field("jobs", &names).finish()
    }
}

/// The longest unique key that is saved as it is, in bytes.
const MAX_UNIQUE_KEY: usize = 512;

/// How often [`Jobs::cancel_unique`] looks for the job of a key when another
/// one takes its place just then.
const CANCEL_ATTEMPTS: usize = 5;

/// The key of a job that is unique by its payload, given as JSON.
fn args_key(payload: &[u8]) -> String {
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
fn unique_key(name: &str, key: &str) -> String {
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
enum When {
    Now,
    After(Duration),
    At(Wall),
}

/// A job being enqueued, from [`Jobs::enqueue`]. Await it to save the job;
/// it gives [`Enqueued::Created`] with the new job's ID, or
/// [`Enqueued::Existing`] when a job with the same
/// [`unique`](Self::unique) key is already waiting or running.
#[must_use = "a job is only saved when the schedule is awaited"]
pub struct Schedule<'a, J: JobHandler> {
    jobs: &'a Jobs,
    payload: J::Payload,
    at: When,
    unique: Option<String>,
    replace: bool,
    priority: Option<JobPriority>,
    shard: Option<u32>,
    guild: Option<GuildId>,
    partition: Option<u64>,
    job: PhantomData<fn() -> J>,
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
    /// [`queue`](JobOptions::queue), or a bot with
    /// [shard-affine](Jobs::shard_affine) jobs another number of shards, a
    /// job from before is not found.
    ///
    /// When the new job is the one to keep, use [`replace`](Self::replace).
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
    /// [checkpoint](JobCtx::checkpoint). The new job may run beside it. So a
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
    pub fn replace(mut self, key: impl Into<String>) -> Self {
        self.unique = Some(key.into());
        self.replace = true;
        self
    }

    /// Gives this job `priority` instead of the job type's
    /// [`JobOptions::priority`].
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Runs the job on the process that runs `shard`, when the jobs are
    /// [shard-affine](Jobs::shard_affine); otherwise this does nothing.
    pub fn shard(mut self, shard: u32) -> Self {
        self.shard = Some(shard);
        self
    }

    /// Marks the job as work for `guild`: it is in the guild's
    /// [partition](Self::partition) (unless another one is set), and it
    /// runs on the process that runs the shard of `guild` when the jobs
    /// are [shard-affine](Jobs::shard_affine) and the client has started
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
    /// [counters](Jobs::counters) of this process do not count it.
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
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// A random number for jitter and worker names; no generator needed.
fn random(seed: impl std::hash::Hash) -> u64 {
    RandomState::new().hash_one(seed)
}

/// The saved form of a job: `{"k":"<name>","v":<version>,"a":<payload>}`,
/// JSON that management tools can read, where `v` is the payload's
/// [`JobHandler::VERSION`]. A job with a [partition](Schedule::partition)
/// carries it as `"p":<partition>` between `v` and `a`; jobs saved without
/// one (and by earlier versions) have no `p`. Names are checked by
/// [`valid_name`], so they need no escaping.
mod envelope {
    pub(super) fn encode(
        name: &str,
        version: u32,
        partition: Option<u64>,
        payload: &[u8],
    ) -> Vec<u8> {
        let head = match partition {
            Some(partition) => format!(r#"{{"k":"{name}","v":{version},"p":{partition},"a":"#),
            None => format!(r#"{{"k":"{name}","v":{version},"a":"#),
        };
        let mut bytes = Vec::with_capacity(head.len() + payload.len() + 1);
        bytes.extend_from_slice(head.as_bytes());
        bytes.extend_from_slice(payload);
        bytes.push(b'}');
        bytes
    }

    /// The name, payload version and payload of a saved job, `None` when
    /// it is not in the form [`encode`] writes.
    pub(super) fn decode(bytes: &mut [u8]) -> Option<(String, u32, &mut [u8])> {
        let (name, version, _, rest) = head(bytes)?;
        let name = name.to_owned();
        if version == 0 || rest.last() != Some(&b'}') {
            return None;
        }
        let start = bytes.len() - rest.len();
        let end = bytes.len() - 1;
        Some((name, version, &mut bytes[start..end]))
    }

    /// The partition of a saved job, `None` when it has none or is not in
    /// the form [`encode`] writes.
    pub(super) fn partition(bytes: &[u8]) -> Option<u64> {
        head(bytes).and_then(|(_, _, partition, _)| partition)
    }

    /// The name, payload version and partition of a saved job, and the
    /// bytes after `"a":`.
    fn head(bytes: &[u8]) -> Option<(&str, u32, Option<u64>, &[u8])> {
        let rest = bytes.strip_prefix(br#"{"k":""#)?;
        let end = rest.iter().position(|&b| b == b'"')?;
        let name = std::str::from_utf8(&rest[..end]).ok()?;
        let rest = rest[end..].strip_prefix(br#"","v":"#)?;
        let (version, rest) = number(rest)?;
        let version = u32::try_from(version).ok()?;
        let (partition, rest) = match rest.strip_prefix(br#","p":"#) {
            Some(rest) => {
                let (partition, rest) = number(rest)?;
                (Some(partition), rest)
            }
            None => (None, rest),
        };
        let rest = rest.strip_prefix(br#","a":"#)?;
        Some((name, version, partition, rest))
    }

    /// The decimal number at the start of `bytes`, and what follows it.
    fn number(bytes: &[u8]) -> Option<(u64, &[u8])> {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        let value = std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()?;
        Some((value, &bytes[digits..]))
    }
}

#[cfg(test)]
mod tests;
