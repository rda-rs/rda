//! Durable jobs on Cloudflare Workers: the queue lives in a Durable Object
//! that runs the due jobs from its alarm.

use std::future::ready;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_store::StoreError;
use rda_store::kv::{Expect, Kv, KvEntry};
use rda_store::lease::{Lease, LeaseStore};
use rda_store::queue::{
    ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueStats, QueueStore, Retry,
};
use rda_store::tables::TableStore;
use worker::js_sys;
use worker::wasm_bindgen::JsValue;

use super::sql::SqlTables;
use crate::durable::queue_wire::{Call, Reply, decode_reply, encode_reply, execute};
use crate::error::Result;
use crate::jobs::{Drain, Jobs};
use crate::store::Store;
use crate::sync::SystemClock;

/// The name of the one job queue object of a namespace.
const OBJECT_NAME: &str = "rda-jobs";

/// The URL of requests to the job queue object; only its path matters.
const QUEUE_URL: &str = "https://rda-jobs.internal/queue";

/// How soon a crashed alarm is looked at again: the alarm sets this
/// before it runs jobs and replaces it when it ends.
const SAFETY_ALARM: Duration = Duration::from_secs(60);

/// A [`Store`] whose job queue is the [`JobQueue`] Durable Object bound as
/// `binding` in `wrangler.toml`: give it to [`Jobs::new`] in the Worker's
/// `fetch` handler, register the same job types as the object does, and
/// enqueue from interaction handlers as in a gateway bot. See
/// [durable jobs](super#durable-jobs).
///
/// Each enqueue (and each management call such as [`Jobs::list`] or
/// [`Jobs::retry_dead`]) is one request to the object. Jobs do not run in
/// the Worker; they run in the object, which wakes itself when they are
/// due. The store's key-value and lease parts are not available through
/// it: their calls fail with an `Unavailable` error.
///
/// # Errors
///
/// A [`worker::Error`] when the Worker has no Durable Object binding of
/// that name.
pub fn job_store(env: &worker::Env, binding: &str) -> worker::Result<Store> {
    let stub = env.durable_object(binding)?.get_by_name(OBJECT_NAME)?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    Ok(Store::new(RemoteQueue { stub }, clock))
}

/// The Worker's side of the job queue: each call is a request to the
/// object.
struct RemoteQueue {
    stub: worker::Stub,
}

impl RemoteQueue {
    async fn call(&self, call: Call) -> std::result::Result<Reply, StoreError> {
        let body = js_sys::Uint8Array::from(call.encode().as_slice());
        let mut init = worker::RequestInit::new();
        init.with_method(worker::Method::Post)
            .with_body(Some(JsValue::from(body)));
        let request = worker::Request::new_with_init(QUEUE_URL, &init).map_err(unreachable)?;
        let mut response = self
            .stub
            .fetch_with_request(request)
            .await
            .map_err(unreachable)?;
        let bytes = response.bytes().await.map_err(unreachable)?;
        if response.status_code() != 200 {
            return Err(StoreError::unavailable(format!(
                "the job queue Durable Object answered {}: {}",
                response.status_code(),
                String::from_utf8_lossy(&bytes)
            )));
        }
        decode_reply(&bytes)
    }

    fn ask<'a, T: 'a>(
        &'a self,
        call: Call,
        read: impl FnOnce(Reply) -> Option<T> + 'a,
    ) -> BoxFuture<'a, std::result::Result<T, StoreError>> {
        Box::pin(async move {
            let reply = self.call(call).await?;
            read(reply).ok_or_else(|| {
                StoreError::corrupt("the job queue Durable Object gave an answer of another call")
            })
        })
    }
}

/// A failed request to the object as a store error.
fn unreachable(error: worker::Error) -> StoreError {
    StoreError::unavailable(format!("the job queue Durable Object: {error}"))
}

/// The error of the store parts the remote queue does not offer.
fn not_offered<'a, T: 'a>() -> BoxFuture<'a, std::result::Result<T, StoreError>> {
    Box::pin(ready(Err(StoreError::unavailable(
        "the store of `rda::workers::job_store` holds jobs only; it has no key-value or lease \
         storage",
    ))))
}

/// The error of the queue calls that only the object makes.
fn inside_only<'a, T: 'a>() -> BoxFuture<'a, std::result::Result<T, StoreError>> {
    Box::pin(ready(Err(StoreError::unavailable(
        "jobs are claimed and run inside the job queue Durable Object, not in the Worker",
    ))))
}

impl Kv for RemoteQueue {
    fn now(&self) -> BoxFuture<'_, std::result::Result<Wall, StoreError>> {
        not_offered()
    }

    fn get<'a>(
        &'a self,
        _key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<KvEntry>, StoreError>> {
        not_offered()
    }

    fn put<'a>(
        &'a self,
        _key: &'a str,
        _value: Vec<u8>,
        _ttl: Option<Duration>,
        _expect: Expect,
    ) -> BoxFuture<'a, std::result::Result<u64, StoreError>> {
        not_offered()
    }

    fn delete<'a>(
        &'a self,
        _key: &'a str,
        _expect: Expect,
    ) -> BoxFuture<'a, std::result::Result<bool, StoreError>> {
        not_offered()
    }
}

impl LeaseStore for RemoteQueue {
    fn acquire<'a>(
        &'a self,
        _key: &'a str,
        _owner: &'a str,
        _ttl: Duration,
    ) -> BoxFuture<'a, std::result::Result<Option<Lease>, StoreError>> {
        not_offered()
    }

    fn renew<'a>(
        &'a self,
        _lease: &'a Lease,
        _ttl: Duration,
    ) -> BoxFuture<'a, std::result::Result<Lease, StoreError>> {
        not_offered()
    }

    fn release<'a>(
        &'a self,
        _lease: &'a Lease,
    ) -> BoxFuture<'a, std::result::Result<(), StoreError>> {
        not_offered()
    }

    fn current<'a>(
        &'a self,
        _key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Lease>, StoreError>> {
        not_offered()
    }
}

impl QueueStore for RemoteQueue {
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, std::result::Result<Enqueued, StoreError>> {
        self.ask(Call::Enqueue(queue.into(), job), |reply| match reply {
            Reply::Enqueued(enqueued) => Some(enqueued),
            _ => None,
        })
    }

    fn find_unique<'a>(
        &'a self,
        queue: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<JobId>, StoreError>> {
        let call = Call::FindUnique(queue.into(), key.into());
        self.ask(call, |reply| match reply {
            Reply::Found(id) => Some(id),
            _ => None,
        })
    }

    fn replace<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, std::result::Result<Enqueued, StoreError>> {
        self.ask(Call::Replace(queue.into(), job), |reply| match reply {
            Reply::Enqueued(enqueued) => Some(enqueued),
            _ => None,
        })
    }

    fn claim<'a>(
        &'a self,
        _queue: &'a str,
        _worker: &'a str,
        _max: usize,
        _visibility: Duration,
    ) -> BoxFuture<'a, std::result::Result<Vec<ClaimedJob>, StoreError>> {
        inside_only()
    }

    fn heartbeat<'a>(
        &'a self,
        _job: &'a ClaimedJob,
        _visibility: Duration,
    ) -> BoxFuture<'a, std::result::Result<Wall, StoreError>> {
        inside_only()
    }

    fn checkpoint<'a>(
        &'a self,
        _job: &'a ClaimedJob,
        _data: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<(), StoreError>> {
        inside_only()
    }

    fn complete<'a>(
        &'a self,
        _job: &'a ClaimedJob,
    ) -> BoxFuture<'a, std::result::Result<(), StoreError>> {
        inside_only()
    }

    fn release<'a>(
        &'a self,
        _job: &'a ClaimedJob,
        _retry: Retry,
    ) -> BoxFuture<'a, std::result::Result<(), StoreError>> {
        inside_only()
    }

    fn remove<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, std::result::Result<bool, StoreError>> {
        self.ask(Call::Remove(queue.into(), id), flag)
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, std::result::Result<Vec<JobInfo>, StoreError>> {
        self.list_after(queue, None, limit)
    }

    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, std::result::Result<Vec<JobInfo>, StoreError>> {
        let call = Call::List(queue.into(), after, page(limit));
        self.ask(call, |reply| match reply {
            Reply::Jobs(jobs) => Some(jobs),
            _ => None,
        })
    }

    fn next_due<'a>(
        &'a self,
        queue: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Wall>, StoreError>> {
        self.ask(Call::NextDue(queue.into()), |reply| match reply {
            Reply::Due(due) => Some(due),
            _ => None,
        })
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, std::result::Result<Vec<DeadJob>, StoreError>> {
        self.dead_after(queue, None, limit)
    }

    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, std::result::Result<Vec<DeadJob>, StoreError>> {
        let call = Call::Dead(queue.into(), after, page(limit));
        self.ask(call, |reply| match reply {
            Reply::Dead(jobs) => Some(jobs),
            _ => None,
        })
    }

    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, std::result::Result<Option<Enqueued>, StoreError>> {
        self.ask(Call::RetryDead(queue.into(), id, at), |reply| match reply {
            Reply::Retried(retried) => Some(retried),
            _ => None,
        })
    }

    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, std::result::Result<bool, StoreError>> {
        self.ask(Call::ForgetDeadCheckpoint(queue.into(), id), flag)
    }

    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, std::result::Result<bool, StoreError>> {
        self.ask(Call::DeleteDead(queue.into(), id), flag)
    }

    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, std::result::Result<u64, StoreError>> {
        self.ask(Call::PurgeDead(queue.into(), before), |reply| match reply {
            Reply::Count(count) => Some(count),
            _ => None,
        })
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, std::result::Result<QueueStats, StoreError>> {
        self.ask(Call::Stats(queue.into(), now), |reply| match reply {
            Reply::Stats(stats) => Some(stats),
            _ => None,
        })
    }
}

fn flag(reply: Reply) -> Option<bool> {
    match reply {
        Reply::Flag(flag) => Some(flag),
        _ => None,
    }
}

/// A page size for the wire: listings ask for `usize::MAX` to mean all.
fn page(limit: usize) -> u32 {
    u32::try_from(limit).unwrap_or(u32::MAX)
}

/// The job queue Durable Object: keeps the jobs of [`job_store`] in the
/// object's SQLite storage and runs them from the object's alarm. See
/// [durable jobs](super#durable-jobs).
///
/// A Durable Object class must be declared in your crate with the
/// `worker` crate's `#[durable_object]` attribute; wrap a `JobQueue` in
/// it and forward `fetch` and `alarm`:
///
/// ```ignore
/// use worker::wasm_bindgen; // `#[durable_object]` names it
/// use worker::{DurableObject, Env, Request, Response, State, durable_object};
///
/// #[durable_object]
/// pub struct BotJobs(rda::workers::JobQueue);
///
/// impl DurableObject for BotJobs {
///     fn new(state: State, env: Env) -> Self {
///         Self(rda::workers::JobQueue::new(state, env, |jobs, _env| Ok(jobs.register(remind))))
///     }
///
///     async fn fetch(&self, request: Request) -> worker::Result<Response> {
///         self.0.fetch(request).await
///     }
///
///     async fn alarm(&self) -> worker::Result<Response> {
///         self.0.alarm().await
///     }
/// }
/// ```
///
/// # How jobs run
///
/// Every request from [`job_store`] is one store call on the object's
/// storage. After a call that adds or revives a job, the object moves its
/// alarm to the earliest due job. The alarm runs a [`Drain`]: due jobs,
/// one after the other, with the retries, backoff and dead set of every
/// RDA job (at least once: make jobs safe to repeat), at most
/// [`max_jobs`](Self::max_jobs) of them or for
/// [`time_budget`](Self::time_budget), then sets the alarm to the next due
/// job, at once when more are due. Before it runs jobs it sets the alarm a
/// minute ahead, so an invocation that is cut off is picked up again.
///
/// Jobs reach Discord with the REST client built from the bot token in
/// the [`TOKEN_SECRET`](super::TOKEN_SECRET) secret ([`JobCtx::http`]);
/// without the secret the object does not start and every request and
/// alarm fails with an error naming the missing secret.
///
/// [`JobCtx::http`]: crate::jobs::JobCtx::http
pub struct JobQueue {
    state: worker::State,
    inner: std::result::Result<Inner, String>,
}

struct Inner {
    store: TableStore<SqlTables>,
    jobs: Jobs,
    http: Http,
    /// The shared values and limits given to each alarm's drain.
    settings: Vec<Box<dyn Fn(Drain) -> Drain>>,
}

impl std::fmt::Debug for JobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobQueue")
            .field("ready", &self.inner.is_ok())
            .finish_non_exhaustive()
    }
}

impl JobQueue {
    /// The job queue of the object with `state`, with the job types
    /// `setup` registers on the [`Jobs`] it gets (bound to the object's
    /// storage). Register the same types as the Worker does.
    ///
    /// A setup error (the closure's, or storage that cannot be opened) is
    /// logged and answered to every request and alarm, since a Durable
    /// Object constructor cannot fail.
    pub fn new<F>(state: worker::State, env: worker::Env, setup: F) -> Self
    where
        F: FnOnce(Jobs, &worker::Env) -> Result<Jobs>,
    {
        let inner = Self::start(&state, &env, setup).map_err(|error| {
            super::setup_failed("the job queue Durable Object", &error);
            error.to_string()
        });
        Self { state, inner }
    }

    fn start<F>(state: &worker::State, env: &worker::Env, setup: F) -> Result<Inner>
    where
        F: FnOnce(Jobs, &worker::Env) -> Result<Jobs>,
    {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let tables = SqlTables::new(state.storage().sql())?;
        let store = TableStore::open(tables, Arc::clone(&clock))?;
        let jobs = setup(
            Jobs::new(Store::new(store.clone(), Arc::clone(&clock))),
            env,
        )?;
        let http = super::http_client(env, clock)?;
        Ok(Inner {
            store,
            jobs,
            http,
            settings: Vec::new(),
        })
    }

    /// Adds `value` to the shared values jobs reach with
    /// [`JobCtx::state`](crate::jobs::JobCtx::state).
    #[must_use]
    pub fn state<T: Clone + 'static>(mut self, value: T) -> Self {
        if let Ok(inner) = &mut self.inner {
            inner
                .settings
                .push(Box::new(move |drain: Drain| drain.state(value.clone())));
        }
        self
    }

    /// The most jobs one alarm runs (default 50); more due jobs run in the
    /// next alarm, set at once.
    #[must_use]
    pub fn max_jobs(self, jobs: usize) -> Self {
        self.limits(move |drain| drain.max_jobs(jobs))
    }

    /// How long one alarm starts new jobs (default 30 seconds); see
    /// [`Drain::time_budget`].
    #[must_use]
    pub fn time_budget(self, budget: Duration) -> Self {
        self.limits(move |drain| drain.time_budget(budget))
    }

    fn limits(mut self, set: impl Fn(Drain) -> Drain + 'static) -> Self {
        if let Ok(inner) = &mut self.inner {
            inner.settings.push(Box::new(set));
        }
        self
    }

    fn inner(&self) -> worker::Result<&Inner> {
        self.inner.as_ref().map_err(|error| {
            worker::Error::RustError(format!("the job queue is not set up: {error}"))
        })
    }

    /// Answers a request of [`job_store`]: forward the object's `fetch`
    /// here.
    ///
    /// # Errors
    ///
    /// A [`worker::Error`] when the object is not set up, the request body
    /// cannot be read or the alarm cannot be set. A store error of the
    /// call itself is answered to the Worker, which returns it from its
    /// store call.
    pub async fn fetch(&self, mut request: worker::Request) -> worker::Result<worker::Response> {
        let inner = self.inner()?;
        let body = request.bytes().await?;
        let call = match Call::decode(&body) {
            Ok(call) => call,
            Err(error) => return worker::Response::error(error.to_string(), 400),
        };
        let queue = call.queue().to_owned();
        let wakes = call.adds_job();
        let reply = execute(&inner.store, call).await;
        if wakes && reply.is_ok() {
            self.wake(inner, &queue).await?;
        }
        worker::Response::from_bytes(encode_reply(&reply))
    }

    /// Runs the due jobs and sets the next alarm: forward the object's
    /// `alarm` here.
    ///
    /// # Errors
    ///
    /// A [`worker::Error`] when the object is not set up or the alarm
    /// cannot be set. A store error while running jobs is logged and the
    /// alarm set again soon.
    pub async fn alarm(&self) -> worker::Result<worker::Response> {
        let inner = self.inner()?;
        let storage = self.state.storage();
        storage.set_alarm(SAFETY_ALARM).await?;
        let mut drain = inner.jobs.drain(inner.http.clone());
        for set in &inner.settings {
            drain = set(drain);
        }
        match drain.run().await {
            Ok(report) if report.more => storage.set_alarm(0_i64).await?,
            // The drain read the next due time itself: a store error there
            // fails the run and leaves the safety alarm set.
            Ok(report) => match report.next_due {
                Some(due) => storage.set_alarm(at(due.to_wall())).await?,
                None => storage.delete_alarm().await?,
            },
            Err(error) => {
                tracing::warn!(%error, "running due jobs failed; trying again in a minute");
            }
        }
        worker::Response::empty()
    }

    /// Moves the alarm to the earliest due job when that is sooner.
    async fn wake(&self, inner: &Inner, queue: &str) -> worker::Result<()> {
        let storage = self.state.storage();
        let due = match self.next_due(inner, Some(queue)).await {
            Ok(Some(due)) => due,
            Ok(None) => return Ok(()),
            Err(error) => {
                // Unknown when the job is due: make sure an alarm comes,
                // which then reads it again.
                tracing::warn!(%error, queue, "could not read the next due job; checking again in a minute");
                if storage.get_alarm().await?.is_none() {
                    storage.set_alarm(SAFETY_ALARM).await?;
                }
                return Ok(());
            }
        };
        let current = storage.get_alarm().await?;
        if current.is_none_or(|current| current > due.as_unix_millis()) {
            storage.set_alarm(at(due)).await?;
        }
        Ok(())
    }

    /// The earliest due time of the registered queues and `extra`.
    async fn next_due(
        &self,
        inner: &Inner,
        extra: Option<&str>,
    ) -> Result<Option<Wall>, rda_store::StoreError> {
        let mut queues = inner.jobs.store_queues(None);
        queues.extend(extra.map(str::to_owned));
        let mut next: Option<Wall> = None;
        for queue in &queues {
            if let Some(due) = inner.store.next_due(queue).await? {
                next = Some(next.map_or(due, |next| next.min(due)));
            }
        }
        Ok(next)
    }
}

/// The alarm time for `due`.
fn at(due: Wall) -> worker::ScheduledTime {
    #[allow(clippy::cast_precision_loss)]
    let millis = due.as_unix_millis() as f64;
    worker::ScheduledTime::new(js_sys::Date::new(&JsValue::from_f64(millis)))
}
