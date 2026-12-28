//! Collectors: waiting, inside a handler, for the next click on a message
//! or the submission of a modal.
//!
//! In a handler, wait through the context: [`Ctx::wait_for_component`]
//! for one click, [`Ctx::collect_components`] for several. Both return
//! the clicks as [`ComponentCtx`]s, ready to be answered:
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Asks before doing something
//! #[command]
//! async fn reset(ctx: Ctx) -> Result {
//!     let question = ctx
//!         .reply(
//!             Reply::new()
//!                 .content("Reset all settings?")
//!                 .component(Component::row([Button::danger("Reset", "reset-confirm")])),
//!         )
//!         .await?;
//!     // Waits on this message only: another use of the command at the
//!     // same time sends its own message, with its own wait.
//!     let click = question
//!         .wait_for_click()
//!         .only_invoker()
//!         .timeout(mins(1))
//!         .await?;
//!     match click {
//!         Some(click) => click.update(Reply::new().content("Settings reset.")).await?,
//!         None => ctx.followup("No answer; nothing was reset.").await?,
//!     };
//!     Ok(())
//! }
//! ```
//!
//! A [`ComponentCollector`] registers with the client's waiter registry
//! the moment it is created, so a click that arrives before the first
//! `next().await` is not lost. A wait built from a handler's context
//! registers when it is awaited (or [`stream`](CollectComponents::stream)
//! is called), with every filter set by then, so no click is taken under
//! a filter that was still being set; send the message first, then wait.
//!
//! The client offers every interaction to the registry before any handler
//! sees it; an interaction a collector takes does not reach the handler, and
//! one no collector takes goes on to the handlers as usual. Collectors
//! always have a timeout (at most 15 minutes), run on the client's clock,
//! unregister when dropped and end at once when the client shuts down.
//!
//! A prefix command that runs again because its message was edited ends the
//! waits of the run before, as if their time was up: that run's message now
//! shows the new answer.
//!
//! A wait on a message ([`ComponentSource::Message`]) also ends when that
//! message is deleted, alone or in a bulk delete, instead of holding the
//! handler until its timeout. The bot learns of it with the
//! `GUILD_MESSAGES` or `DIRECT_MESSAGES` intent only. Discord sends no
//! such event for a dismissed ephemeral message, nor for the messages of a
//! deleted channel, thread or server, so keep the timeout.
//!
//! A wait by custom ID (`ctx.wait_for_component("reset-confirm")`) is
//! not tied to one message or one use of the command: when two users run
//! the command at once, both messages carry the same custom ID and the
//! first wait can take the clicks on either. Wait on the sent message
//! instead ([`ReplyHandle::wait_for_click`], or a [`MessageId`]), or make
//! the custom ID unique to the use, for example with the interaction's
//! ID: `format!("reset-confirm:{}", interaction.core.id)`.
//!
//! The interactions a collector returns still need an answer: use their
//! [`responder`](super::IncomingInteraction::responder) (the automatic defer covers
//! them like any other interaction). Those a wait of a [`Ctx`] takes are
//! answered like its own: ephemerally by default when the command is
//! `ephemeral`, and through the same outgoing middleware.
//!
//! [`Ctx::wait_for_component`]: super::ctx::Ctx::wait_for_component
//! [`Ctx::collect_components`]: super::ctx::Ctx::collect_components
//! [`ReplyHandle::wait_for_click`]: super::reply::ReplyHandle::wait_for_click

use std::fmt;
use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};
use rda_gateway::waiter::{MAX_TIMEOUT, Mode, Subscription, WaitKey, WaitOptions};
use rda_model::id::{MessageId, UserId};
use rda_model::interaction::InteractionType;
use rda_model::message::Message;

#[doc(inline)]
pub use rda_gateway::waiter::{CapacityExceeded, EndReason, Registry};

use super::component::{ComponentCtx, ComponentId};
use super::ctx::Ctx;
use super::one_use::Taker;
use super::prefix::edits::Run;
use super::{IncomingInteraction, InteractionCore};
use crate::error::{Error, Result};
use crate::sync::SharedFn;

/// The default time a collector waits: five minutes.
pub const DEFAULT_COLLECTOR_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Collects component interactions (button clicks, select choices) on one
/// message.
#[derive(Debug)]
pub struct ComponentCollector {
    subscription: Subscription<IncomingInteraction>,
}

/// What a [`ComponentCollector`] accepts.
#[derive(Clone, Debug)]
#[must_use]
pub struct CollectorOptions {
    user: Option<UserId>,
    timeout: Duration,
    max: Option<u32>,
}

impl Default for CollectorOptions {
    fn default() -> Self {
        Self {
            user: None,
            timeout: DEFAULT_COLLECTOR_TIMEOUT,
            max: None,
        }
    }
}

impl CollectorOptions {
    /// Every component interaction on the message, for five minutes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only interactions from `user`; others go on to the handlers.
    pub fn user(mut self, user: UserId) -> Self {
        self.user = Some(user);
        self
    }

    /// Waits at most `timeout` (at most 15 minutes), and in a handler of an
    /// interaction not past the end of its own time.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Ends after `max` interactions.
    pub fn max(mut self, max: u32) -> Self {
        self.max = Some(max);
        self
    }
}

impl ComponentCollector {
    /// Starts collecting component interactions on `message`.
    ///
    /// # Errors
    ///
    /// [`CapacityExceeded`] when too many collectors are open.
    pub fn new(
        waiters: &Registry<IncomingInteraction>,
        message: MessageId,
        options: CollectorOptions,
    ) -> Result<Self, CapacityExceeded> {
        let user = options.user;
        let mut wait = WaitOptions::new(
            Mode::Exclusive,
            vec![WaitKey::Message(message)],
            crate::waiting::capped(options.timeout),
        )
        .filter(move |interaction: &IncomingInteraction| {
            let core = &interaction.core;
            core.kind == InteractionType::MessageComponent
                && core.message_id == Some(message)
                && user.is_none_or(|user| core.user_id == Some(user))
        });
        if let Some(user) = user {
            wait = wait.user(user);
        }
        if let Some(max) = options.max {
            wait = wait.max_items(max);
        }
        Ok(Self {
            subscription: waiters.subscribe(wait)?,
        })
    }

    /// The next interaction, or `None` once the collector ended (see
    /// [`end_reason`](Self::end_reason)).
    pub async fn next(&mut self) -> Option<IncomingInteraction> {
        crate::waiting::waiting(self.subscription.next()).await
    }

    /// Why the collector ended, once it has.
    pub fn end_reason(&self) -> Option<EndReason> {
        self.subscription.end_reason()
    }
}

/// Waits for the next component interaction on `message`, from `user` if
/// given. `None` when `timeout` passes first.
///
/// # Errors
///
/// [`CapacityExceeded`] when too many collectors are open.
pub async fn wait_for_component(
    waiters: &Registry<IncomingInteraction>,
    message: MessageId,
    user: Option<UserId>,
    timeout: Duration,
) -> Result<Option<IncomingInteraction>, CapacityExceeded> {
    let mut options = CollectorOptions::new().timeout(timeout).max(1);
    if let Some(user) = user {
        options = options.user(user);
    }
    let mut collector = ComponentCollector::new(waiters, message, options)?;
    Ok(collector.next().await)
}

/// Registers a wait for `user` to submit the modal with `custom_id`, and
/// returns the future of it: `None` when `timeout` passes first (the user
/// closed the modal, or never sent it).
///
/// The wait starts with this call, not with the `.await`. Call it, open the
/// modal, then await the future: however late that is, a submission that came
/// meanwhile is not missed. Dropping the future ends the wait.
///
/// # Errors
///
/// [`CapacityExceeded`] when too many collectors are open.
pub fn wait_for_modal(
    waiters: &Registry<IncomingInteraction>,
    custom_id: &str,
    user: UserId,
    timeout: Duration,
) -> Result<impl Future<Output = Option<IncomingInteraction>> + use<>, CapacityExceeded> {
    let mut subscription = modal_subscription(waiters, custom_id, user, timeout)?;
    Ok(async move { crate::waiting::waiting(subscription.next()).await })
}

/// Registers a wait for `user` to submit the modal with `custom_id`, at
/// once; the submission is the subscription's next item.
pub(crate) fn modal_subscription(
    waiters: &Registry<IncomingInteraction>,
    custom_id: &str,
    user: UserId,
    timeout: Duration,
) -> Result<Subscription<IncomingInteraction>, CapacityExceeded> {
    let expected = custom_id.to_owned();
    let wait = WaitOptions::new(
        Mode::Exclusive,
        vec![WaitKey::CustomId(custom_id.to_owned())],
        crate::waiting::capped(timeout),
    )
    .user(user)
    .max_items(1)
    .filter(move |interaction: &IncomingInteraction| {
        let core = &interaction.core;
        core.kind == InteractionType::ModalSubmit
            && core.custom_id.as_deref() == Some(expected.as_str())
            && core.user_id == Some(user)
    });
    waiters.subscribe(wait)
}

/// Where [`Ctx::wait_for_component`](super::ctx::Ctx::wait_for_component)
/// and [`Ctx::collect_components`](super::ctx::Ctx::collect_components)
/// look for clicks: on one message, or on the components with one custom
/// ID.
///
/// It converts from a [`MessageId`] or a sent [`Message`] (every component
/// on that message), and from a custom ID as `&str`, `String` or
/// [`ComponentId`] (that component, on any message). Waiting by custom ID
/// also works when Discord did not return the sent message; give such
/// components an ID no `#[component]` handler routes, or the handler gets
/// the clicks nobody waits for. Such a wait takes the clicks on every
/// message with the custom ID, so make the ID unique to the use (see the
/// [module docs](self)).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ComponentSource {
    /// Every component on the message.
    Message(MessageId),
    /// The component with this custom ID, on any message.
    CustomId(String),
}

impl ComponentSource {
    fn key(&self) -> WaitKey {
        match self {
            Self::Message(message) => WaitKey::Message(*message),
            Self::CustomId(custom_id) => WaitKey::CustomId(custom_id.clone()),
        }
    }

    fn matches(&self, core: &InteractionCore) -> bool {
        match self {
            Self::Message(message) => core.message_id == Some(*message),
            Self::CustomId(custom_id) => core.custom_id.as_deref().is_some_and(|clicked| {
                clicked == custom_id || prompt_of(clicked) == Some(custom_id.as_str())
            }),
        }
    }
}

/// What the custom IDs of all the buttons of a confirmation or a paginator
/// start with (see [`Ctx::next_prompt`]): one wait for it, registered before
/// the message is sent, takes the clicks on each of them. `None` for the custom
/// IDs of anything else.
pub(crate) fn prompt_of(custom_id: &str) -> Option<&str> {
    if !custom_id.starts_with("rda:confirm:") && !custom_id.starts_with("rda:page:") {
        return None;
    }
    let (prompt, button) = custom_id.split_at(custom_id.rfind(':')? + 1);
    (!button.is_empty()).then_some(prompt)
}

impl From<MessageId> for ComponentSource {
    fn from(message: MessageId) -> Self {
        Self::Message(message)
    }
}

impl From<&Message> for ComponentSource {
    fn from(message: &Message) -> Self {
        Self::Message(message.id)
    }
}

impl From<&str> for ComponentSource {
    fn from(custom_id: &str) -> Self {
        Self::CustomId(custom_id.to_owned())
    }
}

impl From<String> for ComponentSource {
    fn from(custom_id: String) -> Self {
        Self::CustomId(custom_id)
    }
}

impl From<ComponentId> for ComponentSource {
    fn from(custom_id: ComponentId) -> Self {
        Self::CustomId(custom_id.into())
    }
}

impl From<&ComponentId> for ComponentSource {
    fn from(custom_id: &ComponentId) -> Self {
        Self::CustomId(custom_id.as_str().to_owned())
    }
}

type InteractionFilter = Arc<dyn for<'a> SharedFn<&'a IncomingInteraction, bool>>;

/// The filters of a component wait besides its source.
#[derive(Clone, Default)]
struct Criteria {
    user: Option<UserId>,
    filter: Option<InteractionFilter>,
}

/// A component wait being built: registered once its filters are all
/// set, at the `.await` or `stream`.
pub(crate) struct Pending {
    waiters: Registry<IncomingInteraction>,
    source: ComponentSource,
    criteria: Criteria,
    /// The user who invoked the handler, for `only_invoker` and the cap
    /// of open waits; `None` for a wait in an event handler.
    invoker: Option<UserId>,
    clock: Arc<dyn Clock>,
    started: Mono,
    taker: Taker,
    /// For a prefix command with edit tracking: the wait ends when the
    /// command runs again.
    run: Option<Run>,
}

/// Registers a wait for clicks on `source` that `criteria` accept,
/// counted against `invoker`'s cap, or without one against the cap of the
/// only user it takes clicks from.
fn subscribe(
    waiters: &Registry<IncomingInteraction>,
    source: &ComponentSource,
    invoker: Option<UserId>,
    criteria: Criteria,
    run: Option<Run>,
) -> Result<Subscription<IncomingInteraction>> {
    let source = source.clone();
    let counted = invoker.or(criteria.user);
    let mut wait = WaitOptions::new(Mode::Exclusive, vec![source.key()], MAX_TIMEOUT).filter(
        move |interaction: &IncomingInteraction| {
            let core = &interaction.core;
            core.kind == InteractionType::MessageComponent
                && source.matches(core)
                && run.as_ref().is_none_or(|run| !run.is_over())
                && criteria.user.is_none_or(|user| core.user_id == Some(user))
                && criteria
                    .filter
                    .as_ref()
                    .is_none_or(|filter| filter(interaction))
        },
    );
    if let Some(user) = counted {
        wait = wait.user(user);
    }
    waiters.subscribe(wait).map_err(|_| {
        Error::capacity_exceeded(
            "too many open menus and waits; let some finish before opening another",
        )
    })
}

/// Watches what the bot's handlers write on a message while a paginator
/// shows its pages there: clicks on the pages' own components, and the forms
/// they open, go to those handlers.
#[derive(Debug)]
pub(crate) struct Watch {
    /// Takes nothing: its filter only looks.
    _subscription: Subscription<IncomingInteraction>,
    seen: Arc<std::sync::Mutex<Vec<super::Responder>>>,
}

impl Watch {
    /// Watches the interactions from `message` that no wait takes. `None`
    /// when there is no room for another wait.
    pub(crate) fn new(ctx: &Ctx, message: MessageId) -> Option<Self> {
        let pending = register(ctx, ComponentSource::Message(message)).ok()?;
        let seen = Arc::<std::sync::Mutex<Vec<super::Responder>>>::default();
        let watched = Arc::clone(&seen);
        let wait = WaitOptions::new(
            Mode::Exclusive,
            vec![WaitKey::Message(message)],
            MAX_TIMEOUT,
        )
        .filter(move |interaction: &IncomingInteraction| {
            if interaction.core.message_id == Some(message) {
                let mut seen = watched
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Only the last ones matter; old ones are done.
                if seen.len() >= 32 {
                    seen.remove(0);
                }
                seen.push(interaction.responder.clone());
            }
            false
        });
        Some(Self {
            _subscription: pending.waiters.subscribe(wait).ok()?,
            seen,
        })
    }

    /// Whether a handler updated the message since the last
    /// [`forget`](Self::forget), and if so, whether its components too.
    pub(crate) fn updated(&self) -> Option<bool> {
        let seen = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.iter()
            .filter_map(super::Responder::updated)
            .reduce(|one, other| one || other)
    }

    /// Forgets what was written so far, since a new page replaced it.
    pub(crate) fn forget(&self) {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|responder| responder.updated().is_none());
    }
}

/// Starts a wait for clicks on `source`, counted against the invoking
/// user's cap once it is registered.
///
/// A prefix command has no interaction of its own, but a click on a
/// message it sent is one: its wait goes to the running client's
/// collectors, reached through the router.
pub(crate) fn register(ctx: &Ctx, source: ComponentSource) -> Result<Pending> {
    let waiters = match ctx.origin().interaction() {
        Some(interaction) => interaction.waiters.clone(),
        None => super::background::components_of(ctx.states()).map(|found| found.waiters),
    };
    let mut pending = pending(waiters, source, Some(ctx.user_id()), Taker::of(ctx))?;
    pending.run = ctx.run().cloned();
    Ok(pending)
}

/// Takes every submission of the form `custom_id`, whoever sends it, for as
/// long as a wait may last.
pub(crate) fn submissions(
    ctx: &Ctx,
    custom_id: String,
) -> Result<Subscription<IncomingInteraction>> {
    let waiters = register(ctx, ComponentSource::CustomId(custom_id.clone()))?.waiters;
    let key = WaitKey::CustomId(custom_id.clone());
    let wait = WaitOptions::new(Mode::Exclusive, vec![key], MAX_TIMEOUT)
        .user(ctx.user_id())
        .filter(move |interaction: &IncomingInteraction| {
            let core = &interaction.core;
            core.kind == InteractionType::ModalSubmit
                && core.custom_id.as_deref() == Some(custom_id.as_str())
        });
    waiters.subscribe(wait).map_err(|_| {
        Error::capacity_exceeded(
            "too many open menus and waits; let some finish before opening another",
        )
    })
}

/// Starts a wait for clicks on `source` in an event handler, whose shared
/// values are `states`: nobody invoked it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn register_in_event(
    states: &super::ctx::States,
    source: ComponentSource,
) -> Result<Pending> {
    let waiters = super::background::components_of(states).map(|found| found.waiters);
    pending(waiters, source, None, Taker::event(states))
}

fn pending(
    waiters: Option<Registry<IncomingInteraction>>,
    source: ComponentSource,
    invoker: Option<UserId>,
    taker: Taker,
) -> Result<Pending> {
    let waiters = waiters.ok_or_else(|| {
        Error::internal(
            "waiting for a component needs the gateway client's collectors; handle the click \
             with a `#[component]` handler instead",
        )
    })?;
    let clock = Arc::clone(waiters.clock());
    Ok(Pending {
        waiters,
        source,
        criteria: Criteria::default(),
        invoker,
        started: clock.mono(),
        clock,
        taker,
        run: None,
    })
}

/// The builder methods both component waits share.
macro_rules! component_filters {
    () => {
        /// Takes only clicks by the user who invoked the handler; others'
        /// clicks go on to the handlers as if nobody waited.
        ///
        /// Nobody invokes an event handler: a wait started from its
        /// [`EventCtx`](crate::event::EventCtx) fails with an internal
        /// error then. Name the user with [`user`](Self::user) there.
        pub fn only_invoker(mut self) -> Self {
            match self.pending.as_ref().map(|pending| pending.invoker) {
                Ok(Some(user)) => self.user(user),
                Ok(None) => {
                    self.pending = Err(Error::internal(
                        "`only_invoker` in an event handler, which nobody invoked; name the user \
                         who may click with `.user(..)`",
                    ));
                    self
                }
                Err(_) => self,
            }
        }

        /// Takes only clicks by `user`; others' clicks go on to the
        /// handlers as if nobody waited.
        pub fn user(mut self, user: UserId) -> Self {
            if let Ok(pending) = &mut self.pending {
                pending.criteria.user = Some(user);
            }
            self
        }

        /// Takes only clicks `filter` accepts, in addition to the other
        /// filters (a later call replaces an earlier filter). It runs for
        /// every click on the source while the wait is open, so keep it
        /// quick; a filter that panics ends the wait.
        pub fn filter(
            mut self,
            filter: impl Fn(&IncomingInteraction) -> bool + MaybeSend + MaybeSync + 'static,
        ) -> Self {
            if let Ok(pending) = &mut self.pending {
                pending.criteria.filter = Some(Arc::new(filter));
            }
            self
        }

        /// How long to wait, counted from the call that started the wait;
        /// default five minutes ([`DEFAULT_COLLECTOR_TIMEOUT`]), at most 15
        /// minutes. In the handler of an interaction the wait ends shortly
        /// before the handler's own time limit (14 minutes), so that it can
        /// still answer.
        pub fn timeout(mut self, timeout: Duration) -> Self {
            self.timeout = timeout.min(MAX_TIMEOUT);
            self
        }
    };
}

/// A wait for one click, from
/// [`Ctx::wait_for_component`](super::ctx::Ctx::wait_for_component).
/// `.await` it for the click; `None` means nobody clicked in time.
#[must_use = "a wait does nothing until it is awaited"]
pub struct WaitForComponent {
    pending: Result<Pending>,
    timeout: Duration,
}

impl WaitForComponent {
    pub(crate) fn new(ctx: &Ctx, source: ComponentSource) -> Self {
        Self::registered(register(ctx, source))
    }

    /// A wait whose registration gave `pending`; an error surfaces at the
    /// `.await`.
    pub(crate) fn registered(pending: Result<Pending>) -> Self {
        Self {
            pending,
            timeout: DEFAULT_COLLECTOR_TIMEOUT,
        }
    }

    component_filters!();
}

impl fmt::Debug for WaitForComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitForComponent")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for WaitForComponent {
    type Output = Result<Option<ComponentCtx>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The click, or `None` when the timeout passed first, the message was
    /// deleted or the client shut down (not an error).
    ///
    /// # Errors
    ///
    /// An internal error outside a gateway client (whose interaction
    /// worker alone feeds waits), and
    /// [`ErrorKind::CapacityExceeded`](crate::error::ErrorKind::CapacityExceeded)
    /// when the invoking user or the process has too many waits open.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut stream = ComponentStream::new(self.pending?, self.timeout, None, 1)?;
            Ok(stream.next().await)
        })
    }
}

/// A collection of clicks, from
/// [`Ctx::collect_components`](super::ctx::Ctx::collect_components). It
/// ends at the first of: [`max`](Self::max) clicks, the
/// [`timeout`](Self::timeout), no click for the [`idle`](Self::idle) time,
/// or the client's shutdown. `.await` it for every click at the end, or
/// take them one at a time with [`stream`](Self::stream).
#[must_use = "a collection does nothing until it is awaited"]
pub struct CollectComponents {
    pending: Result<Pending>,
    timeout: Duration,
    idle: Option<Duration>,
    max: u32,
}

impl CollectComponents {
    pub(crate) fn new(ctx: &Ctx, source: ComponentSource) -> Self {
        Self::registered(register(ctx, source))
    }

    /// A collection whose registration gave `pending`; an error surfaces
    /// at the `.await` or at [`stream`](Self::stream).
    pub(crate) fn registered(pending: Result<Pending>) -> Self {
        Self {
            pending,
            timeout: DEFAULT_COLLECTOR_TIMEOUT,
            idle: None,
            max: u32::MAX,
        }
    }

    component_filters!();

    /// Ends after `max` clicks.
    pub fn max(mut self, max: u32) -> Self {
        self.max = max;
        self
    }

    /// Ends when no click came for `idle`; the time restarts on every
    /// click.
    pub fn idle(mut self, idle: Duration) -> Self {
        self.idle = Some(idle);
        self
    }

    /// The clicks one at a time, as they arrive. The same limits apply;
    /// [`ComponentStream::next`] gives `None` once one is reached.
    ///
    /// # Errors
    ///
    /// As for awaiting the collection: outside a gateway client, or when
    /// too many waits are open.
    pub fn stream(self) -> Result<ComponentStream> {
        ComponentStream::new(self.pending?, self.timeout, self.idle, self.max)
    }
}

impl fmt::Debug for CollectComponents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectComponents")
            .field("timeout", &self.timeout)
            .field("idle", &self.idle)
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CollectComponents {
    type Output = Result<Vec<ComponentCtx>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The clicks, in the order they arrived; possibly none. Answer each
    /// (an unanswered click is deferred automatically, but the user sees
    /// no change).
    ///
    /// # Errors
    ///
    /// An internal error outside a gateway client, and
    /// [`ErrorKind::CapacityExceeded`](crate::error::ErrorKind::CapacityExceeded)
    /// when too many waits are open.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut stream = self.stream()?;
            let mut clicks = Vec::new();
            while let Some(click) = stream.next().await {
                clicks.push(click);
            }
            Ok(clicks)
        })
    }
}

/// What one wait in [`ComponentStream::next`] gave.
// Lives for one loop turn on the stack, so boxing the click would only
// add an allocation per click.
#[allow(clippy::large_enum_variant)]
enum Next {
    Item(Option<IncomingInteraction>),
    Ended(EndReason),
}

/// Collected clicks one at a time, from [`CollectComponents::stream`].
/// Dropping it ends the collection; clicks after that go to the handlers.
pub struct ComponentStream {
    subscription: Option<Subscription<IncomingInteraction>>,
    clock: Arc<dyn Clock>,
    deadline: Mono,
    idle: Option<Duration>,
    left: u32,
    taker: Taker,
    run: Option<Run>,
    end: Option<EndReason>,
}

impl ComponentStream {
    /// Registers the wait `pending` describes, with all its filters.
    fn new(pending: Pending, timeout: Duration, idle: Option<Duration>, max: u32) -> Result<Self> {
        let Pending {
            waiters,
            source,
            criteria,
            invoker,
            clock,
            started,
            taker,
            run,
        } = pending;
        let subscription = if max == 0 {
            None
        } else {
            Some(subscribe(
                &waiters,
                &source,
                invoker,
                criteria,
                run.clone(),
            )?)
        };
        let now = clock.mono();
        let left = started
            .saturating_add(timeout)
            .saturating_duration_since(now);
        let mut stream = Self {
            subscription,
            deadline: now.saturating_add(crate::waiting::capped(left)),
            clock,
            idle,
            left: max,
            taker,
            run,
            end: None,
        };
        if max == 0 {
            stream.finish(EndReason::Max);
        }
        Ok(stream)
    }

    /// The run of the prefix command it belongs to, with edit tracking.
    pub(crate) fn run(&self) -> Option<&Run> {
        self.run.as_ref()
    }

    /// Starts the timeout again: the collection ends `timeout` from now (at
    /// most 15 minutes), however long it has been waiting. Does nothing
    /// once it ended.
    ///
    /// For a game that gives each move its own time, or a menu that stays
    /// open while it is used. An [`idle`](CollectComponents::idle) time
    /// needs no restart: every click starts it again. The time limit of the
    /// handler itself still applies.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Starts a game of three moves
    /// #[command]
    /// async fn play(ctx: Ctx) -> Result {
    ///     let sent = ctx
    ///         .reply("Your move!")
    ///         .component(Component::row([Button::primary("Move", "play-move")]))
    ///         .await?
    ///         .message()
    ///         .await?;
    ///     let mut moves = ctx.collect_components(&sent).timeout(secs(30)).max(3).stream()?;
    ///     while let Some(click) = moves.next().await {
    ///         click.update("Next move!").await?;
    ///         // The next player has 30 seconds, too.
    ///         moves.restart(secs(30));
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = play;
    /// ```
    pub fn restart(&mut self, timeout: Duration) {
        let timeout = crate::waiting::capped(timeout.min(MAX_TIMEOUT));
        self.deadline = self.clock.mono().saturating_add(timeout);
        if let Some(subscription) = &mut self.subscription {
            subscription.restart(timeout);
        }
    }

    /// The next click, or `None` once the collection ended (see
    /// [`end_reason`](Self::end_reason)); later calls give `None` too.
    pub async fn next(&mut self) -> Option<ComponentCtx> {
        loop {
            let clock = &self.clock;
            let idle_time = self.idle;
            let deadline = self.deadline;
            let subscription = self.subscription.as_mut()?;
            let idle = async {
                match idle_time {
                    Some(idle) => clock.sleep(idle).await,
                    None => std::future::pending().await,
                }
            };
            let run = self.run.as_ref();
            let superseded = async {
                match run {
                    Some(run) => run.over().await,
                    None => std::future::pending().await,
                }
            };
            let next = crate::waiting::waiting(async {
                tokio::select! {
                    // A click already delivered wins over a timer that
                    // fired at the same time: it was taken from the
                    // handlers.
                    biased;
                    item = subscription.next() => Next::Item(item),
                    () = clock.sleep_until(deadline) => Next::Ended(EndReason::Timeout),
                    () = idle => Next::Ended(EndReason::Idle),
                    () = superseded => Next::Ended(EndReason::Timeout),
                }
            })
            .await;
            let mut interaction = match next {
                Next::Item(Some(interaction)) => interaction,
                Next::Item(None) => {
                    let reason = subscription.end_reason().unwrap_or(EndReason::Shutdown);
                    self.finish(reason);
                    return None;
                }
                Next::Ended(reason) => {
                    self.finish(reason);
                    return None;
                }
            };
            self.taker.hand_over(&mut interaction);
            self.left = self.left.saturating_sub(1);
            if self.left == 0 {
                self.finish(EndReason::Max);
            }
            // Component interactions always name a user; skip one that
            // does not rather than fail the whole collection.
            if let Ok(ctx) = Ctx::new(interaction).and_then(ComponentCtx::new) {
                return Some(ctx);
            }
        }
    }

    /// Why the collection ended, once it has: [`EndReason::Timeout`] (also
    /// when a prefix command ran again after an edit),
    /// [`EndReason::Idle`], [`EndReason::Max`], [`EndReason::Deleted`] when
    /// the message it waited on was deleted, [`EndReason::Shutdown`]
    /// when the client stopped, or [`EndReason::Overflow`] when clicks
    /// came faster than the handler took them.
    pub fn end_reason(&self) -> Option<EndReason> {
        self.end
    }

    /// Ends the collection: unregisters it, so later clicks go to the
    /// handlers.
    fn finish(&mut self, reason: EndReason) {
        self.end.get_or_insert(reason);
        self.subscription = None;
    }
}

impl fmt::Debug for ComponentStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentStream")
            .field("left", &self.left)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}
