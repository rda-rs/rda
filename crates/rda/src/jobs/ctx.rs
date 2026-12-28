//! [`JobCtx`]: what a running job knows about itself and can reach.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_http::client::Http;
use rda_model::json::{DeserializeOwned, Serialize};
#[cfg(not(target_arch = "wasm32"))]
use rda_rt::tokio::Cancellation;
#[cfg(target_arch = "wasm32")]
use rda_rt::wasm::Cancellation;
use rda_store::queue::ClaimedJob;

use super::{Interrupted, JobId, Jobs, MAX_PAYLOAD};
use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};
use crate::middleware::{Chain, OutgoingMiddleware, point};

/// The context of one run of a job: its ID and attempt, a stop signal,
/// the REST client and shared state, and checkpoints. The first parameter
/// of a [`job`](crate::job) function. Cheap to clone.
#[derive(Clone)]
pub struct JobCtx {
    inner: Arc<Inner>,
}

struct Inner {
    /// The claim the run started with: its ID, attempt and checkpoint.
    claim: ClaimedJob,
    /// The token of the claim the worker holds now. It changes when the
    /// worker claims the job again while this run is still going (after
    /// its claim lapsed), and checkpoints must use the current one.
    token: Arc<AtomicU64>,
    name: &'static str,
    max_attempts: u32,
    late_by: Duration,
    jobs: Jobs,
    stop: Cancellation,
    http: Http,
    states: States,
    /// The client's outgoing middleware, from `states`.
    outgoing: Option<Chain<point::Outgoing>>,
    #[cfg(not(target_arch = "wasm32"))]
    pacer: super::Pacer,
}

impl JobCtx {
    #[expect(
        clippy::too_many_arguments,
        reason = "one private constructor, called once by the worker"
    )]
    pub(super) fn new(
        claim: ClaimedJob,
        token: Arc<AtomicU64>,
        name: &'static str,
        max_attempts: u32,
        late_by: Duration,
        jobs: Jobs,
        stop: Cancellation,
        http: Http,
        states: States,
        #[cfg(not(target_arch = "wasm32"))] pacer: super::Pacer,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                claim,
                token,
                name,
                max_attempts,
                late_by,
                jobs,
                stop,
                http,
                outgoing: OutgoingMiddleware::from_states(&states),
                states,
                #[cfg(not(target_arch = "wasm32"))]
                pacer,
            }),
        }
    }

    /// The job's ID, the same on every attempt. Use it to make effects
    /// safe to repeat, for example as the key under which the job saves
    /// what it did. For messages there is
    /// [`idempotency_nonce`](Self::idempotency_nonce).
    pub fn id(&self) -> JobId {
        self.inner.claim.id
    }

    /// A [nonce](rda_http::builders::Reply::nonce) for a message this job
    /// sends, so that a job that runs again does not send it again.
    ///
    /// A job runs at least once: when the bot stops after the message was
    /// sent and before the job was marked as done, the job runs again. The
    /// nonce is the same on every attempt of this job, and Discord answers
    /// a second message with the same nonce with the first one.
    ///
    /// `step` names the message within the job: use another one for each
    /// message, since two messages with one nonce count as the same
    /// message. In a loop, put the number or the ID into it
    /// (`&format!("winner-{user_id}")`).
    ///
    /// Discord remembers nonces only for a few minutes. That covers a
    /// crash with a quick restart and the first retries; for a job that
    /// may run again later, also save a
    /// [`checkpoint`](Self::checkpoint) after sending.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::jobs::JobCtx;
    /// use rda::model::id::ChannelId;
    /// use rda::prelude::*;
    ///
    /// async fn remind(ctx: JobCtx, channel: ChannelId) -> rda::Result {
    ///     let reminder = Reply::new()
    ///         .content("Time to stretch!")
    ///         .nonce(ctx.idempotency_nonce("reminder"));
    ///     channel.send(&ctx, reminder).await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn idempotency_nonce(&self, step: &str) -> String {
        let claim = &self.inner.claim;
        job_nonce(claim.id, self.inner.name, &claim.payload, step)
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

    /// The job's priority.
    pub fn priority(&self) -> super::JobPriority {
        self.inner.claim.priority
    }

    /// How late the job was picked up: the time from the moment it became
    /// due (its run time or retry time, or when an earlier claim lapsed)
    /// to the moment this run's claim was made. Zero for a job picked up
    /// on time. Use it to adapt a late run ("sorry, this reminder is 2
    /// hours late"); the job's [`Misfire`](super::Misfire) policy decides
    /// whether a late job runs at all.
    pub fn late_by(&self) -> Duration {
        self.inner.late_by
    }

    /// Whether a failure now moves the job to the dead jobs instead of
    /// retrying it. A failure because Discord cannot be reached does not
    /// (see [outages](super#outages)), and some errors do so at any attempt,
    /// such as [`GiveUp`](super::GiveUp).
    pub fn is_last_attempt(&self) -> bool {
        self.attempt() >= self.max_attempts()
    }

    /// Completes when the run should stop because the worker is shutting
    /// down. A job that runs for long should wait on it (in a `select!`)
    /// or check [`is_stopping`](Self::is_stopping) between steps, save a
    /// [`checkpoint`](Self::checkpoint) and return
    /// `Err(ctx.interrupted())` ([`interrupted`](Self::interrupted)): the
    /// job is then put back on the queue without using up an attempt,
    /// and its next run continues from the checkpoint.
    ///
    /// Return `Ok(())` only when the job's work is done: `Ok` completes
    /// the job and removes it from the queue, checkpoint and all, even
    /// during a shutdown. Any other error during a shutdown also puts the
    /// job back without using up an attempt. A run still going after the
    /// worker's [grace period](super::Worker::shutdown_grace) is dropped
    /// and put back the same way.
    ///
    /// When the worker loses the job's claim (it was cancelled, or another
    /// worker took it over after this worker stopped renewing it), the run
    /// is signalled and then dropped at once: its result no longer counts.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{Job, JobCtx};
    /// use rda::prelude::*;
    ///
    /// /// Processes items one by one, saving the position after each.
    /// #[rda::job]
    /// async fn process(ctx: JobCtx, Job(items): Job<Vec<u64>>) -> Result {
    ///     let start: usize = ctx.saved()?.unwrap_or(0);
    ///     for (index, item) in items.iter().enumerate().skip(start) {
    ///         if ctx.is_stopping() {
    ///             ctx.checkpoint(&index).await?;
    ///             return Err(ctx.interrupted());
    ///         }
    ///         let _ = item; // ... work on the item ...
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = process;
    /// ```
    pub async fn stopping(&self) {
        self.inner.stop.cancelled().await;
    }

    /// Whether the run should stop; see [`stopping`](Self::stopping).
    pub fn is_stopping(&self) -> bool {
        self.inner.stop.is_cancelled()
    }

    /// Waits until the bot is ready: every shard this process runs is
    /// connected and its servers arrived, so the cache knows them. A job
    /// that was due while the bot was offline may start before that.
    /// Completes at once when the bot was ready before, also if a shard is
    /// offline now, and in a process without a gateway connection (a worker,
    /// or a [`Drain`](super::Drain)).
    ///
    /// The wait counts towards the job's
    /// [timeout](super::JobOptions::timeout).
    ///
    /// # Errors
    ///
    /// [`interrupted`](Self::interrupted) when the run should stop before
    /// the bot is ready: the job goes back on the queue.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub async fn ready(&self) -> Result<()> {
        tokio::select! {
            biased;
            () = self.stopping() => Err(self.interrupted()),
            () = crate::shards::ready_from(&self.inner.states) => Ok(()),
        }
    }

    /// The error to return from a run that stopped before its work was
    /// done and should continue later, usually after
    /// [`stopping`](Self::stopping) completed and a
    /// [`checkpoint`](Self::checkpoint) was saved.
    ///
    /// The job is put back on the queue without using up an attempt: at
    /// once when the worker is shutting down (another worker, or the next
    /// start, picks it up), otherwise after the job's
    /// [backoff](super::JobOptions::backoff), so a job that keeps
    /// interrupting itself does not spin. It is not logged as a failure.
    pub fn interrupted(&self) -> Error {
        Error::from(Interrupted)
    }

    /// The jobs, to enqueue follow-up work.
    pub fn jobs(&self) -> &Jobs {
        &self.inner.jobs
    }

    /// The REST client of the bot.
    ///
    /// Messages sent with it directly skip the client's outgoing
    /// middleware (and its `allowed_mentions` default), and the helpers
    /// called with it skip the permission preflight; pass the context
    /// itself to the helpers (`channel.send(&ctx, ..)`) to keep both.
    ///
    /// A job runs at [`Priority::Background`]: its requests yield to event
    /// handlers when they compete for the global rate limit, unless a
    /// request sets its own
    /// [`priority`](rda_http::request::Request::priority) (the pacer
    /// sends at `Bulk`). Tasks it spawns with `spawn` keep that default.
    ///
    /// [`Priority::Background`]: rda_http::client::Priority::Background
    pub fn http(&self) -> &Http {
        &self.inner.http
    }

    /// The pacer of this run, for bulk REST work: it sends requests with
    /// bulk priority, at most until the job's timeout, and adapts how many
    /// run at once on each route to Discord's rate limits. See [`Pacer`].
    ///
    /// Not on wasm32, where jobs run one at a time.
    ///
    /// [`Pacer`]: super::Pacer
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pacer(&self) -> &super::Pacer {
        &self.inner.pacer
    }

    /// The shared value of type `T` given to the client with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when no value of type `T` was provided.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<State<T>> {
        self.inner.states.get()
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it (see [`shards`](crate::shards)). Empty
    /// when no gateway client runs this job.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(self.states())
    }

    /// The time between a shard's last heartbeat and Discord's answer, the
    /// number a `/ping` command shows; the average of all shards of this
    /// process together. `None` until the first answer, within about 41
    /// seconds of connecting, and when no gateway client runs this job.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_from(self.states(), None)
    }

    /// Every command and subcommand the bot has, for a help text that a job
    /// posts: [`Ctx::commands`](crate::interaction::ctx::Ctx::commands) without
    /// a user, so names and descriptions are the ones without translation.
    /// Hidden and owner-only commands are included, marked as such. Empty when
    /// no client runs the job (a worker or [`Drain`](super::Drain) started by
    /// hand, and Cloudflare Workers).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Sends someone the list of commands.
    /// #[job]
    /// async fn welcome(ctx: JobCtx, Job(user): Job<UserId>) -> Result {
    ///     let names: Vec<String> = ctx
    ///         .commands()
    ///         .into_iter()
    ///         .filter(|command| !command.hidden && !command.owners_only)
    ///         .map(|command| command.name)
    ///         .collect();
    ///     user.send(&ctx, names.join(", ")).await?;
    ///     Ok(())
    /// }
    /// # let _ = welcome;
    /// ```
    pub fn commands(&self) -> Vec<crate::interaction::commands::CommandInfo> {
        crate::interaction::commands::commands_of(self.states(), None)
    }

    /// The renderer of persistent Views for `guild`, the server the message
    /// is sent to (`None` for a direct message), with the client's signer,
    /// store and jobs. Use it for a message with buttons that a job sends:
    /// they work for hours and after a restart. Clicks go to the View type,
    /// which the client needs to know
    /// ([`ClientBuilder::view`](crate::client::ClientBuilder::view)), and only
    /// work in `guild`.
    ///
    /// Unlike
    /// [`EventCtx::persistent_views`](crate::event::EventCtx::persistent_views)
    /// it is async: no event told the job the bot's application ID, so every
    /// call asks Discord for it. For several servers call it once and change
    /// the server with
    /// [`PersistentViews::guild`](crate::interaction::persistent::PersistentViews::guild).
    ///
    /// A View that takes its buttons away when it expires
    /// ([`REMOVE_ON_EXPIRY`](crate::interaction::persistent::PersistentView::REMOVE_ON_EXPIRY))
    /// also needs a call of
    /// [`expire_later`](crate::interaction::persistent::PersistentViews::expire_later)
    /// with the sent message.
    ///
    /// Not on wasm32, which has no persistent Views.
    ///
    /// # Errors
    ///
    /// The REST error when Discord cannot be asked, and an internal error when
    /// there is no custom ID signer
    /// ([`ClientBuilder::custom_id_signer`](crate::client::ClientBuilder::custom_id_signer)).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct Daily {
    ///     answers: u32,
    /// }
    ///
    /// #[view(persistent)]
    /// impl Daily {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(format!("How was your day? Answers: {}", self.answers));
    ///         ui.button("Good", Self::good);
    ///     }
    ///
    ///     #[action]
    ///     async fn good(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.answers += 1;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// /// Asks how the day was.
    /// #[job]
    /// async fn ask(ctx: JobCtx, Job(place): Job<(GuildId, ChannelId)>) -> Result {
    ///     let (guild, channel) = place;
    ///     let views = ctx.persistent_views(Some(guild)).await?;
    ///     // `None`: anyone may click.
    ///     let reply = views.render(&Daily { answers: 0 }, None).await?;
    ///     channel.send(&ctx, reply).await?;
    ///     Ok(())
    /// }
    /// # let _ = ask;
    /// ```
    // discord: developers/resources/application.mdx, "Get Current Application"
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub async fn persistent_views(
        &self,
        guild: Option<rda_model::id::GuildId>,
    ) -> Result<crate::interaction::persistent::PersistentViews> {
        let application = self.http().api().get_my_application().await?.id;
        crate::interaction::persistent::PersistentViews::from_parts(
            self.states(),
            application,
            guild,
        )
    }

    /// Waits for the first event of type `E` that `filter` accepts, for at
    /// most [`DEFAULT_WAIT`](crate::event::DEFAULT_WAIT) or the
    /// [`timeout`](crate::event::WaitFor::timeout) you set; `.await` gives
    /// `None` when the time runs out. It is
    /// [`EventCtx::wait_for`](crate::event::EventCtx::wait_for) for a job: the
    /// wait starts at the call, so call it before asking for an answer.
    ///
    /// Only events of the servers whose shards this process runs arrive, while
    /// a job runs in any process: a bot in several of them needs
    /// [shard affinity](super#shard-affinity) for this. A job adds no intents
    /// of its own: the client needs a handler for `E` or
    /// [`ClientBuilder::listen`](crate::client::ClientBuilder::listen).
    ///
    /// The wait takes the job's time and its place in the worker: the
    /// [timeout](super::JobOptions::timeout) counts, and a run that is
    /// repeated waits again. A stop does not end it, so select on
    /// [`stopping`](Self::stopping) beside a long one. To wait for hours, end
    /// the job and let the handler of the event go on instead.
    ///
    /// Not on wasm32, where no gateway connection brings events.
    ///
    /// # Errors
    ///
    /// At the `.await`: an internal error when no client runs the job (a
    /// worker or [`Drain`](super::Drain) started by hand gets no events), an
    /// error naming the missing intent when the client's intents deliver no
    /// `E`, and a capacity error when too many waits are open.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Asks a question and thanks whoever answers first.
    /// #[job]
    /// async fn ask(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
    ///     let answer = ctx
    ///         .wait_for(move |message: &MessageCreate| message.channel_id == channel)
    ///         .timeout(mins(2));
    ///     channel.send(&ctx, "What shall we play?").await?;
    ///     let answer = tokio::select! {
    ///         answer = answer => answer?,
    ///         () = ctx.stopping() => return Err(ctx.interrupted()),
    ///     };
    ///     if let Some(answer) = answer {
    ///         answer.reply("Good choice!").await?;
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = ask;
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn wait_for<E, F>(&self, filter: F) -> crate::event::WaitFor<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        if self.states().get::<crate::event::EventWaiters>().is_err() {
            return crate::event::WaitFor::failed(Error::internal(
                "this job is not run by a client, so no events arrive that it could wait for; \
                 let the client run it",
            ));
        }
        crate::event::wait_for(self.states(), filter)
    }

    /// Collects every event of type `E` that `filter` accepts until a limit
    /// is reached: [`max`](crate::event::Collect::max) events, the
    /// [`timeout`](crate::event::Collect::timeout) (default
    /// [`DEFAULT_WAIT`](crate::event::DEFAULT_WAIT)) or an
    /// [`idle`](crate::event::Collect::idle) gap. It is
    /// [`EventCtx::collect`](crate::event::EventCtx::collect) for a job;
    /// what [`wait_for`](Self::wait_for) says about processes, time and
    /// stopping is true here too.
    ///
    /// # Errors
    ///
    /// At the `.await` (or [`stream`](crate::event::Collect::stream)), as for
    /// [`wait_for`](Self::wait_for).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Counts the reactions of a message for a minute.
    /// #[job]
    /// async fn count_votes(ctx: JobCtx, Job(poll): Job<MessageId>) -> Result {
    ///     let votes = ctx
    ///         .collect(move |reaction: &ReactionAdd| reaction.message_id == poll)
    ///         .timeout(mins(1))
    ///         .await?;
    ///     println!("{} votes", votes.len());
    ///     Ok(())
    /// }
    /// # let _ = count_votes;
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn collect<E, F>(&self, filter: F) -> crate::event::Collect<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        crate::event::collect(self.states(), filter)
    }

    /// The shared values the run was given.
    pub(crate) fn states(&self) -> &States {
        &self.inner.states
    }

    /// The signal that stops the run.
    pub(crate) fn stop(&self) -> &Cancellation {
        &self.inner.stop
    }

    /// Saves `progress`, so a later attempt of this job can continue
    /// from it with [`saved`](Self::saved) instead of starting over. Its
    /// JSON form may be at most [`MAX_PAYLOAD`](super::MAX_PAYLOAD)
    /// bytes: save a position or a reference, not the data itself.
    ///
    /// # Errors
    ///
    /// An error when `progress` cannot be serialized or is larger than
    /// [`MAX_PAYLOAD`](super::MAX_PAYLOAD) (nothing is saved then),
    /// the store's error, or a conflict when another worker has taken
    /// the job over (then stop: this run's results no longer count).
    pub async fn checkpoint<T: Serialize>(&self, progress: &T) -> Result<()> {
        self.checkpoint_bytes(rda_model::json::to_vec(progress)?)
            .await
    }

    /// Saves `bytes` as the checkpoint; see [`checkpoint`](Self::checkpoint).
    pub(super) async fn checkpoint_bytes(&self, bytes: Vec<u8>) -> Result<()> {
        if bytes.len() > MAX_PAYLOAD {
            return Err(Error::internal(format!(
                "the checkpoint of job `{}` is {} bytes, more than the {MAX_PAYLOAD} allowed; \
                 save a position or a reference to data kept elsewhere",
                self.inner.name,
                bytes.len()
            )));
        }
        let mut claim = self.inner.claim.clone();
        claim.claim = self.inner.token.load(Ordering::Acquire);
        self.inner
            .jobs
            .store()
            .queues()
            .checkpoint(&claim, bytes)
            .await?;
        Ok(())
    }

    /// The progress saved by the last [`checkpoint`](Self::checkpoint)
    /// before this attempt started, or `None` if there was none.
    ///
    /// # Errors
    ///
    /// An error when the saved progress does not parse as `T`, because
    /// another version of the job saved it as another type. The checkpoint
    /// stays, so every attempt fails the same way until the job is dead;
    /// [`Jobs::restart_dead`](super::Jobs::restart_dead) then starts it over
    /// without the checkpoint. Read such a checkpoint as an enum of both
    /// forms (`#[serde(untagged)]`) to go on from it instead.
    pub fn saved<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        let Some(saved) = self.saved_bytes() else {
            return Ok(None);
        };
        let mut bytes = saved.to_vec();
        rda_model::json::from_slice(&mut bytes)
            .map(Some)
            .map_err(|error| self.unreadable_checkpoint(Error::internal(error.message())))
    }

    /// `error`, which came from reading the checkpoint, saying so.
    pub(super) fn unreadable_checkpoint(&self, error: Error) -> Error {
        error.context(format!(
            "the checkpoint of job `{}` was saved as another type; once the job is dead, \
             `Jobs::restart_dead` starts it over without the checkpoint",
            self.inner.name
        ))
    }

    /// The bytes of the checkpoint this attempt started with.
    pub(super) fn saved_bytes(&self) -> Option<&[u8]> {
        self.inner.claim.checkpoint.as_deref()
    }
}

impl JobCtx {
    /// The run's stop signal and the shared values, for work that runs as
    /// a job but presents another context (a cluster task's occurrence).
    pub(crate) fn parts(&self) -> (Cancellation, States) {
        (self.inner.stop.clone(), self.inner.states.clone())
    }
}

/// Lets a job reach Discord through the message helpers
/// (`channel.send(&ctx, ..)`, see [`ext`](crate::ext)), as handler contexts
/// do. Messages sent or edited this way pass the client's
/// [outgoing middleware](crate::middleware::point::Outgoing) first, and
/// the helpers run the client's permission preflight when it is on. A
/// worker or [`Drain`](super::Drain) started by hand has neither.
impl crate::ext::AsHttp for JobCtx {
    fn as_http(&self) -> &Http {
        &self.inner.http
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.inner.outgoing.as_ref()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        self.inner
            .states
            .get::<crate::helpers::preflight::Preflighter>()
            .ok()
            .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
    }
}

impl fmt::Debug for JobCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobCtx")
            .field("id", &self.id())
            .field("name", &self.name())
            .field("attempt", &self.attempt())
            .field("max_attempts", &self.max_attempts())
            .field("late_by", &self.late_by())
            .finish_non_exhaustive()
    }
}

/// The nonce of the message `step` of a job: the job's ID and a hash of
/// what makes the message another one. The job's name and payload are part
/// of it because IDs start again in a new store. At most 25 characters, as
/// Discord allows: 13 for the largest ID, a dash and 11 of the hash.
fn job_nonce(id: JobId, name: &str, payload: &[u8], step: &str) -> String {
    /// FNV-1a: small, and the same in every version of the program, which
    /// the standard library's hasher does not promise.
    fn hash(parts: [&[u8]; 3]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for part in parts {
            let length = (part.len() as u64).to_le_bytes();
            for byte in length.iter().chain(part) {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }
    fn base36(mut number: u64, digits: usize) -> String {
        const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut text = Vec::new();
        while number > 0 && text.len() < digits {
            text.push(char::from(DIGITS[(number % 36) as usize]));
            number /= 36;
        }
        text.iter().rev().collect()
    }
    let hash = hash([name.as_bytes(), payload, step.as_bytes()]);
    format!("{}-{}", base36(id.0, 13), base36(hash, 11))
}

#[cfg(test)]
mod nonce_tests {
    use rda_http::builders::MAX_NONCE_CHARS;

    use super::*;

    #[test]
    fn a_nonce_is_stable_short_and_another_one_for_every_message() {
        let nonce =
            |id, name, payload: &str, step| job_nonce(JobId(id), name, payload.as_bytes(), step);
        let first = nonce(7, "remind", "{}", "start");
        // Written out: an update of the bot must not change it.
        assert_eq!(first, "7-dfbohtmoshb");
        for other in [
            nonce(8, "remind", "{}", "start"),
            nonce(7, "raffle", "{}", "start"),
            nonce(7, "remind", "[]", "start"),
            nonce(7, "remind", "{}", "end"),
            nonce(7, "remind{", "}", "start"),
        ] {
            assert_ne!(first, other);
        }
        let longest = nonce(u64::MAX, "remind", "{}", "start");
        assert!(longest.len() <= MAX_NONCE_CHARS, "{longest}");
    }
}
