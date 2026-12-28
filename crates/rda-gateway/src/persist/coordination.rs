//! What one process decides while a bot whose shards run in several
//! processes moves to a new shard generation.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! [`Coordination`] holds the decisions and does no I/O: it is told what
//! happened (a [`GenerationStep`], a shard closed with 4011, the end of a
//! request) and answers with the [`Action`] to carry out, and it says which
//! generation the process should run next to its serving one. The owner of
//! the shards, a client or a proxy, starts and stops them. [`Coordinator`]
//! adds the record in the shared store.

use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_rt::tokio::Cancellation;
use rda_store::StoreError;
use rda_store::generation::{GenerationRecord, GenerationStore};

use super::generation::{
    DEFAULT_CUTOVER_GRACE, GenerationStep, GenerationSteps, GenerationWatch, next_total,
    preparation_lead, rescale,
};
use crate::rest::GatewayRest;
use crate::shard::close::FatalReason;
use crate::shard::identify::SessionStartGate;
use crate::shard::overlap::{DEFAULT_OVERLAP_WINDOW, Overlap};

/// How long a failed request for a new generation waits before trying
/// again.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// The shards `start..end` of `total` that one process runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::exhaustive_structs)]
pub struct ShardSlice {
    /// The first shard.
    pub start: u32,
    /// The shard after the last one.
    pub end: u32,
    /// The bot's shard count.
    pub total: u32,
}

impl ShardSlice {
    /// The part of a generation of `total` shards that a process configured
    /// with this slice runs. `None` when it runs none.
    ///
    /// Not rounded to identify buckets: the processes share an identify
    /// queue, which paces each bucket whatever the slices are.
    pub fn scaled(self, total: u32) -> Option<Self> {
        if total == self.total {
            return Some(self);
        }
        let (start, end) = rescale(self.start, self.end, self.total, total, 1)?;
        Some(Self { start, end, total })
    }
}

/// What the owner of the shards has to do now; see [`Coordination`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::exhaustive_enums)]
pub enum Action {
    /// Nothing.
    None,
    /// Ask for the next generation with [`Coordinator::ask`], and tell
    /// [`Coordination::asked`] when that ended.
    Ask,
    /// Give up `generation` in the record with [`Coordinator::give_up`]:
    /// Discord wants more shards than it has.
    GiveUp {
        /// The generation's number.
        generation: u64,
    },
    /// `generation` was given up: stop this process's part of it.
    Discard {
        /// The generation's number.
        generation: u64,
        /// Whether to ask for another one, as for [`Ask`](Self::Ask).
        ask: bool,
    },
    /// The bot moved on without this process, which has to stop.
    LeftBehind {
        /// The generation this process serves.
        serving: u64,
        /// The generation the record shows.
        now: u64,
    },
}

/// A generation's number and shard count.
type Numbered = (u64, u32);

/// The state of one process between two shard generations.
#[derive(Debug)]
pub struct Coordination {
    configured: ShardSlice,
    serving: Numbered,
    /// The generation being prepared.
    next: Option<Numbered>,
    /// The generation that took over, until this process follows.
    due: Option<Numbered>,
    /// Whether a shard of this process got 4011 since the last cut-over.
    required: bool,
    asking: bool,
}

impl Coordination {
    /// The state of a process configured with `configured` that serves
    /// generation `serving` (number and shard count).
    pub fn new(configured: ShardSlice, serving: Numbered) -> Self {
        Self {
            configured,
            serving,
            next: None,
            due: None,
            required: false,
            asking: false,
        }
    }

    /// The slice this process runs of a generation of `total` shards.
    pub fn slice_of(&self, total: u32) -> Option<ShardSlice> {
        self.configured.scaled(total)
    }

    /// The generation this process should run next to its serving one: the
    /// one that took over already, else the one being prepared.
    pub fn wanted(&self) -> Option<Numbered> {
        self.due
            .or(self.next)
            .filter(|(generation, _)| *generation == self.serving.0 + 1)
    }

    /// Whether the generation this process should run took over already, so
    /// that it runs without having been waited for.
    pub fn is_due(&self) -> bool {
        self.due.is_some()
    }

    /// Follows the cut-over if this process runs its part of the generation
    /// that took over, which is `prepared`. Returns whether it did: the
    /// owner then switches to that part and retires the old one.
    pub fn cut_over(&mut self, prepared: Option<u64>) -> bool {
        match self.due {
            Some(due) if prepared == Some(due.0) => {
                self.serving = due;
                self.due = None;
                self.required = false;
                // A request still under way is one for the generation just
                // left and changes nothing any more; it must not keep the
                // shards that serve now from asking.
                self.asking = false;
                true
            }
            _ => false,
        }
    }

    /// A shard of `generation` got close code 4011 (sharding required).
    pub fn sharding_required(&mut self, generation: u64) -> Action {
        if generation < self.serving.0 {
            return Action::None;
        }
        self.required = true;
        if generation > self.serving.0 {
            // Discord's count moved on while the new shards connected.
            return Action::GiveUp { generation };
        }
        if self.ask() {
            Action::Ask
        } else {
            Action::None
        }
    }

    /// The request for a new generation ended, whatever came of it.
    pub fn asked(&mut self) {
        self.asking = false;
    }

    /// The record changed by `step`.
    pub fn step(&mut self, step: GenerationStep) -> Action {
        match step {
            GenerationStep::Prepare { generation, total } => {
                // A process still on its way to the generation that took
                // over prepares the one after it next.
                let before = self.due.unwrap_or(self.serving).0;
                if generation > before + 1 {
                    return self.left_behind(generation);
                }
                if generation == before + 1 {
                    self.next = Some((generation, total));
                }
                Action::None
            }
            GenerationStep::CutOver { generation, total } => {
                if generation > self.serving.0 + 1 {
                    return self.left_behind(generation);
                }
                if generation == self.serving.0 + 1 {
                    self.due = Some((generation, total));
                    self.next = None;
                }
                Action::None
            }
            GenerationStep::Abandoned { generation } => {
                self.next.take_if(|(next, _)| *next == generation);
                Action::Discard {
                    generation,
                    ask: self.required && self.ask(),
                }
            }
        }
    }

    /// Whether to ask for a new generation now; notes that it is asked for.
    fn ask(&mut self) -> bool {
        // One on its way may have enough shards.
        let ask = !self.asking && self.next.is_none() && self.due.is_none();
        self.asking |= ask;
        ask
    }

    fn left_behind(&self, now: u64) -> Action {
        Action::LeftBehind {
            serving: self.serving.0,
            now,
        }
    }
}

/// Why a new generation was not asked for: the shards of this process would
/// use the reserve of the daily session starts.
#[derive(Debug)]
#[allow(clippy::exhaustive_structs)]
pub struct Refused {
    /// The reason the process stops for.
    pub reason: FatalReason,
    /// The whole message.
    pub message: String,
}

/// A [`Coordination`] with the generation record it follows.
#[derive(Debug)]
pub struct Coordinator {
    store: GenerationStore,
    steps: GenerationSteps,
    state: Coordination,
}

impl Coordinator {
    /// A coordinator for a process configured with `configured`, on the
    /// record in `store`. Call [`start`](Self::start) before anything else.
    pub fn new(store: GenerationStore, clock: Arc<dyn Clock>, configured: ShardSlice) -> Self {
        let watch = GenerationWatch::new(store.clone(), clock, configured.total);
        Self {
            store,
            steps: GenerationSteps::new(watch),
            state: Coordination::new(configured, (0, configured.total)),
        }
    }

    /// Reads the generation the processes run now, before the shards start.
    /// A generation being prepared shows up with the first
    /// [`next`](Self::next).
    ///
    /// # Errors
    ///
    /// The store's error when the record cannot be read.
    pub async fn start(&mut self) -> Result<GenerationRecord, StoreError> {
        let configured = self.state.configured;
        let record = self.store.load(configured.total).await?;
        self.steps.start_at(&record);
        self.state = Coordination::new(configured, (record.generation, record.total));
        Ok(record)
    }

    /// Waits for the next change of the record and returns what to do.
    /// Cancel-safe.
    pub async fn next(&mut self) -> Action {
        let step = self.steps.next().await;
        self.state.step(step)
    }

    /// The decisions.
    pub fn state(&self) -> &Coordination {
        &self.state
    }

    /// The decisions, to tell them what happened.
    pub fn state_mut(&mut self) -> &mut Coordination {
        &mut self.state
    }

    /// The store of the record.
    pub fn store(&self) -> &GenerationStore {
        &self.store
    }

    /// Asks for the generation after the serving one, with the shard count
    /// Discord recommends now (a multiple of `multiple`), until the request
    /// is written or another process made it unnecessary. Resolves to
    /// whether this process wrote it; failures to reach Discord or the
    /// store are retried.
    ///
    /// # Errors
    ///
    /// [`Refused`] when this process's new shards would use the reserve
    /// `starts` keeps.
    pub fn ask(
        &self,
        rest: Arc<dyn GatewayRest>,
        clock: Arc<dyn Clock>,
        multiple: Option<u32>,
        starts: Option<Arc<SessionStartGate>>,
    ) -> BoxFuture<'static, Result<bool, Refused>> {
        let store = self.store.clone();
        let (serving, total) = self.state.serving;
        let seen = GenerationRecord::new(serving, total);
        let configured = self.state.configured;
        Box::pin(async move {
            loop {
                let asking = ask(
                    &store,
                    &*rest,
                    &seen,
                    configured,
                    multiple,
                    starts.as_deref(),
                );
                match asking.await {
                    Ok(written) => return Ok(written),
                    Err(Attempt::Refused(refused)) => return Err(refused),
                    Err(Attempt::Failed(message)) => {
                        tracing::warn!(
                            "cannot ask for a new shard generation yet: {message}; trying again"
                        );
                        clock.sleep(RETRY_AFTER).await;
                    }
                }
            }
        })
    }

    /// Gives up the preparation of `generation` in the record.
    pub fn give_up(&self, generation: u64) -> BoxFuture<'static, ()> {
        let store = self.store.clone();
        Box::pin(async move {
            if let Err(error) = store.abort(generation).await {
                tracing::warn!(%error, generation, "cannot give up the new shard generation");
            }
        })
    }
}

/// Why one attempt to ask for a new generation did not go through.
enum Attempt {
    /// Worth another try.
    Failed(String),
    Refused(Refused),
}

async fn ask(
    store: &GenerationStore,
    rest: &dyn GatewayRest,
    seen: &GenerationRecord,
    configured: ShardSlice,
    multiple: Option<u32>,
    starts: Option<&SessionStartGate>,
) -> Result<bool, Attempt> {
    // While this process could not reach Discord, another one may have been
    // quicker. Nothing is needed from here then, and above all nothing may be
    // refused.
    let record = store
        .load(seen.total)
        .await
        .map_err(|error| Attempt::Failed(error.to_string()))?;
    if record.generation != seen.generation || record.next.is_some() {
        return Ok(false);
    }
    let gateway = rest
        .gateway_bot()
        .await
        .map_err(|error| Attempt::Failed(format!("cannot read GET /gateway/bot: {error}")))?;
    // discord: discord-api-docs developers/events/gateway.mdx, "Sharding":
    // the recommended count.
    let recommended = u32::try_from(gateway.shards.max(1)).unwrap_or(1);
    let total = next_total(seen.total, recommended, multiple);
    let max_concurrency =
        u16::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(u16::MAX);
    if let Some(starts) = starts {
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Session Start Limit Object": every new shard identifies.
        starts.update(&gateway.session_start_limit);
        starts.publish(&gateway.session_start_limit).await;
        starts.set_shard_total(total);
        let own = configured
            .scaled(total)
            .map_or(0, |slice| slice.end - slice.start);
        starts.check_mass(own).map_err(|reason| {
            let left = starts.remaining();
            Attempt::Refused(Refused {
                message: format!(
                    "{own} new shards would each use a session start, and only {left} are left: \
                     {reason}"
                ),
                reason,
            })
        })?;
    }
    let change = store
        .request(seen, total, preparation_lead(total, max_concurrency))
        .await
        .map_err(|error| Attempt::Failed(error.to_string()))?;
    if change.changed {
        tracing::warn!(
            old = seen.total,
            new = total,
            "Discord requires more shards (close code 4011): asked every process of the bot to \
             start a new generation of shards"
        );
    }
    Ok(change.changed)
}

/// After a cut-over: waits [`DEFAULT_CUTOVER_GRACE`], so that the other
/// processes have switched too, runs `stop` (which closes the old shards
/// with code 1000 and gives up their leases), and closes `overlap` once its
/// window has passed. `shutdown` cuts both waits short.
pub async fn retire(
    stop: impl Future<Output = ()>,
    overlap: Overlap,
    clock: Arc<dyn Clock>,
    shutdown: Cancellation,
) {
    tokio::select! {
        () = clock.sleep(DEFAULT_CUTOVER_GRACE) => {}
        () = shutdown.cancelled() => {}
    }
    stop.await;
    tokio::select! {
        () = clock.sleep(DEFAULT_OVERLAP_WINDOW) => {}
        () = shutdown.cancelled() => {}
    }
    overlap.close();
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_model::application::PrivateApplication;
    use rda_model::gateway::GatewayBot;
    use rda_model::user::UserPii;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;
    use crate::rest::RestError;

    const CONFIGURED: ShardSlice = ShardSlice {
        start: 2,
        end: 4,
        total: 4,
    };

    fn serving(generation: u64) -> Coordination {
        Coordination::new(CONFIGURED, (generation, 4))
    }

    fn prepare(generation: u64) -> GenerationStep {
        GenerationStep::Prepare {
            generation,
            total: 6,
        }
    }

    fn taken_over(generation: u64) -> GenerationStep {
        GenerationStep::CutOver {
            generation,
            total: 6,
        }
    }

    fn abandoned(generation: u64) -> GenerationStep {
        GenerationStep::Abandoned { generation }
    }

    #[test]
    fn a_process_runs_its_scaled_share() {
        assert_eq!(CONFIGURED.scaled(4), Some(CONFIGURED));
        let six = ShardSlice {
            start: 3,
            end: 6,
            total: 6,
        };
        assert_eq!(CONFIGURED.scaled(6), Some(six));
    }

    #[test]
    fn a_generation_is_prepared_and_followed_once_it_runs() {
        let mut state = serving(0);
        assert_eq!(state.wanted(), None);
        assert_eq!(state.sharding_required(0), Action::Ask);
        assert_eq!(state.sharding_required(0), Action::None, "asked already");
        state.asked();

        assert_eq!(state.step(prepare(1)), Action::None);
        assert_eq!(state.wanted(), Some((1, 6)));
        assert!(!state.is_due());
        assert_eq!(state.sharding_required(0), Action::None, "on its way");
        assert!(!state.cut_over(Some(1)), "not yet");

        assert_eq!(state.step(taken_over(1)), Action::None);
        assert!(state.is_due());
        assert!(!state.cut_over(None), "its part does not run yet");
        assert_eq!(state.wanted(), Some((1, 6)));
        assert!(state.cut_over(Some(1)));
        assert_eq!(state.wanted(), None);
        assert_eq!(state.sharding_required(0), Action::None, "a retired shard");
        assert_eq!(state.sharding_required(1), Action::Ask, "still too few");
    }

    #[test]
    fn a_generation_given_up_is_asked_for_again_by_who_needs_it() {
        let discard = |ask| Action::Discard { generation: 1, ask };
        let mut other = serving(0);
        other.step(prepare(1));
        assert_eq!(other.step(abandoned(1)), discard(false));
        assert_eq!(other.wanted(), None);

        let mut needs = serving(0);
        assert_eq!(needs.sharding_required(0), Action::Ask);
        needs.asked();
        needs.step(prepare(1));
        assert_eq!(needs.step(abandoned(1)), discard(true));
        assert_eq!(needs.sharding_required(0), Action::None, "asking already");
    }

    #[test]
    fn a_request_still_under_way_at_the_cut_over_does_not_hold_up_the_next() {
        let mut state = serving(0);
        assert_eq!(state.sharding_required(0), Action::Ask);
        // Another process was quicker, and this one still tries.
        state.step(taken_over(1));
        assert!(state.cut_over(Some(1)));
        assert_eq!(state.sharding_required(1), Action::Ask);
    }

    /// Fails the test when it is asked.
    struct NoRest;

    impl GatewayRest for NoRest {
        fn gateway_bot(&self) -> BoxFuture<'_, Result<GatewayBot, RestError>> {
            unreachable!()
        }

        fn current_user(&self) -> BoxFuture<'_, Result<UserPii, RestError>> {
            unreachable!()
        }

        fn current_application(&self) -> BoxFuture<'_, Result<PrivateApplication, RestError>> {
            unreachable!()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_asked_for_once_another_process_did() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let store = GenerationStore::new(Arc::new(Memory::new(Arc::clone(&clock))));
        let mut coordinator = Coordinator::new(store.clone(), Arc::clone(&clock), CONFIGURED);
        let seen = coordinator.start().await.unwrap();
        let asking = || coordinator.ask(Arc::new(NoRest), Arc::clone(&clock), None, None);
        let lead = Duration::from_secs(60);
        store.request(&seen, 6, lead).await.unwrap();
        assert!(!asking().await.unwrap(), "it is being prepared");
        store.mark_ready(1, 0, 6).await.unwrap();
        assert!(!asking().await.unwrap(), "it runs");
    }

    #[test]
    fn a_new_generation_with_too_few_shards_is_given_up() {
        let mut state = serving(0);
        state.step(prepare(1));
        let give_up = Action::GiveUp { generation: 1 };
        assert_eq!(state.sharding_required(1), give_up);
        let discard = Action::Discard {
            generation: 1,
            ask: true,
        };
        assert_eq!(state.step(abandoned(1)), discard);
    }

    #[test]
    fn a_process_one_generation_late_catches_up() {
        // It missed the preparation, and the next one began already.
        let mut state = serving(0);
        assert_eq!(state.step(taken_over(1)), Action::None);
        assert_eq!(state.step(prepare(2)), Action::None);
        assert_eq!(state.wanted(), Some((1, 6)));
        assert!(state.cut_over(Some(1)));
        assert_eq!(state.wanted(), Some((2, 6)));
    }

    #[test]
    fn a_process_that_missed_a_generation_stops() {
        let behind = |serving, now| Action::LeftBehind { serving, now };
        assert_eq!(serving(0).step(taken_over(2)), behind(0, 2));
        assert_eq!(serving(3).step(prepare(5)), behind(3, 5));
        let mut late = serving(0);
        late.step(taken_over(1));
        assert_eq!(late.step(taken_over(2)), behind(0, 2));
    }

    #[test]
    fn steps_of_the_past_change_nothing() {
        let mut state = serving(3);
        assert_eq!(state.step(taken_over(3)), Action::None);
        assert_eq!(state.step(prepare(3)), Action::None);
        assert_eq!(state.wanted(), None);
    }
}
