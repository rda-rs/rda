//! What a View and the click that runs one of its actions share: whose turn
//! it is, the form an action waits for, and whether the action closes the
//! View.
//!
//! Discord tells nobody that a user closed a form. An action that waits for
//! one would hold the View until the wait's timeout, so a later click of the
//! same user, which is only possible once the form is off their screen, ends
//! the wait.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_model::id::UserId;

use crate::race::{Either, first};
use crate::sync::Event;
use crate::waiting::{Waits, waiting};

/// A click this soon after a form was opened is the second half of a double
/// click, not one made after closing the form.
const DOUBLE_CLICK: Duration = Duration::from_secs(1);

/// How long a click waits for the action before it until it asks whether that
/// action itself waits for somebody. Well within the time an interaction has
/// to be answered in, and before the automatic defer.
const PATIENCE: Duration = Duration::from_secs(2);

/// The action a View runs now, if any: its clicks take turns.
#[derive(Debug, Default)]
pub(crate) struct Turns(Mutex<Option<Running>>);

/// The handler that has its turn, and whose click it handles.
#[derive(Debug)]
struct Running {
    waits: Option<Arc<Waits>>,
    // Only the persistent Views ask for it.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    user: Option<UserId>,
}

impl Running {
    fn is_waiting(&self) -> bool {
        self.waits.as_ref().is_some_and(|waits| waits.is_open())
    }
}

/// A click's turn, which ends when this is dropped.
#[derive(Debug)]
pub(crate) struct Turn<'a>(&'a Turns);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

impl Turns {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that the handler this is called in, for a click of `user`, has
    /// its turn. Call it with the View's lock held.
    pub(crate) fn begin(&self, user: Option<UserId>) -> Turn<'_> {
        *self.lock() = Some(Running {
            waits: crate::waiting::current(),
            user,
        });
        Turn(self)
    }

    /// Whether a click has its turn now.
    pub(crate) fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    /// Whether the action that runs now does nothing but wait for somebody,
    /// such as for the answer to a question.
    fn is_waiting(&self) -> bool {
        self.lock().as_ref().is_some_and(Running::is_waiting)
    }

    /// Whether the action that runs now was not started by `user` and does
    /// nothing but wait for somebody.
    #[cfg(feature = "gateway")]
    pub(crate) fn waits_for_another(&self, user: Option<UserId>) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|running| running.user != user && running.is_waiting())
    }

    /// Waits for `lock`, the lock of the View, and gives the handler's place
    /// among the running ones back meanwhile. `None` once it took a moment
    /// and the action before waits for somebody: that can take minutes, and
    /// what this click was for may be gone by then.
    pub(crate) async fn wait<T>(
        &self,
        clock: &dyn Clock,
        lock: impl Future<Output = T>,
    ) -> Option<T> {
        let mut lock = std::pin::pin!(lock);
        // Nobody before: not a wait.
        let free = std::future::poll_fn(|cx| Poll::Ready(lock.as_mut().poll(cx))).await;
        if let Poll::Ready(locked) = free {
            return Some(locked);
        }
        waiting(async {
            loop {
                match first(lock.as_mut(), clock.sleep(PATIENCE)).await {
                    Either::Left(locked) => return Some(locked),
                    Either::Right(()) if self.is_waiting() => return None,
                    Either::Right(()) => {}
                }
            }
        })
        .await
    }
}

/// The form that the running action of a View waits for, if any.
#[derive(Debug, Default)]
pub(crate) struct OpenForm(Mutex<Forms>);

#[derive(Default)]
struct Forms {
    /// How many forms the View's actions opened, and for whom the last.
    opened: u64,
    last: Option<UserId>,
    waiting: Option<Waiting>,
}

struct Waiting {
    user: UserId,
    since: Mono,
    /// Gone once the action waits no more.
    wait: Weak<GivenUp>,
}

#[derive(Debug, Default)]
struct GivenUp {
    done: AtomicBool,
    changed: Event,
}

/// An action's wait for a form, from [`OpenForm::open`].
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
#[derive(Debug)]
pub(crate) struct FormWait(Arc<GivenUp>);

#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
impl FormWait {
    fn is_given_up(&self) -> bool {
        self.0.done.load(Ordering::Acquire)
    }

    /// Completes when the user gave the form up.
    pub(crate) async fn given_up(&self) {
        while !self.is_given_up() {
            let changed = self.0.changed.listen();
            if self.is_given_up() {
                return;
            }
            changed.await;
        }
    }
}

impl std::fmt::Debug for Forms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forms")
            .field("opened", &self.opened)
            .field("waiting", &self.waiting.is_some())
            .finish()
    }
}

/// What a new click means for the form an action waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Clicked {
    /// Handle the click. The number of forms opened so far, for
    /// [`OpenForm::opened_since`].
    Go(u64),
    /// The second half of the double click that opened the form.
    Double,
    /// Somebody else fills in a form.
    Busy,
}

impl OpenForm {
    fn lock(&self) -> std::sync::MutexGuard<'_, Forms> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that `user` got a form at `now`, for as long as the returned
    /// wait lives.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn open(&self, user: UserId, now: Mono) -> FormWait {
        let wait = Arc::<GivenUp>::default();
        let mut forms = self.lock();
        forms.opened += 1;
        forms.last = Some(user);
        forms.waiting = Some(Waiting {
            user,
            since: now,
            wait: Arc::downgrade(&wait),
        });
        FormWait(wait)
    }

    /// A click of `user` at `now`: gives up the form they had open, since
    /// they could not click behind it.
    pub(crate) fn clicked(&self, user: Option<UserId>, now: Mono) -> Clicked {
        let mut forms = self.lock();
        let opened = forms.opened;
        let Some(waiting) = &forms.waiting else {
            return Clicked::Go(opened);
        };
        let Some(wait) = waiting.wait.upgrade() else {
            forms.waiting = None;
            return Clicked::Go(opened);
        };
        if Some(waiting.user) != user {
            return Clicked::Busy;
        }
        if now.saturating_duration_since(waiting.since) < DOUBLE_CLICK {
            return Clicked::Double;
        }
        forms.waiting = None;
        wait.done.store(true, Ordering::Release);
        wait.changed.notify(usize::MAX);
        Clicked::Go(opened)
    }

    /// Ends the wait for a form that `user` has open, because at `now` they
    /// did something that is not possible behind it. Returns whether there
    /// was one; the second half of a double click ends nothing.
    pub(crate) fn give_up(&self, user: UserId, now: Mono) -> bool {
        let waits = self
            .lock()
            .waiting
            .as_ref()
            .is_some_and(|waiting| waiting.wait.strong_count() > 0);
        waits && matches!(self.clicked(Some(user), now), Clicked::Go(_))
    }

    /// Whether `user` got a form since [`clicked`](Self::clicked) gave
    /// `opened`: a click made before that was the second half of a double
    /// click.
    pub(crate) fn opened_since(&self, opened: u64, user: Option<UserId>) -> bool {
        let forms = self.lock();
        forms.opened != opened && forms.last == user
    }
}

/// One click on a View, as its action sees it.
#[derive(Debug)]
pub(crate) struct ViewClick {
    /// The form the action may open and wait for.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) form: Arc<OpenForm>,
    /// Whether the View can be closed: only one kept in memory.
    in_memory: bool,
    close: AtomicBool,
}

impl ViewClick {
    pub(crate) fn new(form: Arc<OpenForm>, in_memory: bool) -> Arc<Self> {
        Arc::new(Self {
            form,
            in_memory,
            close: AtomicBool::new(false),
        })
    }

    /// Asks for the View to be closed after the action; `false` when it is
    /// not one that can be.
    pub(crate) fn close(&self) -> bool {
        self.close.store(true, Ordering::Relaxed);
        self.in_memory
    }

    /// Whether the action asked for it.
    pub(crate) fn closes(&self) -> bool {
        self.close.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Mono {
        Mono::from_nanos(millis * 1_000_000)
    }

    #[test]
    fn only_the_same_users_later_click_gives_up_a_form() {
        let (ada, bob) = (UserId::new(1), UserId::new(2));
        let form = OpenForm::default();
        assert_eq!(form.clicked(ada, at(0)), Clicked::Go(0));
        let wait = form.open(ada.unwrap(), at(100));
        assert!(form.opened_since(0, ada));
        assert!(!form.opened_since(0, bob));
        assert!(!form.opened_since(1, ada));
        assert_eq!(form.clicked(ada, at(300)), Clicked::Double);
        assert_eq!(form.clicked(bob, at(5_000)), Clicked::Busy);
        assert!(!wait.is_given_up());
        assert_eq!(form.clicked(ada, at(5_000)), Clicked::Go(1));
        assert!(wait.is_given_up());
        assert_eq!(form.clicked(bob, at(5_000)), Clicked::Go(1));
    }

    #[test]
    fn a_form_nobody_waits_for_any_more_holds_nothing() {
        let form = OpenForm::default();
        drop(form.open(UserId::new(1).unwrap(), at(0)));
        assert_eq!(form.clicked(UserId::new(2), at(10)), Clicked::Go(1));
    }

    #[test]
    fn a_form_is_given_up_once_and_only_by_its_user() {
        let (ada, bob) = (UserId::new(1).unwrap(), UserId::new(2).unwrap());
        let form = OpenForm::default();
        assert!(!form.give_up(ada, at(0)), "no form is open");
        let wait = form.open(ada, at(0));
        assert!(!form.give_up(ada, at(500)), "a double click");
        assert!(!form.give_up(bob, at(5_000)));
        assert!(!wait.is_given_up());
        assert!(form.give_up(ada, at(5_000)));
        assert!(wait.is_given_up());
        assert!(!form.give_up(ada, at(6_000)));
    }
}
