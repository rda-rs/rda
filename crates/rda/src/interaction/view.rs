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
//! use rda::interaction::view::{Ui, View};
//! use rda::prelude::*;
//!
//! struct Counter {
//!     count: i64,
//! }
//!
//! impl View for Counter {
//!     fn render(&self, ui: &mut Ui) {
//!         ui.content(format!("Count: **{}**", self.count));
//!         ui.buttons([("+1", "inc"), ("-1", "dec")]);
//!     }
//!
//!     async fn on_action(&mut self, _ctx: ComponentCtx, action: &str) -> Result {
//!         match action {
//!             "inc" => self.count += 1,
//!             "dec" => self.count -= 1,
//!             _ => {}
//!         }
//!         // Nothing sent: the message is updated to the new render.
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

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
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
use crate::error::Result;
use crate::sync::SharedFn;

/// The prefix of the custom IDs of View components.
pub const VIEW_PREFIX: &str = "v:";

/// How long a View stays open without clicks.
pub const DEFAULT_VIEW_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const NOT_YOURS: &str = "This menu isn't yours.";
const EXPIRED: &str = "This menu expired.";

/// A message whose components drive a state: implement it on the state
/// struct.
///
/// Write [`on_action`](Self::on_action) as an `async fn`. The same trait
/// drives in-memory Views (opened with
/// [`Ctx::reply_view`](super::ctx::Ctx::reply_view)) and, together with
/// `PersistentView` (feature `persistent-views`), Views whose state is
/// kept in the message.
pub trait View: MaybeSend + Sized + 'static {
    /// Builds the message for the current state. Name each interactive
    /// component's action through `ui`.
    fn render(&self, ui: &mut Ui);

    /// Handles a click on the component with `action`. Answer through
    /// `ctx` only to send something besides the new render (such as an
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
    /// Any [`Error`](crate::Error): it goes to the router's error handlers
    /// as a command's error would, and the message keeps its old render.
    fn on_action(
        &mut self,
        ctx: ComponentCtx,
        action: &str,
    ) -> impl Future<Output = Result> + MaybeSend;
}

/// [`View`] as a trait object, for the store of open Views.
trait ErasedView: MaybeSend {
    fn render(&self, ui: &mut Ui);

    fn on_action<'a>(&'a mut self, ctx: ComponentCtx, action: &'a str) -> BoxFuture<'a, Result>;
}

impl<V: View> ErasedView for V {
    fn render(&self, ui: &mut Ui) {
        View::render(self, ui);
    }

    fn on_action<'a>(&'a mut self, ctx: ComponentCtx, action: &'a str) -> BoxFuture<'a, Result> {
        Box::pin(View::on_action(self, ctx, action))
    }
}

/// Collects a View's message while it renders.
pub struct Ui {
    ids: Ids,
    reply: Reply,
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

impl fmt::Debug for Ui {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ui")
            .field("reply", &self.reply)
            .finish_non_exhaustive()
    }
}

impl Ui {
    /// A `Ui` whose custom IDs `ids` makes from the action names.
    #[cfg_attr(
        not(any(feature = "persistent-views", feature = "flows")),
        allow(dead_code)
    )]
    pub(crate) fn with_ids(ids: impl Fn(&str) -> String + MaybeSend + MaybeSync + 'static) -> Self {
        Self {
            ids: Ids::Custom(Box::new(ids)),
            reply: Reply::new(),
        }
    }

    /// The message rendered so far.
    #[cfg_attr(
        not(any(feature = "persistent-views", feature = "flows")),
        allow(dead_code)
    )]
    pub(crate) fn into_reply(self) -> Reply {
        self.reply
    }

    /// The custom ID for `action` of this View.
    pub fn custom_id(&self, action: &str) -> String {
        match &self.ids {
            Ids::Prefix(prefix) => format!("{prefix}{action}"),
            Ids::Custom(ids) => ids(action),
        }
    }

    /// Sets the message text.
    pub fn content(&mut self, content: impl Into<rda_model::str::Str>) {
        self.reply = std::mem::take(&mut self.reply).content(content);
    }

    /// Adds a component as is (for components that name no action, or
    /// whose custom IDs came from [`custom_id`](Self::custom_id)).
    pub fn component(&mut self, component: impl Into<Component>) {
        self.reply = std::mem::take(&mut self.reply).component(component);
    }

    /// Adds a row of buttons, each `(label, action)` a primary button.
    pub fn buttons<'a>(&mut self, buttons: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let row: Vec<Component> = buttons
            .into_iter()
            .map(|(label, action)| Button::primary(label, self.custom_id(action)).into())
            .collect();
        self.component(Component::ActionRow(row));
    }

    /// Adds a select menu built by `select` from the custom ID of `action`,
    /// alone in its row.
    pub fn select(&mut self, action: &str, select: impl FnOnce(String) -> Select) {
        let select = select(self.custom_id(action));
        self.component(Component::row([select]));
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
    pub fn open(&self, view: impl View, owner: Option<UserId>) -> Reply {
        self.open_with_states(view, owner, None)
    }

    /// [`open`](Self::open), with the shared values the View's actions
    /// see.
    pub(crate) fn open_with_states(
        &self,
        view: impl View,
        owner: Option<UserId>,
        states: Option<States>,
    ) -> Reply {
        self.open_slot(view, owner, states).1
    }

    /// [`open_with_states`](Self::open_with_states), also returning the
    /// View's ID for [`close`](Self::close).
    pub(crate) fn open_slot(
        &self,
        view: impl View,
        owner: Option<UserId>,
        states: Option<States>,
    ) -> (u64, Reply) {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        let reply = render(&view, id);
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
        (id, reply)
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
        let ctx = ComponentCtx::new(Ctx::new(interaction)?)?;
        // One click at a time per View.
        let mut view = slot.view.lock().await;
        view.on_action(ctx, &action).await?;
        let reply = render(&**view, id);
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
fn render(view: &dyn ErasedView, id: u64) -> Reply {
    let mut ui = Ui {
        ids: Ids::Prefix(format!("{VIEW_PREFIX}{id:x}:")),
        reply: Reply::new(),
    };
    view.render(&mut ui);
    ui.reply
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

    #[test]
    fn view_custom_ids_round_trip() {
        assert_eq!(parse_custom_id("v:ff:inc"), Some((255, "inc")));
        assert_eq!(parse_custom_id("v:ff:a:b"), Some((255, "a:b")));
        assert_eq!(parse_custom_id("x:ff:inc"), None);
        assert_eq!(parse_custom_id("v:zz:inc"), None);
    }
}
