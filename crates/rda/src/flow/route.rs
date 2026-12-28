//! Routing of flow components and modals: checking a click, recording
//! the answer and running the flow's next turn.

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;
use rda_model::interaction::InteractionType;
use rda_model::raw::RawValue;
use rda_rt::crypto::{CustomIdSigner, SignedIdError};

use super::record::{Record, Status, StepKind};
use super::turn::{FlowRegistry, MIN_IDLE, Turn, append, context, drive, record_key};
use super::{FLOW_PREFIX, FlowDef, IntoFlows};
use crate::error::Result;
use crate::interaction::IncomingInteraction;
use crate::interaction::command::{Defer, ResponseSettings};
use crate::interaction::component::Component;
use crate::interaction::modal::ModalHandler;
use crate::interaction::router::Router;
use crate::store::Store;
use crate::texts::{self, Translator};

/// A click this soon after a modal was opened is the second half of a
/// double click, not one made after closing the modal.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_secs(1);

const EXPIRED: &str = "This menu expired.";
const INVALID: &str = "This button is no longer valid.";
const NOT_YOURS: &str = "This menu isn't yours.";
const NOT_AVAILABLE: &str = "This isn't available right now.";

impl Router {
    /// Registers one flow or a tuple of them:
    /// [`Ctx::start_flow`](crate::interaction::ctx::Ctx::start_flow)
    /// can start them, and the answers to their prompts reach them, also
    /// after a restart. See [`flow`](mod@crate::flow). The client also needs a
    /// store and a custom ID signer.
    ///
    /// Flow components are never deferred automatically: the flow answers
    /// each click itself, with its next prompt (a modal included).
    ///
    /// # Panics
    ///
    /// When a flow's name is invalid (see [`FlowBuilder::new`]), its
    /// version is 0, or another flow has the same name.
    ///
    /// [`FlowBuilder::new`]: super::FlowBuilder::new
    pub fn flows(self, flows: impl IntoFlows) -> Self {
        let flows = flows.into_flows();
        flows.into_iter().fold(self, Self::add_flow)
    }

    fn add_flow(mut self, flow: FlowDef) -> Self {
        let name = flow.name();
        assert!(
            (1..=32).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "flow name `{name}` is invalid: use 1 to 32 ASCII letters, digits, `_` or `-`"
        );
        assert!(
            flow.version() >= 1,
            "flow `{name}` has version 0; versions start at 1"
        );
        let mut registry = self
            .states()
            .get::<FlowRegistry>()
            .map(|registry| registry.0.as_ref().clone())
            .unwrap_or_default();
        let first = registry.flows.is_empty();
        let previous = registry.flows.insert(name, flow);
        assert!(
            previous.is_none(),
            "two flows are named `{name}`; give one another name"
        );
        // The flows share one route, which belongs to no plugin: `route_of`
        // tells which flow's plugin a click is for.
        let scope = self.enter_scope(None);
        registry.scopes.insert(name, scope);
        let mut router = self.state(registry);
        if first {
            router = router
                .register_component(FlowRoute)
                .register_modal(FlowRoute);
        }
        router.enter_scope(scope);
        router
    }
}

/// The route of every flow component and modal.
struct FlowRoute;

/// The flow answers with its next prompt, which may be a modal: only a fresh
/// interaction can open one.
const SETTINGS: ResponseSettings = ResponseSettings::new().defer(Defer::Off);

impl Component for FlowRoute {
    fn prefix(&self) -> &'static str {
        FLOW_PREFIX
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        Box::pin(answer(interaction))
    }

    fn settings(&self) -> ResponseSettings {
        SETTINGS
    }
}

impl ModalHandler for FlowRoute {
    fn prefix(&self) -> &'static str {
        FLOW_PREFIX
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        Box::pin(answer(interaction))
    }

    fn settings(&self) -> ResponseSettings {
        SETTINGS
    }
}

/// Answers `interaction` with the ephemeral framework text `key`.
async fn note(interaction: &IncomingInteraction, key: &'static str, english: &str) {
    let text = Translator::new(&interaction.states, &interaction.payload).show_key(key, english);
    let _ = interaction
        .responder
        .reply(Reply::new().content(text).ephemeral())
        .await;
}

/// Answers a click on a prompt of a flow that is over: removes the
/// prompt's components where it can (or grays them out if the message has
/// nothing else) and tells the user.
async fn expired(interaction: &IncomingInteraction) {
    if interaction.core.message_id.is_some()
        && interaction
            .responder
            .update(crate::interaction::outdated::retired(interaction.message()))
            .await
            .is_ok()
    {
        let text = Translator::new(&interaction.states, &interaction.payload)
            .show_key(texts::VIEW_EXPIRED, EXPIRED);
        let _ = interaction
            .responder
            .followup(Reply::new().content(text).ephemeral())
            .await;
        return;
    }
    note(interaction, texts::VIEW_EXPIRED, EXPIRED).await;
}

/// Answers an interaction with a flow that is over. With a `fresh` one it is
/// a modal opened from a View, whose message keeps its components.
async fn over(interaction: &IncomingInteraction, fresh: bool) {
    if fresh {
        note(interaction, texts::VIEW_EXPIRED, EXPIRED).await;
    } else {
        expired(interaction).await;
    }
}

/// Acknowledges a click on an older prompt without doing anything.
pub(super) async fn stale(interaction: &IncomingInteraction) {
    if interaction.core.message_id.is_some() {
        let _ = interaction.responder.defer_update().await;
    } else {
        note(interaction, texts::VIEW_EXPIRED, EXPIRED).await;
    }
}

/// Splits a verified body `f:{id}:{turn}:{action}`.
fn parse_body(body: &str) -> Option<(&str, u32, &str)> {
    let mut parts = body.strip_prefix(FLOW_PREFIX)?.splitn(3, ':');
    let id = parts.next().filter(|id| id.len() == 11)?;
    let turn = parts.next()?.parse().ok()?;
    let action = parts.next().filter(|action| !action.is_empty())?;
    Some((id, turn, action))
}

/// Handles a click or a modal submission on a flow's prompt: checks it,
/// records the answer and runs the flow's next turn.
async fn answer(interaction: IncomingInteraction) -> Result {
    let registry = interaction.states.get::<FlowRegistry>()?;
    let signer = interaction.states.get::<CustomIdSigner>()?;
    let custom_id = interaction.core.custom_id.clone().unwrap_or_default();
    let body = match signer.0.verify(&custom_id, &context(&interaction)) {
        Ok(verified) => verified.body,
        Err(SignedIdError::Expired { .. }) => {
            expired(&interaction).await;
            return Ok(());
        }
        Err(error) => {
            tracing::warn!(%error, "refused a flow component with an invalid custom ID");
            note(&interaction, texts::COMPONENT_INVALID, INVALID).await;
            return Ok(());
        }
    };
    let Some((id, turn, action)) = parse_body(body) else {
        note(&interaction, texts::COMPONENT_INVALID, INVALID).await;
        return Ok(());
    };
    let (id, action) = (id.to_owned(), action.to_owned());
    let _guard = registry.0.locks.lock(&id).await;
    let store = interaction.states.get::<Store>()?;
    let Some(entry) = store.0.kv().get(&record_key(&id)).await? else {
        expired(&interaction).await;
        return Ok(());
    };
    let Some(record) = Record::decode(&entry.value) else {
        tracing::warn!(flow = id, "a flow record could not be read");
        expired(&interaction).await;
        return Ok(());
    };
    if record.status != Status::Running {
        over(&interaction, record.fresh).await;
        return Ok(());
    }
    if record.owner.is_some() && record.owner != interaction.core.user_id {
        note(&interaction, texts::NOT_YOURS, NOT_YOURS).await;
        return Ok(());
    }
    let def = registry.0.flows.get(record.name.as_str()).cloned();
    let fits = def
        .as_ref()
        .is_some_and(|def| def.version() == record.version);
    let pending = record.pending.clone();
    let now = store.0.clock().wall();
    let late = now
        >= if pending.is_some() {
            record.deadline
        } else {
            record.expires
        };
    if def
        .as_ref()
        .is_none_or(|def| def.version() < record.version)
    {
        // Started by a newer build, or by one that has this flow: a process
        // of that build can still go on with it, so nothing is touched.
        tracing::warn!(
            flow = record.name,
            version = record.version,
            known_version = def.as_ref().map(|def| def.version()),
            id,
            "an answer to a flow that this build does not know was not taken"
        );
        if late {
            over(&interaction, record.fresh).await;
        } else {
            note(&interaction, texts::NOT_AVAILABLE, NOT_AVAILABLE).await;
        }
        return Ok(());
    }
    let Some(def) = def.filter(|_| fits && !late) else {
        // An older version or a late answer: the flow ends here.
        let fresh = record.fresh;
        if !late {
            tracing::warn!(
                flow = record.name,
                version = record.version,
                steps = record.journal.len(),
                id,
                "a flow of an older version ends; the steps it already ran are not undone"
            );
        }
        if let Some(def) = registry.0.flows.get(record.name.as_str()).cloned() {
            let status = if late {
                Status::TimedOut
            } else {
                Status::Failed
            };
            let turn = Turn::new(def, id, interaction.clone(), record, entry.version)?;
            if let Err(error) = turn.end(status).await {
                tracing::debug!(%error, "an ended flow was not saved");
            }
        }
        over(&interaction, fresh).await;
        return Ok(());
    };
    let Some(pending) = pending else {
        // An answer was taken and no later prompt was shown: a run in
        // another process is working on it, or its process died. The
        // answer is recorded, so any click on the flow's messages may go on
        // from there.
        if turn > record.turn || now < record.deadline {
            stale(&interaction).await;
            return Ok(());
        }
        let turn = Turn::new(def, id, interaction, record, entry.version)?;
        return claim(turn).await;
    };
    if pending.kind == StepKind::Modal
        && record.shown != 0
        && turn == record.shown
        && interaction.core.kind == InteractionType::MessageComponent
        && record.answered_by == interaction.core.user_id
    {
        let idle = def.settings().idle.max(MIN_IDLE);
        let left = record.deadline.checked_duration_since(now);
        if idle.saturating_sub(left.unwrap_or_default()) < DOUBLE_CLICK {
            stale(&interaction).await;
            return Ok(());
        }
        return reopen(def, id, interaction, record, entry.version, &action).await;
    }
    // The form belongs to whoever clicked first.
    if pending.kind == StepKind::Modal
        && record.shown != 0
        && turn == record.shown
        && interaction.core.kind == InteractionType::MessageComponent
        && record.answered_by != interaction.core.user_id
    {
        return crate::interaction::view::busy(&interaction).await;
    }
    let first = match pending.kind {
        StepKind::Modal => record.since,
        _ => record.turn,
    };
    if !(first..=record.turn).contains(&turn) {
        stale(&interaction).await;
        return Ok(());
    }
    let value = match (pending.kind, interaction.core.kind) {
        (StepKind::Ask, InteractionType::MessageComponent) => choice(&interaction, &action)?,
        (StepKind::Modal, InteractionType::ModalSubmit) if action == "m" => {
            let data = interaction
                .payload
                .get("data")
                .cloned()
                .unwrap_or(RawValue::Null);
            rda_model::json::to_vec(&data)?
        }
        _ => {
            stale(&interaction).await;
            return Ok(());
        }
    };
    let turn = Turn::new(def, id, interaction, record, entry.version)?;
    {
        let mut state = turn.lock();
        let record = &mut state.record;
        record.pending = None;
        record.channel = turn.interaction.core.channel_id.or(record.channel);
        if !record.fresh {
            record.message = turn.interaction.core.message_id.or(record.message);
        }
        if pending.kind == StepKind::Ask {
            record.answered_by = turn.interaction.core.user_id;
        }
        append(record, &pending.key, pending.kind, value)?;
    }
    claim(turn).await
}

/// The recorded form of a click on `action` or a choice in it.
fn choice(interaction: &IncomingInteraction, action: &str) -> Result<Vec<u8>> {
    let values = interaction
        .data()
        .as_component()
        .map(|data| data.values.clone())
        .unwrap_or_default();
    Ok(rda_model::json::to_vec(&(action, values))?)
}

/// Handles a click on the prompt behind the modal the flow waits for: the
/// user closed the modal, which Discord does not tell. The same answer opens
/// it again; another one replaces the answer, unless steps ran with it.
async fn reopen(
    def: super::FlowDef,
    id: String,
    interaction: IncomingInteraction,
    record: Record,
    version: u64,
    action: &str,
) -> Result {
    let value = choice(&interaction, action)?;
    let turn = Turn::new(def, id, interaction, record, version)?;
    let taken = {
        let mut state = turn.lock();
        let modal = state.record.pending.take().map(|pending| pending.key);
        let since = state.record.since;
        let steps = state.record.journal.len();
        let answered = state
            .record
            .journal
            .iter()
            .rposition(|entry| entry.kind == StepKind::Ask);
        match answered {
            Some(at) if state.record.journal[at].value == value => {
                state.reopened = modal.map(|key| (key, since));
                true
            }
            Some(at) if at + 1 == steps => {
                state.record.journal[at].value = value;
                true
            }
            _ => false,
        }
    };
    if !taken {
        note(&turn.interaction, texts::COMPONENT_INVALID, INVALID).await;
        return Ok(());
    }
    claim(turn).await
}

/// Saves that this run holds the instance, and runs it: of two answers to
/// one prompt, one wins here.
async fn claim(turn: std::sync::Arc<Turn>) -> Result {
    turn.hold();
    if let Err(error) = turn.save().await {
        if turn.is_overtaken() {
            stale(&turn.interaction).await;
            return Ok(());
        }
        return Err(error);
    }
    drive(turn).await
}
