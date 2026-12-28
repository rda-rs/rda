//! One run of a flow's body: replay of the recorded steps, then the live
//! step that suspends or ends the flow.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_http::builders::Reply;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::interaction::InteractionType;
use rda_rt::crypto::{CustomIdSigner, SignError};
use rda_store::{Expect, StoreError, StoreErrorKind};

use super::record::{Entry, MAX_JOURNAL_BYTES, MAX_STEPS, Pending, Record, Status, StepKind};
use super::{Answer, FLOW_PREFIX, FlowDef};
use crate::base64url::encode;
use crate::error::{Error, Result};
use crate::interaction::component::ComponentId;
use crate::interaction::ctx::States;
use crate::interaction::modal::Modal;
use crate::interaction::view::Ui;
use crate::interaction::{IncomingInteraction, InteractionCore};
use crate::setup::Prefix;
use crate::store::Store;
use crate::sync::{Either, first};

/// How long an ended flow's record, and a prompt's signed custom IDs, stay
/// past their time, so a late click is told the flow ended instead of
/// getting a generic "invalid".
pub(super) const LATE_CLICKS: Duration = Duration::from_secs(60 * 60);

/// How long the run that took an answer holds the instance after each save
/// (see [`Record::deadline`]). Within one process the instance's lock
/// already keeps runs apart, so this only matters between processes.
const HOLD: Duration = Duration::from_secs(60);

/// The pauses before the result of a `once` step is saved again after the
/// store failed. The step's work is done and must not run a second time, so
/// one lost connection should not lose its result. Short, as the user waits:
/// what the store takes longer for ends the flow.
const RECORD_RETRIES: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_millis(600),
];

/// How long the store may have failed, its slow answers included, for
/// another try of [`RECORD_RETRIES`].
const RECORD_RETRY_BUDGET: Duration = Duration::from_secs(2);

/// The shortest idle time: a prompt must stay answerable for a while.
pub(super) const MIN_IDLE: Duration = Duration::from_secs(60);

/// The registered flows and the per-instance locks, kept in the router's
/// shared values.
#[derive(Clone, Default)]
pub(crate) struct FlowRegistry {
    pub(super) flows: HashMap<&'static str, FlowDef>,
    /// The plugin scope each flow was registered in.
    pub(super) scopes: HashMap<&'static str, Option<usize>>,
    pub(super) locks: Arc<InstanceLocks>,
}

/// The first characters of the ID of every instance of the flow `name`: the
/// ID tells which flow it is of before its record is read.
fn tag(name: &str) -> String {
    let mut tag = encode(&hash(name).to_be_bytes()[..TAG_BYTES]);
    tag.truncate(TAG_LEN);
    tag
}

/// How many bytes of an instance's ID are its flow's tag; the other five are
/// random.
const TAG_BYTES: usize = 3;

/// The length of the tag in base64.
const TAG_LEN: usize = 4;

/// FNV-1a: a fixed function, so the tag is the same in every build.
fn hash(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A fresh ID for an instance of the flow `name`: unguessable enough, since
/// the custom IDs that carry it are signed.
fn new_id(name: &str) -> String {
    let mut id = std::collections::hash_map::RandomState::new()
        .hash_one(())
        .to_be_bytes();
    id[..TAG_BYTES].copy_from_slice(&hash(name).to_be_bytes()[..TAG_BYTES]);
    encode(&id)
}

/// The flow whose prompt `core` answers and the plugin scope it was
/// registered in, read from the custom ID. `None` when it is no flow's, was
/// started by a version that did not mark its IDs, or two flows have the
/// same mark.
pub(crate) fn route_of(
    states: &States,
    core: &InteractionCore,
) -> Option<(&'static str, Option<usize>)> {
    let id = core.custom_id.as_deref()?.strip_prefix(FLOW_PREFIX)?;
    let marked = id.get(..TAG_LEN)?;
    let registry = states.get::<FlowRegistry>().ok()?;
    let mut found = registry
        .scopes
        .iter()
        .filter(|(name, _)| tag(name) == marked);
    let (name, scope) = found.next()?;
    found.next().is_none().then_some((*name, *scope))
}

/// Checks the flow setup when a bot is built: a signer and a store
/// are there, and no routed component's prefix overlaps the flows'.
pub(crate) fn check(states: &States, components: &[Prefix], problems: &mut Vec<String>) {
    if states.get::<FlowRegistry>().is_err() {
        return;
    }
    if states.get::<CustomIdSigner>().is_err() {
        problems.push(
            "flows are registered but there is no custom ID signer to sign their components; \
             give the bot one with `views_secret_from_env` or `custom_id_signer` of its builder"
                .to_owned(),
        );
    }
    if states.get::<Store>().is_err() {
        problems.push(
            "flows are registered but there is no store to keep them in; give the bot one \
             with `store` of its builder"
                .to_owned(),
        );
    }
    for Prefix { text: prefix, .. } in components {
        if prefix.starts_with(FLOW_PREFIX) || FLOW_PREFIX.starts_with(prefix) {
            problems.push(format!(
                "the component template starting `{prefix}` overlaps the custom IDs of flows \
                 (`{FLOW_PREFIX}`); give it another prefix"
            ));
        }
    }
}

/// The run of a flow's body for one interaction.
pub(super) struct Turn {
    pub(super) def: FlowDef,
    pub(super) id: String,
    pub(super) interaction: IncomingInteraction,
    /// Who the interaction is from.
    pub(super) user: UserId,
    /// The channel of the interaction.
    pub(super) channel: ChannelId,
    store: Store,
    signer: CustomIdSigner,
    state: Mutex<RunState>,
}

pub(super) struct RunState {
    pub(super) record: Record,
    /// The version of the saved record, for the next compare-and-set.
    version: u64,
    /// The next journal entry the body reads.
    position: usize,
    /// Set once the body shows a prompt; the driver then drops it.
    suspended: bool,
    /// Set once the record says the flow ended.
    ended: bool,
    /// Set once a save found that another run moved the flow on.
    overtaken: bool,
    /// What the last save wrote, if the store failed without saying whether
    /// it did.
    unanswered: Option<Vec<u8>>,
    /// The modal this run opens again after the user closed it, and the
    /// first number whose submission still answers it.
    pub(super) reopened: Option<(String, u32)>,
    /// What was wrong with the modal just sent, to tell the user.
    refused: Option<Error>,
}

/// The store key of instance `id`.
pub(super) fn record_key(id: &str) -> String {
    format!("rda:flow:{id}")
}

impl Turn {
    pub(super) fn new(
        def: FlowDef,
        id: String,
        interaction: IncomingInteraction,
        record: Record,
        version: u64,
    ) -> Result<Arc<Self>> {
        let user = interaction
            .core
            .user_id
            .ok_or_else(|| Error::internal("the interaction names no user"))?;
        let channel = interaction
            .core
            .channel_id
            .or(record.channel)
            .ok_or_else(|| Error::internal("the interaction names no channel"))?;
        let states = &interaction.states;
        let signer = states.get::<CustomIdSigner>().map_err(|_| {
            Error::internal(
                "flows need a custom ID signer: give the bot one with `views_secret_from_env` or \
                 `custom_id_signer` of its builder",
            )
        })?;
        let store = states.get::<Store>().map_err(|_| {
            Error::internal("flows need a store: give the bot one with `store` of its builder")
        })?;
        if record.private {
            // Only the command says so, not the clicks and modals after it.
            interaction.responder.set_ephemeral_by_default(true);
        }
        Ok(Arc::new(Self {
            def,
            id,
            store: store.0.as_ref().clone(),
            signer: signer.0.as_ref().clone(),
            interaction,
            user,
            channel,
            state: Mutex::new(RunState {
                record,
                version,
                position: 0,
                suspended: false,
                ended: false,
                overtaken: false,
                unanswered: None,
                reopened: None,
                refused: None,
            }),
        }))
    }

    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Wall {
        self.store.clock().wall()
    }

    /// Starts a new instance of `def` answering `interaction`.
    pub(super) async fn start(
        def: &FlowDef,
        interaction: IncomingInteraction,
        input: Vec<u8>,
    ) -> Result {
        let registered = interaction
            .states
            .get::<FlowRegistry>()
            .is_ok_and(|registry| registry.flows.contains_key(def.name()));
        if !registered {
            return Err(Error::internal(format!(
                "the flow `{}` is not registered; add it with `ClientBuilder::flows`",
                def.name()
            )));
        }
        let settings = def.settings();
        let id = new_id(def.name());
        // The View goes on, so the flow must not write on its message.
        let fresh = interaction.view_click.is_some();
        let record = Record {
            name: def.name().to_owned(),
            version: def.version(),
            owner: if settings.shared {
                None
            } else {
                interaction.core.user_id
            },
            status: Status::Running,
            turn: 0,
            deadline: Wall::from_unix_millis(0),
            expires: Wall::from_unix_millis(0),
            channel: interaction.core.channel_id,
            message: interaction.core.message_id.filter(|_| !fresh),
            input,
            pending: None,
            journal: Vec::new(),
            // The steps of later turns link back to the trace that
            // started the flow.
            trace: rda_base::trace::current(),
            shown: 0,
            since: 0,
            answered_by: None,
            private: interaction.responder.is_ephemeral_by_default(),
            fresh,
        };
        let turn = Self::new(def.clone(), id, interaction, record, 0)?;
        let now = turn.now();
        {
            let mut state = turn.lock();
            state.record.expires = now.saturating_add(settings.ttl);
            state.record.deadline = state.record.expires;
        }
        let (bytes, ttl) = turn.encoded(now);
        let version = turn
            .store
            .kv()
            .put(&record_key(&turn.id), bytes, Some(ttl), Expect::Absent)
            .await?;
        turn.lock().version = version;
        drive(turn).await
    }

    /// The record's bytes and store TTL as of `now`.
    fn encoded(&self, now: Wall) -> (Vec<u8>, Duration) {
        let state = self.lock();
        let until = if state.record.status == Status::Running {
            state.record.expires
        } else {
            now
        };
        let ttl = until
            .checked_duration_since(now)
            .unwrap_or_default()
            .saturating_add(LATE_CLICKS);
        (state.record.encode(), ttl)
    }

    /// Saves the record over the version this run last saw.
    ///
    /// # Errors
    ///
    /// The store's error; a conflict means another interaction moved the
    /// flow on in between.
    pub(super) async fn save(&self) -> Result {
        Ok(self.try_save().await?)
    }

    /// [`save`](Self::save) with the store's own error.
    async fn try_save(&self) -> Result<(), StoreError> {
        let (bytes, ttl) = self.encoded(self.now());
        let (kv, key) = (self.store.kv(), record_key(&self.id));
        let version = self.lock().version;
        let mut unanswered = None;
        let mut saved = kv
            .put(&key, bytes.clone(), Some(ttl), Expect::Version(version))
            .await;
        if saved.as_ref().is_err_and(StoreError::is_conflict) {
            // A save the store gave no answer to may have been written: the
            // newer version is then this run's own.
            let earlier = self.lock().unanswered.take();
            if let Some(earlier) = earlier {
                saved = match kv.get(&key).await {
                    Ok(Some(entry)) if entry.value == earlier => {
                        let expect = Expect::Version(entry.version);
                        kv.put(&key, bytes.clone(), Some(ttl), expect).await
                    }
                    Ok(_) => saved,
                    Err(error) => {
                        unanswered = Some(earlier);
                        Err(error)
                    }
                };
            }
        }
        let mut state = self.lock();
        match saved {
            Ok(version) => {
                state.version = version;
                state.unanswered = None;
                Ok(())
            }
            Err(error) => {
                if error.kind() == StoreErrorKind::Conflict {
                    state.overtaken = true;
                } else {
                    state.unanswered = Some(unanswered.unwrap_or(bytes));
                }
                Err(error)
            }
        }
    }

    /// Whether a [`save`](Self::save) failed because another run moved the
    /// flow on. The error itself does not tell: the flow's own work may use
    /// the store and meet conflicts too.
    pub(super) fn is_overtaken(&self) -> bool {
        self.lock().overtaken
    }

    /// Holds the instance for this run from now on; saved with the next
    /// [`save`](Self::save).
    pub(super) fn hold(&self) {
        let until = self.now().saturating_add(HOLD);
        let mut state = self.lock();
        state.record.deadline = until.min(state.record.expires);
    }

    /// Runs the work of a step, renewing the [`hold`](Self::hold) while it
    /// takes: otherwise another process would take a step that outlasts the
    /// hold for one whose process died, and run it a second time.
    pub(super) async fn holding<F: Future>(&self, work: F) -> F::Output {
        let mut work = std::pin::pin!(work);
        loop {
            let tick = self.store.clock().sleep(HOLD / 3);
            if let Either::Left(done) = first(work.as_mut(), tick).await {
                return done;
            }
            self.hold();
            let mut saving = std::pin::pin!(self.save());
            match first(work.as_mut(), saving.as_mut()).await {
                Either::Left(done) => {
                    // The next save needs to know this one's version.
                    let _ = saving.await;
                    return done;
                }
                Either::Right(Ok(())) => {}
                Either::Right(Err(error)) => {
                    tracing::warn!(flow = self.def.name(), %error, "could not renew the hold on a flow while a step runs");
                    if self.is_overtaken() {
                        return work.await;
                    }
                }
            }
        }
    }

    pub(super) fn is_replay(&self) -> bool {
        let state = self.lock();
        state.position < state.record.journal.len()
    }

    pub(super) fn input(&self) -> Vec<u8> {
        self.lock().record.input.clone()
    }

    /// The recorded result of step `key`, or `None` when the body reached
    /// the first step without one.
    ///
    /// # Errors
    ///
    /// An internal error when the record has another step at this place,
    /// or the key was used before: the body is not deterministic.
    pub(super) fn step(&self, key: &str, kind: StepKind) -> Result<Option<Vec<u8>>> {
        let mut state = self.lock();
        let position = state.position;
        if let Some(entry) = state.record.journal.get(position) {
            if entry.key == key && entry.kind == kind {
                let value = entry.value.clone();
                state.position += 1;
                let origin = state.record.trace;
                drop(state);
                // A replayed step does no work: its span only marks it.
                drop(self.step_span(key, kind, true, origin));
                return Ok(Some(value));
            }
            return Err(self.diverged(&format!(
                "the step `{key}` ran where the record has the step `{}`",
                entry.key
            )));
        }
        if state.record.journal.iter().any(|entry| entry.key == key) {
            return Err(self.diverged(&format!("the step key `{key}` is used twice")));
        }
        if state.suspended || state.ended {
            return Err(Error::internal(format!(
                "the flow `{}` ran the step `{key}` after it showed a prompt or ended",
                self.def.name()
            )));
        }
        Ok(None)
    }

    /// The `flow.step` span of the live step `key`, which the caller runs
    /// in.
    pub(super) fn live_span(&self, key: &str, kind: StepKind) -> tracing::Span {
        let origin = self.lock().record.trace;
        self.step_span(key, kind, false, origin)
    }

    /// The `flow.step` span of step `key`: a child of the current
    /// interaction's span, linked to `origin` (the trace that started the
    /// flow) when that is another trace.
    fn step_span(
        &self,
        key: &str,
        kind: StepKind,
        replayed: bool,
        origin: Option<TraceContext>,
    ) -> tracing::Span {
        let linked = link_target(origin, rda_base::trace::current());
        let linked_id = linked.map(crate::traces::trace_id);
        let span = tracing::info_span!(
            "flow.step",
            flow = self.def.name(),
            instance = self.id.as_str(),
            step = key,
            kind = match kind {
                StepKind::Once => "once",
                StepKind::Ask => "ask",
                StepKind::Modal => "modal",
            },
            replayed,
            linked_trace_id = linked_id.as_deref(),
        );
        if let Some(linked) = linked {
            crate::traces::link(&span, linked);
        }
        span
    }

    fn diverged(&self, what: &str) -> Error {
        Error::internal(format!(
            "the flow `{}` is not deterministic: {what}; keep the code between steps free of \
             time, randomness and I/O, and raise the flow's version when its steps change",
            self.def.name()
        ))
    }

    /// Lets the automatic defer answer the interaction if the coming work
    /// is slow.
    pub(super) fn allow_slow_work(&self) {
        let responder = &self.interaction.responder;
        responder.arm_auto_defer(responder.is_ephemeral_by_default());
    }

    /// Records the result of the live step `key` and saves it, with a few
    /// more tries when the store cannot be reached. The automatic defer
    /// ([`allow_slow_work`](Self::allow_slow_work)) answers the interaction
    /// if that takes too long.
    pub(super) async fn record(&self, key: &str, kind: StepKind, value: Vec<u8>) -> Result {
        {
            let mut state = self.lock();
            append(&mut state.record, key, kind, value)?;
            state.position += 1;
        }
        self.hold();
        let clock = self.store.clock();
        let start = clock.mono();
        for pause in RECORD_RETRIES {
            let error = match self.try_save().await {
                Err(error) if error.kind() == StoreErrorKind::Unavailable => error,
                saved => return Ok(saved?),
            };
            let failing = clock.mono().saturating_duration_since(start);
            if failing.saturating_add(pause) > RECORD_RETRY_BUDGET {
                return Err(error.into());
            }
            tracing::warn!(flow = self.def.name(), step = key, %error, "could not save the result of a flow's step; trying again");
            clock.sleep(pause).await;
        }
        self.save().await
    }

    /// Signs the custom ID of `action` for prompt number `turn`, valid
    /// until `until`.
    fn custom_id(&self, turn: u32, action: &str, until: Wall) -> Result<String> {
        let context = context(&self.interaction);
        Probe {
            signer: &self.signer,
            id: &self.id,
            context: &context,
        }
        .sign(turn, action, until)
    }

    /// Marks the next prompt `key` of `kind` as pending and returns its
    /// number and deadline.
    fn begin_prompt(&self, key: &str, kind: StepKind) -> Result<(u32, Wall)> {
        let now = self.now();
        let mut state = self.lock();
        if state.record.journal.len() >= MAX_STEPS {
            return Err(too_many(self.def.name()));
        }
        let idle = self.def.settings().idle.max(MIN_IDLE);
        let reopened = state.reopened.take();
        let record = &mut state.record;
        record.turn += 1;
        record.since = match reopened {
            Some((reopened, since)) if kind == StepKind::Modal && reopened == key => since,
            _ => record.turn,
        };
        if kind == StepKind::Ask {
            record.shown = record.turn;
        }
        record.deadline = now.saturating_add(idle).min(record.expires);
        record.pending = Some(Pending {
            key: key.to_owned(),
            kind,
        });
        Ok((record.turn, record.deadline))
    }

    /// Shows the prompt `render` builds as the live step `key`, saves the
    /// record and suspends the body.
    pub(super) async fn prompt(&self, key: &str, render: impl FnOnce(&mut Ui)) -> Result<Answer> {
        let (turn, deadline) = self.begin_prompt(key, StepKind::Ask)?;
        let until = deadline.saturating_add(LATE_CLICKS);
        let failure = Arc::new(Mutex::new(None));
        let failed = Arc::clone(&failure);
        // The signing needs only owned data, so the closure is 'static.
        let (signer, id, context) = (
            self.signer.clone(),
            self.id.clone(),
            context(&self.interaction),
        );
        let mut ui = Ui::with_ids(move |action| {
            let probe = Probe {
                signer: &signer,
                id: &id,
                context: &context,
            };
            probe.sign(turn, action, until).unwrap_or_else(|error| {
                failed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(error);
                String::new()
            })
        });
        render(&mut ui);
        if let Some(error) = failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(error);
        }
        let reply = ui.finish()?;
        let updates = self.updates_message();
        // Saved before the message is sent: a click on it finds this record.
        self.lock().record.fresh = false;
        self.save().await?;
        self.schedule_timeout(turn, deadline).await;
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type": UPDATE_MESSAGE answers components
        // and modals opened from one; others get a new message.
        let sent = if updates {
            self.interaction.responder.update(reply).await?
        } else {
            self.interaction.responder.reply(reply).await?
        };
        if let Some(message) = sent.cached_message() {
            // Best effort: only the timeout edit needs it.
            let changed = {
                let mut state = self.lock();
                let record = &mut state.record;
                let changed = record.message != Some(message.id);
                record.channel = Some(message.channel_id);
                record.message = Some(message.id);
                changed
            };
            if changed && let Err(error) = self.save().await {
                tracing::debug!(flow = self.def.name(), %error, "the prompt's message was not saved");
            }
        }
        self.suspend().await
    }

    /// Shows modal `M` as the live step `key`, saves the record and
    /// suspends the body.
    pub(super) async fn show_modal<M: Modal>(&self, key: &str) -> Result<M> {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type": MODAL is not available for
        // MODAL_SUBMIT interactions.
        if self.interaction.core.kind == InteractionType::ModalSubmit {
            return Err(Error::internal(format!(
                "the flow `{}` cannot show the modal `{key}` in answer to a modal; ask something \
                 in between",
                self.def.name()
            )));
        }
        let (turn, deadline) = self.begin_prompt(key, StepKind::Modal)?;
        let custom_id = self.custom_id(turn, "m", deadline.saturating_add(LATE_CLICKS))?;
        self.save().await?;
        self.schedule_timeout(turn, deadline).await;
        self.interaction
            .responder
            .modal(M::form(ComponentId::new(custom_id)))
            .await?;
        self.suspend().await
    }

    /// Takes back the submission of modal `key` that this run was started
    /// with, because it had a value the user can correct: the flow waits for
    /// the modal again, which the buttons of the last prompt open, and the
    /// user is told `error`. Gives the error back when that cannot be done:
    /// no prompt with buttons is there, or the submission is not the last
    /// answer.
    pub(super) async fn refuse<M>(&self, key: &str, error: Error) -> Result<M> {
        let since = {
            let mut state = self.lock();
            let last = state.position == state.record.journal.len();
            if !(last
                && state.record.shown != 0
                && error.user_message().is_some()
                && self.interaction.core.kind == InteractionType::ModalSubmit
                && self.interaction.core.message_id.is_some())
            {
                return Err(error);
            }
            state.record.journal.pop();
            state.position -= 1;
            state.record.since
        };
        self.lock().reopened = Some((key.to_owned(), since));
        let (turn, deadline) = self.begin_prompt(key, StepKind::Modal)?;
        self.save().await?;
        self.schedule_timeout(turn, deadline).await;
        self.lock().refused = Some(error);
        self.suspend().await
    }

    /// Schedules the durable timeout of prompt `turn`, if the bot runs
    /// [`FlowTimeouts`](super::FlowTimeouts).
    async fn schedule_timeout(&self, turn: u32, deadline: Wall) {
        let jobs = self.interaction.states.get::<crate::jobs::Jobs>().ok();
        super::timeout::schedule(
            jobs.as_ref().map(|jobs| jobs.0.as_ref()),
            &self.id,
            turn,
            deadline,
        )
        .await;
    }

    async fn suspend<T>(&self) -> Result<T> {
        self.lock().suspended = true;
        // The driver sees the flag and drops the body.
        std::future::pending().await
    }

    /// Whether the next message replaces the one the interaction came from.
    fn updates_message(&self) -> bool {
        self.interaction.core.message_id.is_some() && !self.lock().record.fresh
    }

    /// Ends the flow with `reply` as the answer.
    pub(super) async fn finish(&self, reply: Reply) -> Result {
        let updates = self.updates_message();
        self.end(Status::Finished).await?;
        if updates {
            // The buttons and embeds of the last prompt would stay under the
            // result otherwise.
            let reply = if reply.is_empty() {
                reply
            } else {
                reply.replace_message()
            };
            self.interaction.responder.update(reply).await?;
        } else {
            self.interaction.responder.reply(reply).await?;
        }
        Ok(())
    }

    /// Saves the flow as ended with `status`.
    pub(super) async fn end(&self, status: Status) -> Result {
        {
            let mut state = self.lock();
            if state.ended {
                return Ok(());
            }
            state.ended = true;
            state.record.status = status;
            state.record.pending = None;
        }
        self.save().await
    }
}

/// Signs prompt custom IDs outside the [`Turn`], for the `'static`
/// [`Ui`] callback.
struct Probe<'a> {
    signer: &'a CustomIdSigner,
    id: &'a str,
    context: &'a [u8; 16],
}

impl Probe<'_> {
    fn sign(&self, turn: u32, action: &str, until: Wall) -> Result<String> {
        if action.is_empty() || action.contains(':') {
            return Err(Error::internal(format!(
                "`{action}` cannot name a flow action: names must be non-empty and must not \
                 contain `:`"
            )));
        }
        let body = format!("{FLOW_PREFIX}{}:{turn}:{action}", self.id);
        self.signer
            .sign_until(&body, self.context, Some(until))
            .map_err(|error| match error {
                SignError::TooLong { .. } => Error::internal(format!(
                    "the flow action `{action}` is too long for a custom ID; shorten it"
                )),
                other => Error::internal(format!("a flow's custom ID cannot be signed: {other}")),
            })
    }
}

fn too_many(name: &str) -> Error {
    Error::internal(format!(
        "the flow `{name}` has more than {MAX_STEPS} steps or {MAX_JOURNAL_BYTES} bytes of \
         results; split it or keep large data elsewhere"
    ))
}

/// Appends a result to the journal within the limits.
pub(super) fn append(record: &mut Record, key: &str, kind: StepKind, value: Vec<u8>) -> Result {
    if record.journal.len() >= MAX_STEPS
        || record.journal_bytes() + key.len() + value.len() > MAX_JOURNAL_BYTES
    {
        return Err(too_many(&record.name));
    }
    record.journal.push(Entry {
        key: key.to_owned(),
        kind,
        value,
    });
    Ok(())
}

/// The bytes the signatures cover besides the body: the application and
/// the guild (0 in DMs), so an ID only works where it was sent.
pub(super) fn context(interaction: &IncomingInteraction) -> [u8; 16] {
    let mut context = [0; 16];
    context[..8].copy_from_slice(&interaction.core.application_id.get().to_be_bytes());
    let guild = interaction.core.guild_id.map_or(0, GuildId::get);
    context[8..].copy_from_slice(&guild.to_be_bytes());
    context
}

/// Runs the body of `turn` until it suspends at a prompt or returns.
pub(super) async fn drive(turn: Arc<Turn>) -> Result {
    let flow = super::Flow {
        turn: Arc::clone(&turn),
    };
    let mut body = (turn.def.0.body)(flow);
    let outcome = std::future::poll_fn(|cx| match body.as_mut().poll(cx) {
        Poll::Ready(result) => Poll::Ready(Some(result)),
        Poll::Pending if turn.lock().suspended => Poll::Ready(None),
        Poll::Pending => Poll::Pending,
    })
    .await;
    drop(body);
    match outcome {
        // Suspended at a prompt: everything is saved and shown, but for
        // what was wrong with a modal.
        None => {
            let refused = turn.lock().refused.take();
            refused.map_or(Ok(()), Err)
        }
        Some(Ok(())) => turn.end(Status::Finished).await,
        // Another interaction moved the flow on meanwhile.
        Some(Err(_)) if turn.is_overtaken() => {
            super::route::stale(&turn.interaction).await;
            Ok(())
        }
        Some(Err(error)) => {
            if let Err(end) = turn.end(Status::Failed).await {
                tracing::debug!(flow = turn.def.name(), error = %end, "a failed flow was not saved as ended");
            }
            Err(error)
        }
    }
}

/// The trace a step links to: `origin`, the one that started the flow,
/// unless the step runs in that same trace (the first turn).
fn link_target(
    origin: Option<TraceContext>,
    current: Option<TraceContext>,
) -> Option<TraceContext> {
    origin.filter(|origin| current.is_none_or(|current| current.trace_id() != origin.trace_id()))
}

/// Locks per flow instance, so one process runs one turn of an instance
/// at a time.
#[derive(Default)]
pub(crate) struct InstanceLocks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl InstanceLocks {
    pub(super) async fn lock(&self, id: &str) -> InstanceGuard<'_> {
        let lock = Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id.to_owned())
                .or_default(),
        );
        InstanceGuard {
            locks: self,
            id: id.to_owned(),
            guard: Some(lock.lock_owned().await),
        }
    }
}

pub(super) struct InstanceGuard<'a> {
    locks: &'a InstanceLocks,
    id: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for InstanceGuard<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut locks = self.locks.0.lock().unwrap_or_else(PoisonError::into_inner);
        if locks
            .get(&self.id)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            locks.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_turns_link_to_the_trace_that_started_the_flow() {
        let start = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        );
        let later = TraceContext::from_traceparent(
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        );
        assert_eq!(link_target(start, later), start);
        assert_eq!(link_target(start, None), start);
        // The first turn runs in the starting trace: no link to itself.
        let same = start.map(|start| start.new_child());
        assert_eq!(link_target(start, same), None);
        assert_eq!(link_target(None, later), None);
    }
}
