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
//! every click that [`View::check`] lets through), give or take a quarter
//! of a second: on native targets the deadlines of all open Views share a
//! coarse [`TimerService`](rda_rt::timer::TimerService) instead of a task
//! each.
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
//! # When nobody clicks any more
//!
//! A View closes after five minutes without clicks, and later clicks get
//! "This menu expired.". [`View::timeout`] changes the time, and
//! [`View::on_timeout`] runs when it is over, for example to gray out the
//! buttons ([`ViewTimeout::disable`]). `#[view]` has
//! `#[view(timeout = mins(2), disable_on_timeout)]` for both, or an
//! `#[on_timeout]` method:
//!
//! ```
//! use rda::interaction::view::{Ui, ViewTimeout};
//! use rda::prelude::*;
//!
//! struct Offer {
//!     taken: bool,
//! }
//!
//! #[view(timeout = secs(30))]
//! impl Offer {
//!     fn render(&self, ui: &mut Ui<Self>) {
//!         ui.content(if self.taken { "Taken!" } else { "Who wants it?" });
//!         ui.button("Me", Self::take);
//!     }
//!
//!     #[action]
//!     async fn take(&mut self, _ctx: ComponentCtx) -> Result {
//!         self.taken = true;
//!         Ok(())
//!     }
//!
//!     #[on_timeout]
//!     async fn over(&mut self, ctx: ViewTimeout) -> Result {
//!         if let Some(message) = ctx.message().filter(|_| !self.taken) {
//!             message.edit(Reply::new().content("Nobody wanted it.").clear_components()).await?;
//!         }
//!         Ok(())
//!     }
//! }
//! ```
//!
#![cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
#![cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::sync::{Event, TaskTracker};
use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};
use rda_http::api::RichEmbed;
use rda_http::builders::Reply;
use rda_http::builders::component::{Button, Component, Select};
use rda_model::id::UserId;

use super::component::ComponentCtx;
use super::ctx::{Ctx, State, States};
use super::reply::ReplyHandle;
use super::router::RouteOrigin;
use super::view_click::{Clicked, OpenForm, Turn, Turns, ViewClick};
use super::{IncomingInteraction, InteractionCore};
use crate::error::{Error, ErrorKind, Result};
use crate::sync::SharedFn;

/// The prefix of the custom IDs of View components.
pub const VIEW_PREFIX: &str = "v:";

/// How long a View stays open without clicks unless its
/// [`timeout`](View::timeout) says otherwise.
pub const DEFAULT_VIEW_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const NOT_YOURS: &str = "This menu isn't yours.";
const EXPIRED: &str = "This menu expired.";
const INVALID: &str = "This button is no longer valid.";
const BUSY: &str = "Someone else is filling in a form here. Try again in a moment.";
const WAITS: &str = "This menu waits for an answer first. Try again in a moment.";

/// A message whose components drive a state: implement it on the state
/// struct.
///
/// The components name typed [`Action`](Self::Action)s: an enum whose
/// variants are what the buttons and selects do. Write
/// [`on_action`](Self::on_action) as an `async fn`. The same trait drives
/// in-memory Views (opened with
/// [`Ctx::reply_view`](super::ctx::Ctx::reply_view)) and, together with
/// `PersistentView` (feature `gateway`), Views whose state is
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
    /// lock: the next one runs once the message shows the render of the one
    /// before. An action that works for long holds the others back
    /// meanwhile. One that waits for somebody blocks the View for as long:
    ///
    /// - A form (with `ctx.modal(..)`) ends with the
    ///   next click of the user who got it, because they must have closed
    ///   it. The wait then gives
    ///   [`ErrorKind::WaitTimedOut`].
    ///   Other users who click while a form is open are told to try again.
    /// - While it waits for a click or a message (a prompt such as
    ///   `Confirm`), clicks on the View are told to try again after about
    ///   two seconds.
    ///
    /// [`ComponentCtx::close_view`] ends the View with this action.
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

    /// Decides whether the user who clicked may act, before
    /// [`on_action`](Self::on_action) runs: one place for a rule that holds
    /// for every action, such as "only the two players" or "only the
    /// staff". The default lets everyone who may click act.
    ///
    /// It runs after the View's owner is checked, so a View with a rule of
    /// its own is usually opened for
    /// [`anyone`](super::ctx::ReplyView::anyone). In a
    /// [`#[view]`](crate::view) block, mark a method with `#[check]`.
    ///
    /// # Errors
    ///
    /// The refusal: no action runs, the message stays as it is, the click
    /// does not keep the View open any longer, and the error goes to the
    /// router's error handlers, which show the text of an [`Error::user`] to
    /// the one who clicked.
    fn check(&mut self, ctx: &ComponentCtx) -> impl Future<Output = Result> + MaybeSend {
        let _ = ctx;
        async { Ok(()) }
    }

    /// How long the View stays open without clicks; `None` (the default)
    /// for the store's timeout, which is [`DEFAULT_VIEW_TIMEOUT`] in a
    /// client. The time starts again when an action ends, so a View never
    /// closes while one runs. It is asked when the View opens and after
    /// every action, so it may depend on the state.
    ///
    /// Only for in-memory Views: a persistent View has a `ttl` instead.
    fn timeout(&self) -> Option<Duration> {
        None
    }

    /// Runs once when the View closes because nobody clicked for its
    /// [`timeout`](Self::timeout). The default does nothing: the message
    /// stays as it is and clicks on it get "This menu expired.".
    ///
    /// It does not run when the bot shuts down, nor for persistent Views.
    ///
    /// # Errors
    ///
    /// Any [`Error`]; it is logged, as no user waits for an answer.
    fn on_timeout(&mut self, ctx: ViewTimeout) -> impl Future<Output = Result> + MaybeSend {
        let _ = ctx;
        async { Ok(()) }
    }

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

/// What [`View::on_timeout`] gets: the View's message and the shared values
/// of the handler that opened it.
pub struct ViewTimeout {
    id: u64,
    message: Option<ReplyHandle>,
    states: Option<States>,
}

impl fmt::Debug for ViewTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewTimeout")
            .field("message", &self.message)
            .finish_non_exhaustive()
    }
}

impl ViewTimeout {
    /// The View's message, to edit or delete it.
    ///
    /// `None` when RDA does not know it: the View was opened with
    /// [`Ctx::open_view`](super::ctx::Ctx::open_view) or [`Views::open`]
    /// and nobody ever clicked it.
    pub fn message(&self) -> Option<&ReplyHandle> {
        self.message.as_ref()
    }

    /// Updates the message to the current render of `view` with its
    /// buttons, selects and menu items grayed out: call it with `self`.
    ///
    /// Link buttons stay usable, as they need no bot. Nothing happens when
    /// the [message](Self::message) is unknown, was deleted, or cannot be
    /// reached any more (an ephemeral one, 15 minutes after the last
    /// click).
    ///
    /// # Errors
    ///
    /// An internal error when the render names an action that is not the
    /// View's; otherwise when Discord rejects the edit.
    ///
    /// # Examples
    ///
    /// ```
    /// # use rda::interaction::view::ViewTimeout;
    /// # use rda::prelude::*;
    /// # struct Menu;
    /// # #[view]
    /// # impl Menu {
    /// #     fn render(&self, ui: &mut Ui<Self>) { ui.button("x", Self::x); }
    /// #     #[action]
    /// #     async fn x(&mut self, _ctx: ComponentCtx) -> Result { Ok(()) }
    /// #[on_timeout]
    /// async fn closed(&mut self, ctx: ViewTimeout) -> Result {
    ///     ctx.disable(self).await
    /// }
    /// # }
    /// ```
    pub fn disable<V: View>(&self, view: &V) -> BoxFuture<'static, Result> {
        let edit = self
            .message
            .clone()
            .map(|message| (message, render(view, self.id)));
        Box::pin(async move {
            let Some((message, reply)) = edit else {
                return Ok(());
            };
            edit_if_reachable(&message, reply?.disable_components()).await?;
            Ok(())
        })
    }

    /// The shared value of type `T` given to the client with
    /// `ClientBuilder::state`.
    ///
    /// # Errors
    ///
    /// An error when no value of type `T` was given, or the View was opened
    /// outside a handler ([`Views::open`]).
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
        self.states
            .as_ref()
            .ok_or_else(|| {
                Error::internal(
                    "the View was opened outside a handler, so it has no shared values; open it \
                     with `ctx.reply_view` or `ctx.open_view`",
                )
            })?
            .get()
    }
}

/// What became of an edit of a View's message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edited {
    /// The message shows it.
    Shown,
    /// The message exists, but cannot be edited before the next click: it is
    /// ephemeral, and the token it was sent with expired.
    Unreachable,
    /// The message was deleted.
    Gone,
}

/// Edits a View's `message` to `reply`, unless it was deleted or cannot be
/// reached (any more).
async fn edit_if_reachable(message: &ReplyHandle, reply: Reply) -> Result<Edited> {
    let error = match message.edit(reply).await {
        Ok(_) => return Ok(Edited::Shown),
        Err(error) => error,
    };
    let edited = if matches!(error.kind(), ErrorKind::InteractionExpired) {
        Edited::Unreachable
    } else if error.is_not_found() {
        Edited::Gone
    } else {
        return Err(error);
    };
    tracing::debug!(%error, "the View's message cannot be reached");
    crate::observe::edit_skipped(message.http(), &error);
    Ok(edited)
}

/// An action of a [`View`]: written into its components' custom IDs and
/// read back from a click.
///
/// Derive it for an enum with `#[derive(ViewAction)]`, which names each
/// variant in `snake_case` and writes the data of a variant such as
/// `Page(u32)` after it; `#[view]` generates one from the `#[action]`
/// methods. Implement it by hand for a text of your own. `String` is an
/// action too: the text itself.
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
/// // What the derive writes as well.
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

    /// Runs `action`; `None` for one the View does not have. `refused` is
    /// set when [`View::check`] did not let the user act.
    fn on_action<'a>(
        &'a mut self,
        ctx: ComponentCtx,
        action: &str,
        refused: &'a AtomicBool,
    ) -> Option<BoxFuture<'a, Result>>;

    fn timeout(&self) -> Option<Duration>;

    fn on_timeout(&mut self, ctx: ViewTimeout) -> BoxFuture<'_, Result>;

    /// The state itself, for a [`ViewHandle`], which knows its type.
    fn as_any(&mut self) -> &mut dyn Any;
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
        refused: &'a AtomicBool,
    ) -> Option<BoxFuture<'a, Result>> {
        let action = V::Action::parse(action)?;
        Some(Box::pin(async move {
            if let Err(error) = View::check(self, &ctx).await {
                refused.store(true, Ordering::Relaxed);
                return Err(error);
            }
            View::on_action(self, ctx, action).await
        }))
    }

    fn timeout(&self) -> Option<Duration> {
        View::timeout(self)
    }

    fn on_timeout(&mut self, ctx: ViewTimeout) -> BoxFuture<'_, Result> {
        Box::pin(View::on_timeout(self, ctx))
    }

    fn as_any(&mut self) -> &mut dyn Any {
        self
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
    #[cfg_attr(not(any(feature = "gateway", feature = "flows")), allow(dead_code))]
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
    #[cfg_attr(not(any(feature = "gateway", feature = "flows")), allow(dead_code))]
    pub(crate) fn with_ids(ids: impl Fn(&str) -> String + MaybeSend + MaybeSync + 'static) -> Self {
        Self::new(Ids::Custom(Box::new(ids)))
    }

    /// The message rendered, or the first action that could not be named.
    /// As an update it replaces the whole message, so what this render leaves
    /// out goes away.
    pub(crate) fn finish(mut self) -> Result<Reply> {
        self.end_row();
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.reply.is_empty() {
            return Err(Error::internal(
                "the render is empty; give it a text, an embed or a component",
            ));
        }
        Ok(self.reply.replace_message())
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

    /// Adds an embed below the text; up to ten fit in a message.
    ///
    /// An embed cannot go together with Components V2 (a
    /// [`Container`](rda_http::builders::component::Container), a text
    /// display and the like): Discord refuses both in one message, and so
    /// does the render.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct Shop {
    ///     coins: u32,
    /// }
    ///
    /// #[view]
    /// impl Shop {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.embed(
    ///             Embed::new()
    ///                 .title("Shop")
    ///                 .description(format!("You have {} coins.", self.coins)),
    ///         );
    ///         if self.coins >= 10 {
    ///             ui.button("Buy a hat (10)", Self::buy);
    ///         }
    ///     }
    ///
    ///     #[action]
    ///     async fn buy(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.coins -= 10;
    ///         Ok(())
    ///     }
    /// }
    /// ```
    pub fn embed(&mut self, embed: impl Into<RichEmbed>) -> &mut Self {
        self.reply = std::mem::take(&mut self.reply).embed(embed);
        self
    }

    /// Adds every embed of `embeds`, in order; see [`embed`](Self::embed).
    pub fn embeds<E: Into<RichEmbed>>(&mut self, embeds: impl IntoIterator<Item = E>) -> &mut Self {
        self.reply = std::mem::take(&mut self.reply).embeds(embeds);
        self
    }

    /// Makes the message ephemeral: only the user sees it. It counts when
    /// the render is sent as a new message; a message that is there already
    /// keeps its visibility.
    pub fn ephemeral(&mut self) -> &mut Self {
        self.reply = std::mem::take(&mut self.reply).ephemeral();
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
            self.reply = std::mem::take(&mut self.reply).component(Component::row(row));
        }
        self
    }
}

/// An open View.
struct Slot {
    /// The handler that opened the View: its error handlers, outgoing
    /// middleware and plugin apply to the clicks.
    origin: Option<Arc<RouteOrigin>>,
    view: crate::sync::Mutex<Box<dyn ErasedView>>,
    /// The action that runs now.
    turns: Turns,
    /// The form the running action waits for.
    form: Arc<OpenForm>,
    owner: Option<UserId>,
    /// The shared values of the handler that opened the View, for its
    /// actions; `None` when opened outside a handler.
    states: Option<States>,
    /// The View's message as last sent or updated, for its timeout.
    message: Mutex<Option<ReplyHandle>>,
    /// Whether the View is over: closed, and its last render sent.
    ended: AtomicBool,
    /// Wakes who waits for that.
    end: Event,
    /// Nanoseconds without clicks after which the View closes.
    timeout: AtomicU64,
    /// Nanoseconds of the `Mono` deadline, moved forward on every click.
    deadline: AtomicU64,
    /// The deadline from the last click that was let through, for one that
    /// is refused: it must not keep the View open.
    earned: AtomicU64,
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
    /// The handler these were handed to, for the Views it opens.
    opener: Option<Arc<RouteOrigin>>,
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
    /// Whether the log said what an in-memory View cannot do there.
    #[cfg(target_arch = "wasm32")]
    warned: AtomicBool,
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
                #[cfg(target_arch = "wasm32")]
                warned: AtomicBool::new(false),
            }),
            opener: None,
        }
    }

    /// These Views, for the handler of `opener` to open one in.
    pub(crate) fn opened_by(mut self, opener: Option<Arc<RouteOrigin>>) -> Self {
        self.opener = opener;
        self
    }

    /// The handler that opened the View whose component `core` clicks on.
    pub(crate) fn origin_of(&self, core: &InteractionCore) -> Option<Arc<RouteOrigin>> {
        let (id, _) = parse_custom_id(core.custom_id.as_deref()?)?;
        self.slots().get(&id)?.origin.clone()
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
        let timeout = View::timeout(&view).unwrap_or(self.inner.timeout);
        let deadline = self.inner.clock.mono().saturating_add(timeout);
        let origin = self.opener.as_ref().map(|opener| {
            Arc::new(RouteOrigin {
                label: format!("view/{}", std::any::type_name_of_val(&view)),
                ..RouteOrigin::clone(opener)
            })
        });
        let slot = Arc::new(Slot {
            origin,
            view: crate::sync::Mutex::new(Box::new(view)),
            turns: Turns::default(),
            form: Arc::default(),
            owner,
            states,
            message: Mutex::new(None),
            ended: AtomicBool::new(false),
            end: Event::new(),
            timeout: AtomicU64::new(nanos(timeout)),
            deadline: AtomicU64::new(deadline.as_nanos()),
            earned: AtomicU64::new(deadline.as_nanos()),
            #[cfg(not(target_arch = "wasm32"))]
            timer: Mutex::new(None),
        });
        self.slots().insert(id, Arc::clone(&slot));
        #[cfg(target_arch = "wasm32")]
        if !self.inner.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "a View lives in the memory of this request or isolate: on a serverless platform \
                 its clicks usually arrive elsewhere and are answered with \"This menu expired.\"; \
                 use `#[component]` handlers there"
            );
        }
        self.expire_later(id, slot);
        Ok((id, reply))
    }

    /// Closes View `id` at once, such as one whose render could not be
    /// sent. Its expiry timer is cancelled with it (on wasm32 its expiry
    /// task ends at its deadline without effect).
    pub(crate) fn close(&self, id: u64) {
        drop(self.take(id));
    }

    /// Takes View `id` out, so that no click finds it any more. It is over
    /// once the result is dropped.
    fn take(&self, id: u64) -> Option<Closing> {
        self.slots().remove(&id).map(Closing)
    }

    /// The handle of the open View `id`, whose state is a `V`.
    pub(crate) fn handle<V: View>(&self, id: u64) -> Option<ViewHandle<V>> {
        let slot = self.slots().get(&id).cloned()?;
        Some(ViewHandle {
            views: Self {
                inner: Arc::clone(&self.inner),
                opener: None,
            },
            id,
            slot,
            view: PhantomData,
        })
    }

    /// Remembers that View `id` was sent as `message`.
    pub(crate) fn sent(&self, id: u64, message: &ReplyHandle) {
        if let Some(slot) = self.slots().get(&id) {
            slot.sent(message, &self.inner.tracker);
        }
    }

    /// The ID of the View whose render `reply` is, if it is one.
    pub(crate) fn shown_in(reply: &Reply) -> Option<u64> {
        let ids = reply.custom_ids();
        ids.into_iter()
            .find_map(|id| parse_custom_id(id).map(|(id, _)| id))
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
    /// The client calls it for every click on a View, and hands an error to
    /// the router's error handlers.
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
            let text = crate::texts::Translator::new(&interaction.states, &interaction.payload)
                .show_key(crate::texts::VIEW_EXPIRED, EXPIRED);
            if let Err(error) = responder
                .reply(Reply::new().content(text).ephemeral())
                .await
            {
                tracing::warn!(%error, "could not answer a click on a closed View");
            }
            return Ok(());
        };
        if slot.owner.is_some() && slot.owner != interaction.core.user_id {
            let text = crate::texts::Translator::new(&interaction.states, &interaction.payload)
                .show_key(crate::texts::NOT_YOURS, NOT_YOURS);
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
        let user = interaction.core.user_id;
        let opened = match slot.form.clicked(user, self.inner.clock.mono()) {
            Clicked::Go(opened) => opened,
            Clicked::Double => return Ok(responder.defer_update().await?),
            Clicked::Busy => return busy(&interaction).await,
        };
        // Open until this click had its turn; whether it counts is known
        // then.
        slot.extend(&*self.inner.clock);
        let click = ViewClick::new(Arc::clone(&slot.form), true);
        interaction.view_click = Some(Arc::clone(&click));
        let translator = crate::texts::Translator::new(&interaction.states, &interaction.payload);
        let ctx = ComponentCtx::new(Ctx::new(interaction)?)?;
        // One click at a time per View.
        let locked = slot.turns.wait(&*self.inner.clock, slot.view.lock()).await;
        let Some(mut view) = locked else {
            if slot.form.opened_since(opened, user) {
                // The second half of a double click that opened a form.
                return Ok(responder.defer_update().await?);
            }
            let text = translator.show_key(crate::texts::VIEW_WAITS, WAITS);
            responder
                .reply(Reply::new().content(text).ephemeral())
                .await?;
            return Ok(());
        };
        // Until the message shows what the action did: the next click would
        // otherwise overtake it, and `on_timeout` too.
        let running = RunningAction::begin(&slot, &*self.inner.clock);
        if !self.slots().contains_key(&id) {
            // Closed while this click waited for its turn.
            drop(running);
            drop(view);
            let text = translator.show_key(crate::texts::VIEW_EXPIRED, EXPIRED);
            responder
                .reply(Reply::new().content(text).ephemeral())
                .await?;
            return Ok(());
        }
        if slot.form.opened_since(opened, user) {
            // The click before this one opened a form: this was the second
            // half of a double click.
            return Ok(responder.defer_update().await?);
        }
        let refused = AtomicBool::new(false);
        let Some(work) = view.on_action(ctx, &action, &refused) else {
            drop(running);
            drop(view);
            let text = translator.show_key(crate::texts::COMPONENT_INVALID, INVALID);
            responder
                .reply(Reply::new().content(text).ephemeral())
                .await?;
            return Ok(());
        };
        let done = work.await;
        if refused.load(Ordering::Relaxed) {
            running.refused();
        }
        done?;
        let closes = click.closes();
        let reply = render(&**view, id);
        let timeout = nanos(view.timeout().unwrap_or(self.inner.timeout));
        // Over when this returns, with the last render sent.
        let _closing = if closes { self.take(id) } else { None };
        slot.timeout.store(timeout, Ordering::Relaxed);
        let mut reply = reply?;
        if closes {
            reply = reply.disable_components();
        }
        // Pending: the update is the click's answer. If the action answered
        // already, the responder edits the View's message by its ID instead
        // (the action's answer is now the interaction's response).
        match responder.update(reply).await.map_err(Error::from) {
            Ok(message) => {
                if !closes {
                    slot.sent(&message, &self.inner.tracker);
                }
                Ok(())
            }
            Err(error) if error.discord_code() == Some(rda_http::error::codes::UNKNOWN_MESSAGE) => {
                // The action deleted the message, or someone else did:
                // nobody can click the View any more.
                tracing::debug!(%error, "a View's message is gone; the View is closed");
                self.close(id);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Slot>>> {
        self.inner
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets go of the Views' messages once the client shuts down: they hold
    /// the REST client, whose task the shutdown waits for.
    #[cfg(not(target_arch = "wasm32"))]
    fn forget_messages_at_shutdown(&self) {
        let cancel = self.inner.tracker.cancellation().clone();
        let inner = Arc::downgrade(&self.inner);
        drop(self.inner.tracker.spawn(async move {
            cancel.cancelled().await;
            let Some(inner) = inner.upgrade() else { return };
            let slots: Vec<Arc<Slot>> = inner
                .slots
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .cloned()
                .collect();
            for slot in slots {
                let message = slot
                    .message
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                drop(message);
            }
        }));
    }

    /// Closes the View when its deadline passes; a click moves the timer.
    #[cfg(not(target_arch = "wasm32"))]
    fn expire_later(&self, id: u64, slot: Arc<Slot>) {
        let timers = self.inner.timers.get_or_init(|| {
            self.forget_messages_at_shutdown();
            rda_rt::timer::TimerService::new(Arc::clone(&self.inner.clock), &self.inner.tracker)
        });
        let deadline = Mono::from_nanos(slot.deadline.load(Ordering::Relaxed));
        // Weak, so an open View does not keep its store alive.
        let inner = Arc::downgrade(&self.inner);
        let timer = timers.insert(rda_rt::timer::Deadline::Mono(deadline), move || {
            let Some(inner) = inner.upgrade() else { return };
            if inner.expire(id) {
                return;
            }
            let views = Views {
                inner,
                opener: None,
            };
            let slot = views.slots().get(&id).cloned();
            if let Some(slot) = slot {
                if slot.is_overdue(&*views.inner.clock) {
                    // An action runs. The time starts again when it ends.
                    slot.extend(&*views.inner.clock);
                }
                // This timer is spent, so a new one takes its place.
                views.expire_later(id, slot);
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
                if inner.expire(id) {
                    return;
                }
                if slot.is_overdue(&*inner.clock) {
                    // An action runs. The time starts again when it ends.
                    slot.extend(&*inner.clock);
                }
            }
        }));
    }
}

/// The turn of a click on a View kept in memory. When it is over, also
/// because the action failed or was given up, the time without clicks starts
/// again.
///
/// Drop it before the View's lock, so that it is not the next click's turn
/// that ends.
struct RunningAction<'a> {
    slot: &'a Slot,
    clock: &'a dyn Clock,
    /// Ends after the restart: whoever finds the View idle finds it with its
    /// new deadline. `None` once the click was refused.
    turn: Option<Turn<'a>>,
}

impl<'a> RunningAction<'a> {
    fn begin(slot: &'a Slot, clock: &'a dyn Clock) -> Self {
        Self {
            slot,
            clock,
            turn: Some(slot.turns.begin(None)),
        }
    }

    /// Ends the turn of a click that [`View::check`] refused: the time
    /// without clicks goes on from where it was.
    fn refused(mut self) {
        // First the turn: a deadline that is over already closes the View at
        // once, unless an action runs.
        self.turn = None;
        self.slot.take_back();
    }
}

impl Drop for RunningAction<'_> {
    fn drop(&mut self) {
        if self.turn.is_some() {
            self.slot.restart(self.clock);
        }
    }
}

/// A View that takes no more clicks. It is over once this is dropped, also
/// when what was left to do failed.
struct Closing(Arc<Slot>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
        self.0.end.notify(usize::MAX);
    }
}

/// An open in-memory [`View`] from outside its actions: change its state
/// and show the change, close it, or wait until it is over. From
/// [`Ctx::reply_view`](super::ctx::Ctx::reply_view).
///
/// Use it for what no click causes: a countdown, a panel that follows a
/// queue or a game, a lobby that starts by itself. Clones name the same
/// View, and dropping the handles changes nothing: the View stays open.
///
/// Every method takes its turn with the View's actions and waits for the
/// one that runs. In an action of the same View they would wait for
/// themselves forever: change `self` there, and end the View with
/// [`ComponentCtx::close_view`].
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
///
/// struct Lobby {
///     players: Vec<UserId>,
///     seconds: u32,
/// }
///
/// #[view]
/// impl Lobby {
///     fn render(&self, ui: &mut Ui<Self>) {
///         ui.content(format!(
///             "{} players, starting in {} s",
///             self.players.len(),
///             self.seconds,
///         ));
///         ui.button("Join", Self::join);
///     }
///
///     #[action]
///     async fn join(&mut self, ctx: ComponentCtx) -> Result {
///         ensure!(!self.players.contains(&ctx.user_id()), "You are in already.");
///         self.players.push(ctx.user_id());
///         Ok(())
///     }
/// }
///
/// /// Starts a game in half a minute
/// #[command]
/// async fn play(ctx: Ctx) -> Result {
///     let game = Lobby { players: vec![], seconds: 30 };
///     let view = ctx.reply_view(game).anyone().await?;
///     for _ in 0..3 {
///         tokio::time::sleep(secs(10)).await;
///         view.update(|game| game.seconds -= 10).await?;
///     }
///     view.close().await?;
///     let players = view.read(|game| game.players.len()).await?;
///     ctx.followup(format!("Starting with {players} players.")).await?;
///     Ok(())
/// }
/// # let _ = play;
/// ```
pub struct ViewHandle<V> {
    views: Views,
    id: u64,
    slot: Arc<Slot>,
    view: PhantomData<fn() -> V>,
}

impl<V> Clone for ViewHandle<V> {
    fn clone(&self) -> Self {
        Self {
            views: self.views.clone(),
            id: self.id,
            slot: Arc::clone(&self.slot),
            view: PhantomData,
        }
    }
}

impl<V> fmt::Debug for ViewHandle<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewHandle")
            .field("open", &self.is_open())
            .finish_non_exhaustive()
    }
}

impl<V> ViewHandle<V> {
    /// Whether the View still takes clicks. It does not any more once an
    /// action or [`close`](Self::close) ended it, its time without clicks
    /// ran out, or its message was found deleted.
    pub fn is_open(&self) -> bool {
        self.views.slots().contains_key(&self.id)
    }

    /// The View's message as last sent or updated, to delete it or to link
    /// to it. `None` once the View's time ran out or the client shuts down.
    ///
    /// To change what it shows, use [`update`](Self::update): an edit of
    /// the message is gone with the next click.
    pub fn message(&self) -> Option<ReplyHandle> {
        self.slot.message()
    }

    /// Waits until the View is over, however it ends: an action or
    /// [`close`](Self::close) ended it, or its time without clicks ran out
    /// (its [`on_timeout`](View::on_timeout) has run then). Returns at once
    /// when it is over already, and when the client shuts down.
    ///
    /// Read what became of it with [`read`](Self::read).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// struct Offer {
    ///     taken_by: Option<UserId>,
    /// }
    ///
    /// #[view(timeout = secs(30), disable_on_timeout)]
    /// impl Offer {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content("Who wants it?").button("Me", Self::take);
    ///     }
    ///
    ///     #[action]
    ///     async fn take(&mut self, ctx: ComponentCtx) -> Result {
    ///         self.taken_by = Some(ctx.user_id());
    ///         ctx.close_view()
    ///     }
    /// }
    ///
    /// /// Gives something away
    /// #[command]
    /// async fn give(ctx: Ctx) -> Result {
    ///     let view = ctx.reply_view(Offer { taken_by: None }).anyone().await?;
    ///     view.closed().await;
    ///     match view.read(|offer| offer.taken_by).await? {
    ///         Some(user) => ctx.followup(format!("It goes to {}.", user.mention())).await?,
    ///         None => ctx.followup("Nobody wanted it.").await?,
    ///     };
    ///     Ok(())
    /// }
    /// # let _ = give;
    /// ```
    pub async fn closed(&self) {
        let ended = async {
            loop {
                let end = self.slot.end.listen();
                if self.slot.ended.load(Ordering::Acquire) {
                    return;
                }
                end.await;
            }
        };
        let cancel = self.views.inner.tracker.cancellation();
        // Waiting takes no place among the handlers that run.
        let _ = crate::waiting::waiting(cancel.run_until_cancelled(ended)).await;
    }

    /// Closes the View: its buttons, selects and menu items are grayed out
    /// and later clicks get "This menu expired.". Does nothing when it is
    /// closed already. [`on_timeout`](View::on_timeout) does not run, as no
    /// time ran out.
    ///
    /// # Errors
    ///
    /// An internal error when the render names an action that is not the
    /// View's; otherwise when Discord rejects the edit. The View is closed
    /// even then. A message that was deleted, or cannot be reached any more
    /// (an ephemeral one, 15 minutes after the last click), is no error.
    pub async fn close(&self) -> Result {
        let Some(_closing) = self.views.take(self.id) else {
            return Ok(());
        };
        let view = self.slot.view.lock().await;
        let reply = render(&**view, self.id)?.disable_components();
        self.slot.edit(reply).await?;
        Ok(())
    }
}

impl<V: View> ViewHandle<V> {
    /// Changes the View's state and updates the message to the new render.
    /// Returns whether the View is still open: `false` when it was closed
    /// before (`change` does not run then) or its message is gone.
    ///
    /// An ephemeral message can be edited for 15 minutes after the command or
    /// the last click. Later the state is changed, the View stays open, and
    /// the next click shows it.
    ///
    /// The time without clicks goes on: a View nobody clicks closes, however
    /// often it is updated. Discord allows few edits of one message (RDA
    /// waits when the limit is reached), so do not update more often than
    /// every few seconds.
    ///
    /// # Errors
    ///
    /// An internal error when the render names an action that is not the
    /// View's; otherwise when Discord rejects the edit. The state is
    /// changed even then, and the next click shows it.
    pub async fn update(&self, change: impl FnOnce(&mut V)) -> Result<bool> {
        let mut view = self.slot.view.lock().await;
        if !self.is_open() {
            return Ok(false);
        }
        change(state_of::<V>(&mut **view)?);
        let timeout = view.timeout().unwrap_or(self.views.inner.timeout);
        self.slot.timeout.store(nanos(timeout), Ordering::Relaxed);
        let edited = self.slot.edit(render(&**view, self.id)?).await?;
        if edited == Edited::Gone {
            self.views.close(self.id);
        }
        Ok(edited != Edited::Gone)
    }

    /// Reads the View's state, also after the View is closed.
    ///
    /// # Errors
    ///
    /// None at present; an internal error is reserved for a state that
    /// cannot be read.
    pub async fn read<R>(&self, read: impl FnOnce(&V) -> R) -> Result<R> {
        let mut view = self.slot.view.lock().await;
        Ok(read(state_of::<V>(&mut **view)?))
    }
}

/// The state behind `view`, which was opened as a `V`.
fn state_of<V: View>(view: &mut dyn ErasedView) -> Result<&mut V> {
    view.as_any()
        .downcast_mut()
        .ok_or_else(|| Error::internal("a View's handle names another type than the View has"))
}

impl Slot {
    /// The View's message as last sent or updated.
    fn message(&self) -> Option<ReplyHandle> {
        self.message
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Edits the View's message to `reply`, if there is one (any more).
    async fn edit(&self, reply: Reply) -> Result<Edited> {
        let Some(message) = self.message() else {
            return Ok(Edited::Gone);
        };
        edit_if_reachable(&message, reply).await
    }

    /// Whether the time without clicks is over.
    fn is_overdue(&self, clock: &dyn Clock) -> bool {
        self.deadline.load(Ordering::Relaxed) <= clock.mono().as_nanos()
    }

    /// Starts the time without clicks again.
    fn restart(&self, clock: &dyn Clock) {
        let deadline = self.extend(clock);
        self.earned.store(deadline.as_nanos(), Ordering::Relaxed);
    }

    /// Keeps the View open for its whole time from now on, until the click
    /// or action it is for turns out to count ([`restart`](Self::restart)) or
    /// not ([`take_back`](Self::take_back)).
    fn extend(&self, clock: &dyn Clock) -> Mono {
        let timeout = Duration::from_nanos(self.timeout.load(Ordering::Relaxed));
        let deadline = clock.mono().saturating_add(timeout);
        self.set_deadline(deadline);
        deadline
    }

    /// Goes back to the deadline from the last click that counted.
    fn take_back(&self) {
        self.set_deadline(Mono::from_nanos(self.earned.load(Ordering::Relaxed)));
    }

    fn set_deadline(&self, deadline: Mono) {
        self.deadline.store(deadline.as_nanos(), Ordering::Relaxed);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(timer) = &*self.timer.lock().unwrap_or_else(PoisonError::into_inner) {
            timer.reset(rda_rt::timer::Deadline::Mono(deadline));
        }
    }

    /// Remembers the View's message, unless the client shuts down.
    fn sent(&self, message: &ReplyHandle, tracker: &TaskTracker) {
        let mut kept = self.message.lock().unwrap_or_else(PoisonError::into_inner);
        // Checked with the lock held: whoever cancelled takes it after.
        if !tracker.cancellation().is_cancelled() {
            *kept = Some(message.detached());
        }
    }
}

impl Inner {
    /// Closes View `id` if its time without clicks is over and no action
    /// runs, and runs its [`View::on_timeout`]. Returns whether the View is
    /// closed now; it is not when an action or a click came in between.
    fn expire(&self, id: u64) -> bool {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(slot) = slots.get(&id) else {
                return true;
            };
            if slot.turns.is_running() || !slot.is_overdue(&*self.clock) {
                return false;
            }
            let slot = Arc::clone(slot);
            slots.remove(&id);
            slot
        };
        let closing = Closing(Arc::clone(&slot));
        drop(self.tracker.spawn(async move {
            let _closing = closing;
            let mut view = slot.view.lock().await;
            let ctx = ViewTimeout {
                id,
                message: slot
                    .message
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
                states: slot.states.clone(),
            };
            if let Err(error) = view.on_timeout(ctx).await {
                tracing::error!(%error, "a View's `on_timeout` failed");
            }
        }));
        true
    }
}

/// Tells the user of `interaction` that the View waits for somebody's answer
/// and takes no other click before.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(super) async fn waits(interaction: &IncomingInteraction) -> Result {
    let text = crate::texts::Translator::new(&interaction.states, &interaction.payload)
        .show_key(crate::texts::VIEW_WAITS, WAITS);
    interaction
        .responder
        .reply(Reply::new().content(text).ephemeral())
        .await?;
    Ok(())
}

/// Tells the user of `interaction` that somebody else fills in a form of
/// the View, which takes one click at a time.
pub(crate) async fn busy(interaction: &IncomingInteraction) -> Result {
    let text = crate::texts::Translator::new(&interaction.states, &interaction.payload)
        .show_key(crate::texts::VIEW_BUSY, BUSY);
    interaction
        .responder
        .reply(Reply::new().content(text).ephemeral())
        .await?;
    Ok(())
}

/// `duration` in nanoseconds, at most `u64::MAX` (over 500 years).
fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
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
        let request = rda_http::api::CreateMessageInteractionCallbackData::from(reply);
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
