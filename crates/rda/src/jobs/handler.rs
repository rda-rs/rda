//! What handles a kind of job, and how it is registered.

use std::collections::HashMap;
use std::fmt::{self};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_http::client::Priority;
use rda_model::json::{DeserializeOwned, Serialize};

use super::ctx::JobCtx;
use super::{JobOptions, Jobs};
use crate::error::{Error, Result};
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use crate::tasks::TaskOccurrences;
use crate::unwind::late_panic;

/// A typed job: what runs, with which payload, under which name. Usually
/// written by the [`job`](crate::job) attribute; see the
/// [module docs](super).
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
    /// [unique](super::Schedule::unique) key, so a job saved under the old name
    /// does not hold back one of the new name, and [`JobFilter::name`].
    /// An older build that knows only the old name leaves the jobs saved
    /// under the new one alone.
    ///
    /// [`JobFilter::name`]: super::JobFilter::name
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

/// A registered job with its payload type erased.
pub(super) trait Erased: Send + Sync {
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
pub(super) fn insert(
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
