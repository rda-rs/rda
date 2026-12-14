//! [`JobCtx`]: what a running job knows about itself and can reach.

use std::fmt;
use std::sync::Arc;

use rda_http::client::Http;
use rda_model::json::{DeserializeOwned, Serialize};
use rda_rt::tokio::Cancellation;
use rda_store::queue::ClaimedJob;

use super::{JobId, Jobs};
use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};

/// The context of one run of a job: its ID and attempt, a stop signal,
/// the REST client and shared state, and checkpoints. The first parameter
/// of a [`job`](crate::job) function. Cheap to clone.
#[derive(Clone)]
pub struct JobCtx {
    inner: Arc<Inner>,
}

struct Inner {
    claim: ClaimedJob,
    name: &'static str,
    max_attempts: u32,
    jobs: Jobs,
    stop: Cancellation,
    http: Option<Http>,
    states: States,
}

impl JobCtx {
    pub(super) fn new(
        claim: ClaimedJob,
        name: &'static str,
        max_attempts: u32,
        jobs: Jobs,
        stop: Cancellation,
        http: Option<Http>,
        states: States,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                claim,
                name,
                max_attempts,
                jobs,
                stop,
                http,
                states,
            }),
        }
    }

    /// The job's ID, the same on every attempt. Use it to make effects
    /// safe to repeat (for example as part of a message nonce).
    pub fn id(&self) -> JobId {
        self.inner.claim.id
    }

    /// The job's name ([`JobHandler::NAME`](super::JobHandler::NAME)).
    pub fn name(&self) -> &'static str {
        self.inner.name
    }

    /// Which attempt this is, from 1.
    pub fn attempt(&self) -> u32 {
        self.inner.claim.attempt
    }

    /// How many attempts the job gets
    /// ([`JobOptions::max_attempts`](super::JobOptions::max_attempts)).
    pub fn max_attempts(&self) -> u32 {
        self.inner.max_attempts
    }

    /// Whether a failure now drops the job instead of retrying it.
    pub fn is_last_attempt(&self) -> bool {
        self.attempt() >= self.max_attempts()
    }

    /// Completes when the run should stop: the worker is shutting down,
    /// or another worker took the job over. A job that runs for long
    /// should wait on it (in a `select!`) or check
    /// [`is_stopping`](Self::is_stopping) between steps, save a
    /// [`checkpoint`](Self::checkpoint) and return. A run still going
    /// after the worker's grace period is dropped and retried later
    /// without losing an attempt.
    pub async fn stopping(&self) {
        self.inner.stop.cancelled().await;
    }

    /// Whether the run should stop; see [`stopping`](Self::stopping).
    pub fn is_stopping(&self) -> bool {
        self.inner.stop.is_cancelled()
    }

    /// The jobs, to enqueue follow-up work.
    pub fn jobs(&self) -> &Jobs {
        &self.inner.jobs
    }

    /// The REST client of the bot.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the worker was started without one
    /// (a standalone [`Worker`](super::Worker) without
    /// [`http`](super::Worker::http)).
    pub fn http(&self) -> Result<&Http> {
        self.inner.http.as_ref().ok_or_else(|| {
            Error::internal(
                "this job worker has no REST client; give it one with `Worker::http` \
                 or let the client run the jobs",
            )
        })
    }

    /// The shared value of type `T` given to the client with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when no value of type `T` was provided.
    pub fn state<T: Send + Sync + 'static>(&self) -> Result<State<T>> {
        self.inner.states.get()
    }

    /// Saves `progress`, so a later attempt of this job can continue
    /// from it with [`saved`](Self::saved) instead of starting over.
    ///
    /// # Errors
    ///
    /// An error when `progress` cannot be serialized, the store's error,
    /// or a conflict when another worker has taken the job over (then
    /// stop: this run's results no longer count).
    pub async fn checkpoint<T: Serialize>(&self, progress: &T) -> Result<()> {
        let bytes = rda_model::json::to_vec(progress)?;
        self.inner
            .jobs
            .store()
            .queues()
            .checkpoint(&self.inner.claim, bytes)
            .await?;
        Ok(())
    }

    /// The progress saved by the last [`checkpoint`](Self::checkpoint)
    /// before this attempt started, or `None` if there was none.
    ///
    /// # Errors
    ///
    /// An error when the saved progress does not parse as `T`.
    pub fn saved<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        let Some(saved) = &self.inner.claim.checkpoint else {
            return Ok(None);
        };
        let mut bytes = saved.clone();
        Ok(Some(rda_model::json::from_slice(&mut bytes)?))
    }
}

impl fmt::Debug for JobCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobCtx")
            .field("id", &self.id())
            .field("name", &self.name())
            .field("attempt", &self.attempt())
            .field("max_attempts", &self.max_attempts())
            .finish_non_exhaustive()
    }
}
