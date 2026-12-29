//! Flows: one `async fn` that spans several interactions and survives
//! restarts.
//!
//! A flow asks the user something, waits for the answer, asks the next
//! thing, and so on: a select, then a modal, then a confirmation, then the
//! work. Written as one function, it reads top to bottom:
//!
//! ```no_run
//! use rda::flow::{Flow, FlowBuilder, FlowDef};
//! use rda::prelude::*;
//!
//! #[derive(rda::Modal, serde::Serialize, serde::Deserialize)]
//! #[modal(title = "Your ticket")]
//! struct Detail {
//!     #[input(label = "What happened?", paragraph)]
//!     text: String,
//! }
//!
//! fn ticket() -> FlowDef {
//!     FlowBuilder::new("ticket", 1)
//!         .idle(mins(10))
//!         .run(async |flow: Flow| {
//!             let plan = flow
//!                 .choose("plan", "Which plan are you on?", &[("Basic", "basic"), ("Pro", "pro")])
//!                 .await?;
//!             let detail: Detail = flow.modal("detail").await?;
//!             if !flow.confirm("confirm", format!("Open a {plan} ticket?")).await? {
//!                 return flow.finish("Cancelled.").await;
//!             }
//!             let number: u64 = flow
//!                 .once("create", async || {
//!                     // Create the ticket in your database here.
//!                     let _ = (&plan, &detail.text);
//!                     Ok(17)
//!                 })
//!                 .await?;
//!             flow.finish(format!("Ticket #{number} opened.")).await
//!         })
//! }
//!
//! /// Opens a support ticket
//! #[command(defer = off)]
//! async fn open_ticket(ctx: Ctx) -> Result {
//!     ctx.start_flow(&ticket()).await
//! }
//! ```
//!
//! The [`#[flow]`](macro@crate::flow) attribute writes the same with a
//! plain `async fn`. Register each flow with
//! [`ClientBuilder::flows`](crate::client::ClientBuilder::flows) or
//! [`flows`](crate::client::ClientBuilder::flows) (or
//! [`Router::flows`](crate::interaction::router::Router::flows)); the client
//! also needs a [`Store`](crate::store::Store) to keep the flows in and a
//! [`CustomIdSigner`](rda_rt::crypto::CustomIdSigner) to sign their
//! components.
//!
//! # How it works
//!
//! Rust cannot save a running `async fn`, so a flow is not kept in
//! memory between interactions. Instead every step has a key, and the
//! result of every step is recorded in the store. When the answer to a
//! prompt arrives, possibly in another process or after a restart, the
//! function runs again from the start: each step that has a recorded
//! result returns it at once, without showing anything or running any
//! work, until the function reaches the first step without one. That
//! step runs for real: a prompt is shown and the function is dropped
//! until it is answered; a [`once`](Flow::once) step runs its work and
//! records the result.
//!
//! This has three rules:
//!
//! - **Code between steps must be deterministic**: it may only depend on
//!   the flow's [`input`](Flow::input) and on step results. Read the
//!   time, random numbers and anything from outside inside a
//!   [`once`](Flow::once) step, whose result is recorded.
//! - **Side effects go into [`once`](Flow::once)**. Its result is
//!   recorded and returned on every later run, so the work runs once; a
//!   store that fails for a moment is asked again to save it. If
//!   the process dies after the work and before the record is written,
//!   it runs again: make it idempotent where that matters. The flow goes
//!   on from there with the user's next click on its message, a minute
//!   after the crash at the earliest.
//! - **Step keys are unique and stay in order.** A run that meets a
//!   different key where the record has another one ends the flow with an
//!   error. When a flow's steps change, raise its version: running
//!   instances of the old version then end with an "expired" note.
//!
//! # Answers and limits
//!
//! Only the user who started a flow may answer it, unless it is
//! [`shared`](FlowBuilder::shared); others get "This menu isn't yours."
//! Every prompt must be answered within the flow's
//! [`idle`](FlowBuilder::idle) time, and the whole flow ends at its
//! [`ttl`](FlowBuilder::ttl). A late answer ends the flow: its
//! components are removed and the user gets "This menu expired." A client
//! also ends flows on time when nobody clicks, even after a restart: it
//! runs the [`FlowTimeouts`] job by itself.
//! A click on an older prompt of the same flow is acknowledged and
//! ignored; one on the prompt behind a modal the user closed opens the
//! modal again (see [`Flow::modal`]).
//!
//! A flow started by an [ephemeral](macro@crate::command#ephemeral) command
//! answers only the user, in every prompt. [`Ui::ephemeral`] makes one
//! prompt that is a new message ephemeral.
//!
//! Components of flows carry custom IDs starting with `f:`, signed so they
//! cannot be forged. A flow may record at most 32 steps and 64 KiB of
//! results.
//!
//! # Tracing
//!
//! Every step a run reaches gets a `flow.step` span inside the span of
//! the interaction being answered, recording the flow's name (`flow`),
//! the instance ID (`instance`), the step's key (`step`) and kind
//! (`once`, `ask` or `modal`), and whether it was `replayed` (its
//! recorded result returned, no work done; the span only marks it) or
//! executed. The record keeps the trace context of the interaction that
//! started the instance; the steps of later turns, each answering an
//! interaction with a trace of its own, carry an OpenTelemetry link to
//! it (feature `otel-033`) and name its trace in `linked_trace_id`, so
//! the turns of one instance can be followed back to its start.
//!
//! # Testing
//!
//! `rda_test::flow::FlowHarness` (crate `rda-test`) drives a flow end to
//! end: it starts it from a command, answers its prompts, moves the test
//! clock past its deadlines and restarts the bot on the same store. With
//! the `test-util` feature, `inspect` reads an instance's saved state
//! for such tests.

#[cfg(feature = "test-util")]
mod inspect;
mod record;
mod route;
mod timeout;
mod turn;

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::interaction::{InteractionData, InteractionType};
use rda_model::json::{DeserializeOwned, Serialize};
use rda_model::raw::RawValue;
use rda_model::str::Str;
use rda_model::user::{Locale, User};
use tracing::Instrument as _;

#[cfg(feature = "test-util")]
pub use self::inspect::{FlowSnapshot, FlowStatus, inspect};
use self::record::StepKind;
pub use self::timeout::FlowTimeouts;
use self::turn::Turn;
pub(crate) use self::turn::{FlowRegistry, check, route_of};
use crate::error::{Error, Result};
use crate::interaction::IncomingInteraction;
use crate::interaction::component::parse_values;
use crate::interaction::ctx::{GUILD_ONLY, State};
use crate::interaction::modal::Modal;
use crate::interaction::resolved::Member;
use crate::interaction::view::Ui;
use crate::texts::{self, Translator};

/// The prefix of the custom IDs of flow components and modals.
pub const FLOW_PREFIX: &str = "f:";

/// How long a flow waits for each answer unless
/// [`FlowBuilder::idle`] says otherwise: 10 minutes.
pub const DEFAULT_FLOW_IDLE: Duration = Duration::from_secs(10 * 60);

/// How long a flow may run at most unless [`FlowBuilder::ttl`] says
/// otherwise: 24 hours.
pub const DEFAULT_FLOW_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Builds a [`FlowDef`]: the flow's name and version, its timeouts and
/// its body.
#[derive(Clone, Debug)]
#[must_use]
pub struct FlowBuilder {
    name: &'static str,
    version: u32,
    idle: Duration,
    ttl: Duration,
    shared: bool,
}

impl FlowBuilder {
    /// A flow saved under `name` (unique among the bot's flows: ASCII
    /// letters, digits, `_` and `-`, at most 32 characters) at `version`
    /// (from 1). Raise the version whenever the flow's steps change.
    pub const fn new(name: &'static str, version: u32) -> Self {
        Self {
            name,
            version,
            idle: DEFAULT_FLOW_IDLE,
            ttl: DEFAULT_FLOW_TTL,
            shared: false,
        }
    }

    /// How long each prompt waits for its answer. Default
    /// [`DEFAULT_FLOW_IDLE`]; at least one minute.
    pub const fn idle(mut self, idle: Duration) -> Self {
        self.idle = idle;
        self
    }

    /// How long the whole flow may run, from its start. Default
    /// [`DEFAULT_FLOW_TTL`].
    pub const fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Lets anyone answer the flow's prompts, not only the user who
    /// started it. While somebody has a form of the flow open, the clicks
    /// of the others are answered with a note.
    pub const fn shared(self) -> Self {
        self.shared_if(true)
    }

    /// Lets anyone answer like [`shared`](Self::shared) if `condition` is
    /// true and only the starting user if it is false.
    pub const fn shared_if(mut self, condition: bool) -> Self {
        self.shared = condition;
        self
    }

    /// The flow with `body`, which [`Ctx::start_flow`](crate::interaction::ctx::Ctx::start_flow) starts. The body
    /// runs again from the start for every answer; see the
    /// [module docs](self).
    pub fn run<F, Fut>(self, body: F) -> FlowDef
    where
        F: Fn(Flow) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        FlowDef(Arc::new(Def {
            builder: self,
            body: Box::new(move |flow| Box::pin(body(flow))),
        }))
    }
}

/// A flow: its settings and body. Built with [`FlowBuilder`]; cheap to
/// clone.
#[derive(Clone)]
pub struct FlowDef(Arc<Def>);

type Body = Box<dyn Fn(Flow) -> BoxFuture<'static, Result> + Send + Sync>;

struct Def {
    builder: FlowBuilder,
    body: Body,
}

impl FlowDef {
    /// The name the flow is saved under.
    pub fn name(&self) -> &'static str {
        self.0.builder.name
    }

    /// The flow's version.
    pub fn version(&self) -> u32 {
        self.0.builder.version
    }

    fn settings(&self) -> &FlowBuilder {
        &self.0.builder
    }
}

impl fmt::Debug for FlowDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FlowDef").field(&self.0.builder).finish()
    }
}

/// The user error for a flow outside a guild that asked for one.
fn guild_only() -> Error {
    Error::user_text(texts::GUILD_ONLY, GUILD_ONLY)
}

/// Something that names a flow: a [`FlowDef`] (or a reference to one), or
/// the unit struct a [`#[flow]`](macro@crate::flow) function becomes.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a flow",
    label = "expected a `#[flow]` function or a `FlowDef`",
    note = "put `#[flow(version = 1)]` on the function, or build a `FlowDef` with `FlowBuilder`; \
            several flows go in as a tuple of up to 16, and tuples nest"
)]
pub trait IntoFlow {
    /// The flow.
    fn into_flow(self) -> FlowDef;
}

impl IntoFlow for FlowDef {
    fn into_flow(self) -> FlowDef {
        self
    }
}

impl IntoFlow for &FlowDef {
    fn into_flow(self) -> FlowDef {
        self.clone()
    }
}

/// One flow or a tuple of up to 16 of them (tuples nest, so `((a, b), c)`
/// works for more), for
/// [`ClientBuilder::flows`](crate::client::ClientBuilder::flows).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a flow",
    label = "expected a `#[flow]` function or a `FlowDef`",
    note = "put `#[flow(version = 1)]` on the function, or build a `FlowDef` with `FlowBuilder`; \
            several flows go in as a tuple of up to 16, and tuples nest"
)]
pub trait IntoFlows {
    /// Each flow, in order.
    fn into_flows(self) -> Vec<FlowDef>;
}

impl<F: IntoFlow> IntoFlows for F {
    fn into_flows(self) -> Vec<FlowDef> {
        vec![self.into_flow()]
    }
}

macro_rules! tuples {
    ($first:ident $($rest:ident)*) => {
        impl<$first: IntoFlows, $($rest: IntoFlows),*> IntoFlows for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn into_flows(self) -> Vec<FlowDef> {
                let ($first, $($rest,)*) = self;
                let flows = $first.into_flows().into_iter();
                $(let flows = flows.chain($rest.into_flows());)*
                flows.collect()
            }
        }
        tuples!($($rest)*);
    };
    () => {};
}

tuples!(A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15 A16);

/// The answer to an [`ask`](Flow::ask) prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Answer {
    /// The action of the button or select that answered.
    pub action: String,
    /// The values chosen in a select menu; empty for a button.
    /// [`values_as`](Self::values_as) reads them as IDs or as the options
    /// of an enum.
    pub values: Vec<String>,
}

impl Answer {
    /// The values chosen in a select menu, parsed as `T`: IDs for a user,
    /// role, mentionable or channel select, and a `#[derive(Choice)]` enum
    /// or a number for a string select. Empty for a button.
    ///
    /// ```
    /// # use rda::flow::Answer;
    /// # use rda::prelude::*;
    /// fn chosen_roles(answer: &Answer) -> Result<Vec<RoleId>> {
    ///     answer.values_as()
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when a value is not a `T`: the menu offers
    /// something else than the code expects.
    pub fn values_as<T: FromStr>(&self) -> Result<Vec<T>> {
        parse_values(self.values.iter().map(String::as_str))
    }
}

/// The handle a flow's body works through: its steps, its input and the
/// current interaction. Cheap to clone.
#[derive(Clone)]
pub struct Flow {
    turn: Arc<Turn>,
}

impl fmt::Debug for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flow")
            .field("name", &self.turn.def.name())
            .field("id", &self.turn.id)
            .finish_non_exhaustive()
    }
}

impl Flow {
    /// The instance's ID, the same in every run.
    pub fn id(&self) -> &str {
        &self.turn.id
    }

    /// Whether the body is still reading recorded steps. Use it only for
    /// logging: code that behaves differently on replay breaks the flow.
    pub fn is_replay(&self) -> bool {
        self.turn.is_replay()
    }

    /// The interaction this run answers: the one that started the flow
    /// or answered its last prompt.
    pub fn interaction(&self) -> &IncomingInteraction {
        &self.turn.interaction
    }

    /// The user of the current interaction: the one who answered the last
    /// prompt, who need not have started a [shared](FlowBuilder::shared)
    /// flow.
    pub fn user_id(&self) -> UserId {
        self.turn.user
    }

    /// The user of the current interaction; see [`user_id`](Self::user_id).
    ///
    /// # Errors
    ///
    /// An internal error when Discord sent the user in a form RDA could not
    /// read.
    pub fn user(&self) -> Result<&User> {
        self.turn
            .interaction
            .invoker()
            .map(|invoker| &invoker.user)
            .ok_or_else(|| Error::internal("the interaction has no user"))
    }

    /// The server membership of the user of the current interaction, as
    /// Discord sent it with the interaction: nickname, roles and the
    /// permissions in the channel. A flow can go on for hours, so check here
    /// whether the user may still do what the flow does at its end.
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild, so
    /// `?` answers the user.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::flow::{Flow, FlowBuilder, FlowDef};
    /// use rda::prelude::*;
    ///
    /// fn lockdown() -> FlowDef {
    ///     FlowBuilder::new("lockdown", 1).run(async |flow: Flow| {
    ///         if !flow.confirm("sure", "Lock the whole server?").await? {
    ///             return flow.finish("Nothing was locked.").await;
    ///         }
    ///         ensure!(
    ///             flow.member()?.has_permission(Permissions::MANAGE_GUILD),
    ///             "You are no longer allowed to do this."
    ///         );
    ///         // .. lock the server ..
    ///         flow.finish("The server is locked.").await
    ///     })
    /// }
    /// # let _ = lockdown();
    /// ```
    pub fn member(&self) -> Result<&Member> {
        self.turn
            .interaction
            .invoker()
            .and_then(|invoker| invoker.member.as_ref())
            .ok_or_else(guild_only)
    }

    /// The guild the flow runs in.
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild, so
    /// `?` answers the user.
    pub fn guild_id(&self) -> Result<GuildId> {
        self.turn.interaction.core.guild_id.ok_or_else(guild_only)
    }

    /// The channel the flow runs in.
    pub fn channel_id(&self) -> ChannelId {
        self.turn.channel
    }

    /// The language the user of the current interaction has Discord set to;
    /// `None` when Discord sent none.
    pub fn locale(&self) -> Option<&Locale> {
        self.turn.interaction.details().locale.as_ref()
    }

    /// The guild's preferred language, for messages the whole server sees;
    /// `None` outside a guild.
    pub fn guild_locale(&self) -> Option<&Locale> {
        self.turn.interaction.details().guild_locale.as_ref()
    }

    /// The REST client, for Discord calls the flow has no helper for
    /// (see [`Ctx::http`](crate::interaction::ctx::Ctx::http)).
    pub fn http(&self) -> crate::context::ContextHttp<'_> {
        let turn = &self.turn.interaction;
        crate::context::ContextHttp::new(
            turn.responder.http(),
            turn.responder.outgoing_chain(),
            &turn.states,
        )
    }

    /// A shared value of the client, as a handler's `State<T>`.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when no value of type `T` was provided.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<State<T>> {
        self.turn.interaction.state()
    }

    /// The input the flow was started with
    /// ([`Ctx::start_flow_with`](crate::interaction::ctx::Ctx::start_flow_with)), the same in every run.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when it is not a `T`.
    pub fn input<T: DeserializeOwned>(&self) -> Result<T> {
        let mut json = self.turn.input();
        Ok(rda_model::json::from_slice(&mut json)?)
    }

    /// Runs `work` once and records its result: every later run of the
    /// body gets the recorded result without running `work` again. Put
    /// every side effect, and anything that is not the same in every run
    /// (the time, random numbers, reads from a database), in a `once`.
    ///
    /// The interaction is deferred automatically if `work` takes long, so
    /// a [`modal`](Self::modal) right after a slow `once` cannot be
    /// shown; ask something in between.
    ///
    /// # Errors
    ///
    /// The error of `work`. Nothing is recorded for it; a body that
    /// returns it (for example with `?`) ends the flow as failed, and the
    /// next click on one of its prompts is answered as expired. To let the
    /// user try again, handle the error inside the body instead of
    /// returning it. Also an error when the result does not serialize or
    /// the record cannot be saved, or an internal error when the body
    /// changed (see the [module docs](self)).
    ///
    /// A store that cannot be reached for a moment is no error: the result is
    /// saved again for about a second. After that the flow ends as failed
    /// although `work` was done, so an idempotent `work` is still the safe
    /// choice where a second run would do harm.
    pub async fn once<T, F, Fut>(&self, key: &str, work: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(mut json) = self.turn.step(key, StepKind::Once)? {
            return Ok(rda_model::json::from_slice(&mut json)?);
        }
        let span = self.turn.live_span(key, StepKind::Once);
        async {
            self.turn.allow_slow_work();
            let value = self.turn.holding(work()).await?;
            self.turn
                .record(key, StepKind::Once, rda_model::json::to_vec(&value)?)
                .await?;
            Ok(value)
        }
        .instrument(span)
        .await
    }

    /// Shows a prompt that `render` builds and waits for a click on one
    /// of its buttons or a choice in one of its selects. Name the actions
    /// with [`Ui::buttons`] and [`Ui::select`]; action names must not
    /// contain `:` and must be short (about 60 characters fit).
    ///
    /// The prompt replaces the message of the component that was
    /// answered, or is sent as a new message after a command or a modal
    /// opened by one.
    ///
    /// # Errors
    ///
    /// An error when the prompt cannot be saved or sent, or when the body
    /// changed (see the [module docs](self)).
    pub async fn ask(&self, key: &str, render: impl FnOnce(&mut Ui)) -> Result<Answer> {
        if let Some(mut json) = self.turn.step(key, StepKind::Ask)? {
            let (action, values) = rda_model::json::from_slice(&mut json)?;
            return Ok(Answer { action, values });
        }
        let span = self.turn.live_span(key, StepKind::Ask);
        self.turn.prompt(key, render).instrument(span).await
    }

    /// Asks with one button per variant of the `#[derive(Choice)]` enum `T`,
    /// labelled with its name, and returns the variant that was clicked. See
    /// [`ask`](Self::ask).
    ///
    /// The enum is one of strings (the default of the derive), with at most
    /// 25 variants. What is saved is the variant's value: a flow that is
    /// open while a new version of the bot renames it fails, as after any
    /// other change of the body.
    ///
    /// # Errors
    ///
    /// As for [`ask`](Self::ask).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// #[derive(Choice)]
    /// enum Plan {
    ///     Basic,
    ///     Pro,
    /// }
    ///
    /// #[flow(version = 1)]
    /// async fn ticket(flow: Flow) -> Result {
    ///     let text = match flow.pick("plan", "Which plan are you on?").await? {
    ///         Plan::Basic => "We answer within two days.",
    ///         Plan::Pro => "We answer today.",
    ///     };
    ///     flow.finish(text).await
    /// }
    /// # let _ = ticket;
    /// ```
    pub async fn pick<T: crate::interaction::modal::StringChoice>(
        &self,
        key: &str,
        content: impl Into<Str>,
    ) -> Result<T> {
        let value = self.choose(key, content, T::OPTIONS).await?;
        T::from_value(&value).ok_or_else(|| {
            Error::internal(format!(
                "the answer `{value}` to `{key}` is not a choice of the enum any more"
            ))
        })
    }

    /// Asks with one button per `(label, value)` and returns the value of
    /// the button clicked: for choices that only the running bot knows. For
    /// fixed ones, [`pick`](Self::pick) gives an enum. See
    /// [`ask`](Self::ask).
    ///
    /// # Errors
    ///
    /// As for [`ask`](Self::ask).
    pub async fn choose(
        &self,
        key: &str,
        content: impl Into<Str>,
        choices: &[(&str, &str)],
    ) -> Result<String> {
        let content = content.into();
        let answer = self
            .ask(key, |ui| {
                ui.content(content);
                ui.buttons(choices.iter().copied());
            })
            .await?;
        Ok(answer.action)
    }

    /// Asks a yes-or-no question with the buttons "Yes" and "No", in the
    /// user's language where the client has these [`texts`]. See
    /// [`ask`](Self::ask).
    ///
    /// # Errors
    ///
    /// As for [`ask`](Self::ask).
    pub async fn confirm(&self, key: &str, content: impl Into<Str>) -> Result<bool> {
        let interaction = self.interaction();
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let yes = translator.show_key(texts::CONFIRM_YES, "Yes");
        let no = translator.show_key(texts::CONFIRM_NO, "No");
        let answer = self
            .choose(key, content, &[(&yes, "yes"), (&no, "no")])
            .await?;
        Ok(answer == "yes")
    }

    /// Shows the modal `M` as the answer to the current interaction and
    /// waits for its submission. `M` is serialized into the record, so it
    /// derives `serde`'s traits besides [`Modal`].
    ///
    /// A modal can only be the first answer to a command or a click: not
    /// to a modal submission, and not after a slow [`once`](Self::once).
    ///
    /// A user may close the modal, which Discord does not tell. The last
    /// [`ask`](Self::ask) is still on their screen then, and a click on it
    /// opens the modal again, or takes the answer back for another one
    /// (unless a [`once`](Self::once) has worked with it already). The same
    /// goes for a value that `M` refuses with a message for the user, such as
    /// text in a number field: the user gets the message, and the flow waits
    /// for the modal again. After a modal that a command opened right away
    /// there is nothing to click: a refused value ends the flow, and a closed
    /// modal leaves it to its [`idle`](FlowBuilder::idle) time.
    ///
    /// # Errors
    ///
    /// An internal error when the current interaction cannot be answered
    /// with a modal, and as for [`ask`](Self::ask).
    pub async fn modal<M: Modal + Serialize + DeserializeOwned>(&self, key: &str) -> Result<M> {
        if let Some(mut json) = self.turn.step(key, StepKind::Modal)? {
            let data: RawValue = rda_model::json::from_slice(&mut json)?;
            let data = InteractionData::parse(InteractionType::ModalSubmit, Some(data));
            return match M::read(&self.turn.interaction.with_data(data)) {
                Ok(form) => Ok(form),
                Err(error) => self.turn.refuse(key, error).await,
            };
        }
        let span = self.turn.live_span(key, StepKind::Modal);
        self.turn.show_modal::<M>(key).instrument(span).await
    }

    /// Ends the flow: answers the current interaction with `reply`, in
    /// place of the last prompt when there is one: its buttons, text and
    /// embeds go away, also those that `reply` has none of. Later answers
    /// to the flow's prompts get the expired note. Return its result from
    /// the body; a body that returns without calling it ends the flow too.
    ///
    /// # Errors
    ///
    /// An error when the record cannot be saved or the answer cannot be
    /// sent.
    pub async fn finish(&self, reply: impl Into<Reply>) -> Result {
        self.turn.finish(reply.into()).await
    }
}

impl crate::interaction::ctx::Ctx {
    /// Starts `flow` for the invoking user, without input. The flow's
    /// first prompt answers this interaction, so start it before
    /// answering in any other way (and use `defer = off` on a command
    /// whose flow opens with a [`modal`](Flow::modal)).
    ///
    /// Started from a `#[component]` handler, the flow goes on in the
    /// message that was clicked. Started from an action of a View, it sends
    /// a message of its own, and the View stays as it is.
    ///
    /// # Errors
    ///
    /// An internal error when the flow is not registered, the client has
    /// no store or signer, or for a prefix command; and the errors of the
    /// flow's first run.
    pub async fn start_flow(&self, flow: impl IntoFlow) -> Result {
        self.start_flow_with(flow, &()).await
    }

    /// Starts `flow` with `input`, which the body reads with
    /// [`Flow::input`]. See [`start_flow`](Self::start_flow).
    ///
    /// # Errors
    ///
    /// As for [`start_flow`](Self::start_flow), and when `input` does not
    /// serialize.
    pub async fn start_flow_with<T: Serialize + ?Sized>(
        &self,
        flow: impl IntoFlow,
        input: &T,
    ) -> Result {
        let interaction = self.interaction().ok_or_else(Error::needs_interaction)?;
        let input = rda_model::json::to_vec(input)?;
        Turn::start(&flow.into_flow(), interaction.clone(), input).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_flows_go_in_as_a_nested_tuple() {
        let flow = |name| FlowBuilder::new(name, 1).run(async |_: Flow| Ok(()));
        let flows = ((flow("a"), flow("b")), flow("c")).into_flows();
        let names: Vec<_> = flows.iter().map(FlowDef::name).collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn shared_with_a_condition_matches_the_plain_setter() {
        assert!(FlowBuilder::new("survey", 1).shared_if(true).shared);
        assert!(
            !FlowBuilder::new("survey", 1)
                .shared()
                .shared_if(false)
                .shared
        );
    }
}
