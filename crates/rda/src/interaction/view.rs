//! In-memory Views: a message whose buttons drive a state struct.
//!
//! A [`View`] renders its state into components with a [`Ui`] and handles
//! the actions its buttons and selects name. [`Views`] keeps open Views in
//! memory, gives their components custom IDs of the form
//! `v:{view id}:{action}`, and routes clicks back: one click at a time per
//! View (so `&mut self` needs no lock), only from the View's owner if it has
//! one, and with the message updated to the new render afterwards unless
//! the action answered itself.
//!
//! A View closes after five minutes without clicks (the time restarts on
//! every click), give or take a quarter of a second: on native targets the
//! deadlines of all open Views share a coarse
//! [`TimerService`](rda_rt::timer::TimerService) instead of a task each.
//! Views do not survive a restart: a click on a View that is gone gets an
//! ephemeral "expired" answer.
//!
//! Every interaction worker, and so every [`Client`],
//! has a View store. Open a View from a handler with
//! [`Ctx::reply_view`](super::ctx::Ctx::reply_view):
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! struct Counter {
//!     count: i64,
//! }
//!
//! #[view]
//! impl Counter {
//!     fn render(&self, ui: &mut Ui<Self>) {
//!         ui.content(format!("Count: **{}**", self.count));
//!         ui.button("+1", Self::inc).button("-1", Self::dec);
//!     }
//!
//!     #[action]
//!     async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
//!         self.count += 1;
//!         // Nothing sent: the message is updated to the new render.
//!         Ok(())
//!     }
//!
//!     #[action]
//!     async fn dec(&mut self, ctx: ComponentCtx) -> Result {
//!         if self.count == 0 {
//!             ctx.reply("Already at zero.").ephemeral().await?;
//!             return Ok(());
//!         }
//!         self.count -= 1;
//!         Ok(())
//!     }
//! }
//!
//! /// A counter with buttons
//! #[command]
//! async fn counter(ctx: Ctx) -> Result {
//!     ctx.reply_view(Counter { count: 0 }).await?;
//!     Ok(())
//! }
//! ```
//!
//! [`#[view]`](crate::view) generates the action enum (`CounterAction`)
//! and the `View` impl. Without the macro, implement [`View`] with an
//! action type of your own ([`ViewAction`]; derive it for a fieldless
//! enum, or use `String`) and match on it in
//! [`on_action`](View::on_action):
//!
//! ```
//! use rda::interaction::view::{Ui, View};
//! use rda::prelude::*;
//!
//! #[derive(ViewAction)]
//! enum Toggle {
//!     Flip,
//! }
//!
//! struct Switch {
//!     on: bool,
//! }
//!
//! impl View for Switch {
//!     type Action = Toggle;
//!
//!     fn render(&self, ui: &mut Ui<Self>) {
//!         ui.content(if self.on { "On" } else { "Off" });
//!         ui.button("Flip", Toggle::Flip);
//!     }
//!
//!     async fn on_action(&mut self, _ctx: ComponentCtx, action: Toggle) -> Result {
//!         match action {
//!             Toggle::Flip => self.on = !self.on,
//!         }
//!         Ok(())
//!     }
//! }
//! ```
//!
//! # Errors in actions
//!
//! An action returns [`Result`]: an error goes to the router's error
//! handlers ([`Router::on_error`](super::router::Router::on_error)) as a
//! command's would, or is shown with the default presentation, and the
//! message keeps its old render. The View stays open with the state the
//! action left, so the next click renders that.
//!
#![cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
#![cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::sync::TaskTracker;
use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};
use rda_http::builders::Reply;
use rda_http::builders::component::{Button, Component, Select};
use rda_model::id::UserId;

use super::IncomingInteraction;
use super::component::ComponentCtx;
use super::ctx::{Ctx, States};
use crate::error::{Error, Result};
use crate::sync::SharedFn;

/// The prefix of the custom IDs of View components.
pub const VIEW_PREFIX: &str = "v:";

/// How long a View stays open without clicks.
pub const DEFAULT_VIEW_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const NOT_YOURS: &str = "This menu isn't yours.";
const EXPIRED: &str = "This menu expired.";
const INVALID: &str = "This button is no longer valid.";

/// A message whose components drive a state: implement it on the state
/// struct.
///
/// The components name typed [`Action`](Self::Action)s: an enum whose
/// variants are what the buttons and selects do. Write
/// [`on_action`](Self::on_action) as an `async fn`. The same trait drives
/// in-memory Views (opened with
/// [`Ctx::reply_view`](super::ctx::Ctx::reply_view)) and, together with
/// `PersistentView` (feature `persistent-views`), Views whose state is
/// kept in the message.
pub trait View: MaybeSend + Sized + 'static {
    /// What the View's components do: usually an enum with one variant
    /// per button or select. Its [`ViewAction`] text is part of the
    /// components' custom IDs, and a click is read back into it.
    type Action: ViewAction;

    /// Builds the message for the current state. Name each interactive
    /// component's action through `ui`.
    fn render(&self, ui: &mut Ui<Self>);

    /// Handles a click on a component with `action`. Answer through `ctx`
    /// only to send something besides the new render (such as an
    /// ephemeral note with `ctx.reply(..).ephemeral()`): if the action
    /// sends nothing, the View's message is updated to the new render;
    /// if it did answer, the message is edited to the new render by its
    /// ID instead.
    ///
    /// Clicks on one View run one at a time, so `&mut self` needs no
    /// lock.
    ///
    /// # Errors
    ///
    /// Any [`Error`]: it goes to the router's error handlers
    /// as a command's error would, and the message keeps its old render.
    fn on_action(
        &mut self,
        ctx: ComponentCtx,
        action: Self::Action,
    ) -> impl Future<Output = Result> + MaybeSend;

    /// The action that the method item with the [`TypeId`] `method` is,
    /// so that `ui.button("+1", Self::inc)` names an action. Generated by
    /// [`#[view]`](crate::view); a hand-written View keeps the default,
    /// which knows no methods.
    #[doc(hidden)]
    fn action_of(method: TypeId) -> Option<Self::Action> {
        let _ = method;
        None
    }
}

/// An action of a [`View`]: written into its components' custom IDs and
/// read back from a click.
///
/// Derive it for a fieldless enum with `#[derive(ViewAction)]`, which
/// names each variant in `snake_case`; `#[view]` generates one from the
/// `#[action]` methods. Implement it by hand for actions that carry data,
/// such as a page number. `String` is an action too: the text itself.
///
/// ```
/// use rda::interaction::view::ViewAction;
///
/// #[derive(Debug, PartialEq)]
/// enum Pager {
///     Page(u32),
///     Close,
/// }
///
/// impl ViewAction for Pager {
///     fn write(&self, out: &mut String) {
///         match self {
///             Self::Page(page) => out.push_str(&format!("page.{page}")),
///             Self::Close => out.push_str("close"),
///         }
///     }
///
///     fn parse(text: &str) -> Option<Self> {
///         match text.split_once('.') {
///             Some(("page", page)) => page.parse().ok().map(Self::Page),
///             _ => (text == "close").then_some(Self::Close),
///         }
///     }
/// }
///
/// let mut text = String::new();
/// Pager::Page(3).write(&mut text);
/// assert_eq!(Pager::parse(&text), Some(Pager::Page(3)));
/// ```
pub trait ViewAction: Sized + MaybeSend + 'static {
    /// Appends the action's text to a custom ID. Keep it short (a custom
    /// ID holds at most 100 characters, and a persistent View's state
    /// shares them), non-empty and free of `:`.
    fn write(&self, out: &mut String);

    /// Reads an action back from the text [`write`](Self::write) made;
    /// `None` when the text names none, such as one from an older version
    /// of the bot. Such a click gets "This button is no longer valid."
    fn parse(text: &str) -> Option<Self>;
}

impl ViewAction for String {
    fn write(&self, out: &mut String) {
        out.push_str(self);
    }

    fn parse(text: &str) -> Option<Self> {
        Some(text.to_owned())
    }
}

/// What a [`Ui`] names actions for: every [`View`] (its
/// [`Action`](View::Action)), and [`NamedActions`] for prompts that are
/// not Views. Implemented by the library; there is no need to implement it.
pub trait ViewActions {
    /// The action type the [`Ui`]'s components name.
    type Action: ViewAction;
}

impl<V: View> ViewActions for V {
    type Action = V::Action;
}

/// The actions of a [`Ui`] that belongs to no [`View`], such as a flow's
/// prompt: plain names (`String`), given as `&str`.
#[derive(Clone, Copy, Debug)]
pub struct NamedActions;

impl ViewActions for NamedActions {
    type Action = String;
}

/// Something a [`Ui`] method accepts as the action of `V`: a value of
/// `V`'s action type, a name (`&str`) when the actions are `String`s, or
/// an `#[action]` method of a [`#[view]`](crate::view) block
/// (`Self::inc`), which takes `&mut V`, a [`ComponentCtx`] and up to six
/// extractors.
///
/// The second parameter only tells the implementations apart; it is
/// inferred.
pub trait IntoAction<V: ViewActions, M> {
    /// The action.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the value names no action
    /// of `V`.
    fn into_action(self) -> Result<V::Action>;
}

/// The marker types of the [`IntoAction`] implementations.
pub mod marker {
    /// An action given as a value of the View's action type.
    #[derive(Clone, Copy, Debug)]
    pub struct Value;

    /// An action given by its name.
    #[derive(Clone, Copy, Debug)]
    pub struct Name;

    /// An action given as the `#[action]` method that runs it; `Args`
    /// are its return and extractor types.
    #[derive(Clone, Copy, Debug)]
    pub struct Method<Args>(std::marker::PhantomData<Args>);
}

impl<V: ViewActions<Action = A>, A: ViewAction> IntoAction<V, marker::Value> for A {
    fn into_action(self) -> Result<A> {
        Ok(self)
    }
}

impl<V: ViewActions<Action = String>> IntoAction<V, marker::Name> for &str {
    fn into_action(self) -> Result<String> {
        Ok(self.to_owned())
    }
}

/// Implements [`IntoAction`] for action methods taking the context and
/// one extractor per listed type parameter.
macro_rules! method_actions {
    ($($extract:ident),*) => {
        impl<V, F, R, $($extract,)*> IntoAction<V, marker::Method<(R, $($extract,)*)>> for F
        where
            V: View,
            F: AsyncFn(&mut V, ComponentCtx, $($extract,)*) -> R + 'static,
        {
            fn into_action(self) -> Result<V::Action> {
                method_action::<V, F>()
            }
        }
    };
}

method_actions!();
method_actions!(E1);
method_actions!(E2, E1);
method_actions!(E3, E2, E1);
method_actions!(E4, E3, E2, E1);
method_actions!(E5, E4, E3, E2, E1);
method_actions!(E6, E5, E4, E3, E2, E1);

/// The action of `V` that the method item `F` is, from the table `#[view]`
/// generates.
fn method_action<V: View, F: 'static>() -> Result<V::Action> {
    V::action_of(TypeId::of::<F>()).ok_or_else(|| {
        Error::internal(format!(
            "`{}` is not an action of the View `{}`: mark the method `#[action]` in the \
             View's `#[view]` block, or pass a `{}` value",
            std::any::type_name::<F>(),
            std::any::type_name::<V>(),
            std::any::type_name::<V::Action>(),
        ))
    })
}

/// [`View`] as a trait object, for the store of open Views.
trait ErasedView: MaybeSend {
    fn render(&self, prefix: String) -> Result<Reply>;

    /// The action's work, or `None` when `action` names no action.
    fn on_action<'a>(
        &'a mut self,
        ctx: ComponentCtx,
        action: &str,
    ) -> Option<BoxFuture<'a, Result>>;
}

impl<V: View> ErasedView for V {
    fn render(&self, prefix: String) -> Result<Reply> {
        let mut ui = Ui::new(Ids::Prefix(prefix));
        View::render(self, &mut ui);
        ui.finish()
    }

    fn on_action<'a>(
        &'a mut self,
        ctx: ComponentCtx,
        action: &str,
    ) -> Option<BoxFuture<'a, Result>> {
        let action = V::Action::parse(action)?;
        Some(Box::pin(View::on_action(self, ctx, action)))
    }
}

// discord: developers/components/reference.mdx, "Action Row": an action
// row holds up to 5 buttons, or a single select menu.
const BUTTONS_PER_ROW: usize = 5;

/// Collects a View's message while it renders: its text and its
/// components, whose custom IDs name `V`'s actions.
///
/// Buttons added one by one with [`button`](Self::button) share a row
/// until it holds five or another component comes; a select gets a row
/// of its own.
///
/// An action the `Ui` cannot name (such as a method that is not one of
/// the View's actions) fails the render: the reply or the click it was for
/// gets the error.
pub struct Ui<V: ViewActions = NamedActions> {
    ids: Ids,
    reply: Reply,
    /// Buttons waiting for the end of their row.
    row: Vec<Component>,
    /// The first action that could not be named.
    failure: Option<Error>,
    actions: PhantomData<fn() -> V>,
}

/// How a [`Ui`] makes the custom ID of an action.
enum Ids {
    /// An in-memory View's: the View's prefix, then the action.
    Prefix(String),
    /// Any other kind of View's (such as a persistent one).
    #[cfg_attr(
        not(any(feature = "persistent-views", feature = "flows")),
        allow(dead_code)
    )]
    Custom(Box<dyn for<'a> SharedFn<&'a str, String>>),
}

impl<V: ViewActions> fmt::Debug for Ui<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ui")
            .field("reply", &self.reply)
            .finish_non_exhaustive()
    }
}

impl<V: ViewActions> Ui<V> {
    fn new(ids: Ids) -> Self {
        Self {
            ids,
            reply: Reply::new(),
            row: Vec::new(),
            failure: None,
            actions: PhantomData,
        }
    }

    /// A `Ui` whose custom IDs `ids` makes from the action texts.
    #[cfg_attr(
        not(any(feature = "persistent-views", feature = "flows")),
        allow(dead_code)
    )]
    pub(crate) fn with_ids(ids: impl Fn(&str) -> String + MaybeSend + MaybeSync + 'static) -> Self {
        Self::new(Ids::Custom(Box::new(ids)))
    }

    /// The message rendered, or the first action that could not be named.
    pub(crate) fn finish(mut self) -> Result<Reply> {
        self.end_row();
        match self.failure {
            Some(error) => Err(error),
            None => Ok(self.reply),
        }
    }

    /// The custom ID for `action` of this View, for a component built by
    /// hand and added with [`component`](Self::component).
    ///
    /// An action that names none of the View's fails the render, and the
    /// ID returned is empty.
    pub fn custom_id<M>(&mut self, action: impl IntoAction<V, M>) -> String {
        match action.into_action() {
            Ok(action) => {
                let mut text = String::new();
                action.write(&mut text);
                match &self.ids {
                    Ids::Prefix(prefix) => format!("{prefix}{text}"),
                    Ids::Custom(ids) => ids(&text),
                }
            }
            Err(error) => {
                self.failure.get_or_insert(error);
                String::new()
            }
        }
    }

    /// Sets the message text.
    pub fn content(&mut self, content: impl Into<rda_model::str::Str>) -> &mut Self {
        self.reply = std::mem::take(&mut self.reply).content(content);
        self
    }

    /// Adds a component as is (for components that name no action, or
    /// whose custom IDs came from [`custom_id`](Self::custom_id)). It
    /// ends the current row of buttons.
    pub fn component(&mut self, component: impl Into<Component>) -> &mut Self {
        self.end_row();
        self.reply = std::mem::take(&mut self.reply).component(component);
        self
    }

    /// Adds a primary button labelled `label` for `action`, in the same
    /// row as the buttons added just before it (up to five).
    pub fn button<M>(&mut self, label: &str, action: impl IntoAction<V, M>) -> &mut Self {
        self.button_with(action, |custom_id| Button::primary(label, custom_id))
    }

    /// Adds the button `button` builds from the custom ID of `action`,
    /// for another style, an emoji or a disabled button:
    /// `ui.button_with(Action::Delete, |id| Button::danger("Delete", id))`.
    /// It shares a row as [`button`](Self::button) does.
    pub fn button_with<M>(
        &mut self,
        action: impl IntoAction<V, M>,
        button: impl FnOnce(String) -> Button,
    ) -> &mut Self {
        let button = button(self.custom_id(action));
        self.row.push(button.into());
        if self.row.len() == BUTTONS_PER_ROW {
            self.end_row();
        }
        self
    }

    /// Adds a row of primary buttons, each `(label, action)`.
    pub fn buttons<'a, M, A: IntoAction<V, M>>(
        &mut self,
        buttons: impl IntoIterator<Item = (&'a str, A)>,
    ) -> &mut Self {
        self.end_row();
        for (label, action) in buttons {
            self.button(label, action);
        }
        self.end_row();
        self
    }

    /// Adds a select menu built by `select` from the custom ID of
    /// `action`, alone in its row. Read the chosen values in the action
    /// with [`ComponentCtx::values`].
    pub fn select<M>(
        &mut self,
        action: impl IntoAction<V, M>,
        select: impl FnOnce(String) -> Select,
    ) -> &mut Self {
        let select = select(self.custom_id(action));
        self.component(Component::row([select]))
    }

    /// Ends the current row of buttons, so the next button starts a new
    /// one.
    pub fn end_row(&mut self) -> &mut Self {
        if !self.row.is_empty() {
            let row = std::mem::take(&mut self.row);
            self.reply = std::mem::take(&mut self.reply).component(Component::ActionRow(row));
        }
        self
    }
}

/// An open View.
struct Slot {
    view: crate::sync::Mutex<Box<dyn ErasedView>>,
    owner: Option<UserId>,
    /// The shared values of the handler that opened the View, for its
    /// actions; `None` when opened outside a handler.
    states: Option<States>,
    /// Nanoseconds of the `Mono` deadline, moved forward on every click.
    deadline: AtomicU64,
    /// The timer that closes the View at its deadline; `None` until it is
    /// set, just after the View opens.
    #[cfg(not(target_arch = "wasm32"))]
    timer: Mutex<Option<rda_rt::timer::TimerHandle>>,
}

/// The open in-memory Views of a client. Cloning gives another handle to
/// the same set.
#[derive(Clone)]
pub struct Views {
    inner: Arc<Inner>,
}

struct Inner {
    slots: Mutex<HashMap<u64, Arc<Slot>>>,
    next: AtomicU64,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    timeout: Duration,
    /// The coarse timers of the Views' deadlines, started with the first
    /// View: starting them spawns tasks, which needs a runtime that
    /// [`Views::new`] may be called without.
    #[cfg(not(target_arch = "wasm32"))]
    timers: std::sync::OnceLock<rda_rt::timer::TimerService>,
}

impl fmt::Debug for Views {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Views").field("open", &self.len()).finish()
    }
}

impl Views {
    /// No open Views; Views close after `timeout` without clicks.
    pub fn new(clock: Arc<dyn Clock>, tracker: TaskTracker, timeout: Duration) -> Self {
        let start = random_start(&*clock);
        Self {
            inner: Arc::new(Inner {
                slots: Mutex::default(),
                next: AtomicU64::new(start),
                clock,
                tracker,
                timeout,
                #[cfg(not(target_arch = "wasm32"))]
                timers: std::sync::OnceLock::new(),
            }),
        }
    }

    /// How many Views are open.
    pub fn len(&self) -> usize {
        self.slots().len()
    }

    /// Whether no View is open.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Opens `view`, owned by `owner` if given (others' clicks are turned
    /// away), and returns its first render: send it as a reply.
    ///
    /// Actions of a View opened here see no shared values
    /// ([`ComponentCtx::state`] fails); open it with
    /// [`Ctx::open_view`](super::ctx::Ctx::open_view) for that.
    ///
    /// # Errors
    ///
    /// An internal error when the render names an action that is not the
    /// View's; the View is not opened then.
    pub fn open(&self, view: impl View, owner: Option<UserId>) -> Result<Reply> {
        self.open_with_states(view, owner, None)
    }

    /// [`open`](Self::open), with the shared values the View's actions
    /// see.
    pub(crate) fn open_with_states(
        &self,
        view: impl View,
        owner: Option<UserId>,
        states: Option<States>,
    ) -> Result<Reply> {
        Ok(self.open_slot(view, owner, states)?.1)
    }

    /// [`open_with_states`](Self::open_with_states), also returning the
    /// View's ID for [`close`](Self::close).
    pub(crate) fn open_slot(
        &self,
        view: impl View,
        owner: Option<UserId>,
        states: Option<States>,
    ) -> Result<(u64, Reply)> {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        let reply = render(&view, id)?;
        let deadline = self.inner.clock.mono().saturating_add(self.inner.timeout);
        let slot = Arc::new(Slot {
            view: crate::sync::Mutex::new(Box::new(view)),
            owner,
            states,
            deadline: AtomicU64::new(deadline.as_nanos()),
            #[cfg(not(target_arch = "wasm32"))]
            timer: Mutex::new(None),
        });
        self.slots().insert(id, Arc::clone(&slot));
        self.expire_later(id, slot);
        Ok((id, reply))
    }

    /// Closes View `id` at once, such as one whose render could not be
    /// sent. Its expiry timer is cancelled with it (on wasm32 its expiry
    /// task ends at its deadline without effect).
    pub(crate) fn close(&self, id: u64) {
        self.slots().remove(&id);
    }

    /// Whether `custom_id` belongs to a View (open or not).
    pub fn is_view_id(custom_id: &str) -> bool {
        custom_id.starts_with(VIEW_PREFIX)
    }

    /// Handles a click on a View component: checks the owner, runs the
    /// action, and updates the message to the new render. A click on a
    /// closed View gets an ephemeral "expired" answer, and so does one
    /// whose custom ID starts with [`VIEW_PREFIX`] but is no View's (such
    /// as a stale or hand-made one), so every click passed here is
    /// answered unless an error is returned.
    ///
    /// The interaction worker calls it through
    /// [`InteractionHandler::handle_view`](super::InteractionHandler::handle_view),
    /// which hands an error to the router's error handlers.
    ///
    /// # Errors
    ///
    /// The action's error, which leaves the message as it was; an error
    /// when the interaction names no user (Discord sends one for every
    /// click) or the new render cannot be sent.
    pub async fn dispatch(&self, mut interaction: IncomingInteraction) -> Result {
        let parsed = interaction
            .core
            .custom_id
            .as_deref()
            .and_then(parse_custom_id)
            .map(|(id, action)| (id, action.to_owned()));
        let slot = parsed
            .as_ref()
            .and_then(|(id, _)| self.slots().get(id).cloned());
        let responder = interaction.responder.clone();
        let (Some((id, action)), Some(slot)) = (parsed, slot) else {
            let text = super::messages::Translator::new(&interaction.states, &interaction.payload)
                .show_key(super::messages::VIEW_EXPIRED, EXPIRED);
            if let Err(error) = responder
                .reply(Reply::new().content(text).ephemeral())
                .await
            {
                tracing::warn!(%error, "could not answer a click on a closed View");
            }
            return Ok(());
        };
        if slot.owner.is_some() && slot.owner != interaction.core.user_id {
            let text = super::messages::Translator::new(&interaction.states, &interaction.payload)
                .show_key(super::messages::NOT_YOURS, NOT_YOURS);
            if let Err(error) = responder
                .reply(Reply::new().content(text).ephemeral())
                .await
            {
                tracing::warn!(%error, "could not turn away a click on someone else's View");
            }
            return Ok(());
        }
        if let Some(states) = &slot.states {
            interaction.states = states.clone();
        }
        let deadline = self.inner.clock.mono().saturating_add(self.inner.timeout);
        slot.deadline.store(deadline.as_nanos(), Ordering::Relaxed);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(timer) = &*slot.timer.lock().unwrap_or_else(PoisonError::into_inner) {
            timer.reset(rda_rt::timer::Deadline::Mono(deadline));
        }
        let translator =
            super::messages::Translator::new(&interaction.states, &interaction.payload);
        let ctx = ComponentCtx::new(Ctx::new(interaction)?)?;
        // One click at a time per View.
        let mut view = slot.view.lock().await;
        let Some(work) = view.on_action(ctx, &action) else {
            drop(view);
            let text = translator.show_key(super::messages::COMPONENT_INVALID, INVALID);
            responder
                .reply(Reply::new().content(text).ephemeral())
                .await?;
            return Ok(());
        };
        work.await?;
        let reply = render(&**view, id)?;
        drop(view);
        // Pending: the update is the click's answer. If the action answered
        // already, the responder edits the View's message by its ID instead
        // (the action's answer is now the interaction's response).
        responder.update(reply).await?;
        Ok(())
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Slot>>> {
        self.inner
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the View when its deadline passes; a click moves the timer.
    #[cfg(not(target_arch = "wasm32"))]
    fn expire_later(&self, id: u64, slot: Arc<Slot>) {
        let timers = self.inner.timers.get_or_init(|| {
            rda_rt::timer::TimerService::new(Arc::clone(&self.inner.clock), &self.inner.tracker)
        });
        let deadline = Mono::from_nanos(slot.deadline.load(Ordering::Relaxed));
        // Weak, so an open View does not keep its store alive.
        let inner = Arc::downgrade(&self.inner);
        let timer = timers.insert(rda_rt::timer::Deadline::Mono(deadline), move || {
            if let Some(inner) = inner.upgrade() {
                // Dropped outside the lock: it may hold the last reference
                // to the View.
                let closed = inner
                    .slots
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                drop(closed);
            }
        });
        *slot.timer.lock().unwrap_or_else(PoisonError::into_inner) = Some(timer);
    }

    /// Closes the View when its deadline passes, waiting again whenever a
    /// click moved the deadline.
    #[cfg(target_arch = "wasm32")]
    fn expire_later(&self, id: u64, slot: Arc<Slot>) {
        let inner = Arc::clone(&self.inner);
        let cancel = inner.tracker.cancellation().clone();
        drop(self.inner.tracker.spawn(async move {
            loop {
                let deadline = Mono::from_nanos(slot.deadline.load(Ordering::Relaxed));
                let sleep = inner.clock.sleep_until(deadline);
                if cancel.run_until_cancelled(sleep).await.is_none() {
                    return;
                }
                if slot.deadline.load(Ordering::Relaxed) <= inner.clock.mono().as_nanos() {
                    inner
                        .slots
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&id);
                    return;
                }
            }
        }));
    }
}

/// A random first View ID, so that the IDs of a restarted process (or of
/// another store) do not match those on old messages: a click on a
/// leftover message then finds no View instead of someone else's.
///
/// The standard library's `RandomState` is randomly keyed per thread and
/// differs on every call; the wall clock and the process ID are mixed in
/// for good measure.
fn random_start(clock: &dyn Clock) -> u64 {
    use std::hash::{BuildHasher, Hasher};

    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_i64(clock.wall().as_unix_millis());
    hasher.write_u64(clock.mono().as_nanos());
    hasher.write_u32(std::process::id());
    hasher.finish()
}

/// Renders `view` with the custom IDs of View `id`.
///
/// # Errors
///
/// An action the render could not name.
fn render(view: &dyn ErasedView, id: u64) -> Result<Reply> {
    view.render(format!("{VIEW_PREFIX}{id:x}:"))
}

/// Splits `v:{id}:{action}` into the View ID and the action.
fn parse_custom_id(custom_id: &str) -> Option<(u64, &str)> {
    let rest = custom_id.strip_prefix(VIEW_PREFIX)?;
    let (id, action) = rest.split_once(':')?;
    Some((u64::from_str_radix(id, 16).ok()?, action))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn two_stores_start_at_different_ids() {
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let store = || Views::new(Arc::clone(&clock), TaskTracker::new(), DEFAULT_VIEW_TIMEOUT);
        let (first, second) = (store(), store());
        assert_ne!(
            first.inner.next.load(Ordering::Relaxed),
            second.inner.next.load(Ordering::Relaxed),
            "same clock, same process, different starts"
        );
    }

    /// A pager whose actions carry data.
    struct Pages {
        page: u32,
    }

    #[derive(Debug, PartialEq)]
    enum PageAction {
        Go(u32),
        Close,
    }

    impl ViewAction for PageAction {
        fn write(&self, out: &mut String) {
            match self {
                Self::Go(page) => out.push_str(&format!("go.{page}")),
                Self::Close => out.push_str("close"),
            }
        }

        fn parse(text: &str) -> Option<Self> {
            match text.split_once('.') {
                Some(("go", page)) => page.parse().ok().map(Self::Go),
                _ => (text == "close").then_some(Self::Close),
            }
        }
    }

    impl View for Pages {
        type Action = PageAction;

        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(format!("Page {}", self.page));
            for page in 1..=6 {
                ui.button(&page.to_string(), PageAction::Go(page));
            }
            ui.select(PageAction::Close, |id| {
                Select::string(id).options([rda_http::builders::component::SelectOption::new(
                    "Close", "close",
                )])
            });
        }

        async fn on_action(&mut self, _ctx: ComponentCtx, action: PageAction) -> Result {
            if let PageAction::Go(page) = action {
                self.page = page;
            }
            Ok(())
        }
    }

    #[test]
    fn typed_actions_fill_rows_of_five_and_round_trip() {
        let reply = ErasedView::render(&Pages { page: 1 }, "v:1:".to_owned()).unwrap();
        let request = rda_http::api::IncomingWebhookInteractionRequest::from(reply);
        let body = serde_json::to_value(&request).unwrap();
        let json = body.to_string();
        let rows = body["components"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            3,
            "five buttons, one button, the select: {json}"
        );
        assert_eq!(rows[0]["components"].as_array().unwrap().len(), 5);
        assert_eq!(rows[1]["components"][0]["custom_id"], "v:1:go.6");
        assert_eq!(rows[2]["components"][0]["custom_id"], "v:1:close");
        assert_eq!(PageAction::parse("go.6"), Some(PageAction::Go(6)));
        assert_eq!(PageAction::parse("go.x"), None);
    }

    #[test]
    fn view_custom_ids_round_trip() {
        assert_eq!(parse_custom_id("v:ff:inc"), Some((255, "inc")));
        assert_eq!(parse_custom_id("v:ff:a:b"), Some((255, "a:b")));
        assert_eq!(parse_custom_id("x:ff:inc"), None);
        assert_eq!(parse_custom_id("v:zz:inc"), None);
    }
}
