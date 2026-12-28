//! What all contexts of one use of a handler share: the interaction (or
//! message) that started it, and the clicks and forms its waits took.
//!
//! A click or a form that a wait takes reaches no route of its own, so
//! nobody would answer it when the handler does not, and nothing would say
//! how. [`Taker`] hands it what applies to the handler that waited, and
//! [`OneUse`] keeps what has to be looked at when that handler ends.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::rt::MaybeSend;

use super::Responder;
use super::ctx::Ctx;
#[cfg(feature = "gateway")]
use super::ctx::States;
use super::view_click::OpenForm;
use crate::sync::Event;
use crate::texts::Translator;

/// One use of a handler.
#[derive(Debug, Default)]
pub(crate) struct OneUse {
    /// The form the handler waits for.
    pub(crate) form: OpenForm,
    /// The submission of the form a command opened, once a wait took it. It
    /// is the only taken interaction whose missing answer the user would
    /// see: a click, and a form opened from one, are acknowledged without a
    /// trace.
    submission: Mutex<Option<Responder>>,
    /// The last form a wait took, wherever it was opened.
    last_form: Mutex<Option<Responder>>,
    tasks: Arc<Tasks>,
}

/// The tasks the handler started with `ctx.spawn`.
#[derive(Debug, Default)]
struct Tasks {
    running: AtomicUsize,
    ended: Event,
}

/// A running task; dropping it ends the task.
struct Running(Arc<Tasks>);

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.ended.notify(usize::MAX);
        }
    }
}

impl OneUse {
    /// `task`, counted as running until it ends or is dropped.
    pub(crate) fn track<F>(
        &self,
        task: F,
    ) -> impl Future<Output = ()> + MaybeSend + 'static + use<F>
    where
        F: Future<Output = ()> + MaybeSend + 'static,
    {
        self.tasks.running.fetch_add(1, Ordering::AcqRel);
        let running = Running(Arc::clone(&self.tasks));
        async move {
            let _running = running;
            task.await;
        }
    }

    fn has_tasks(&self) -> bool {
        self.tasks.running.load(Ordering::Acquire) > 0
    }

    /// Whether a task may still answer once the handler returned: one runs,
    /// and somebody besides the caller kept a context of this use.
    pub(crate) fn may_still_answer(self: &Arc<Self>) -> bool {
        self.has_tasks() && Arc::strong_count(self) > 1
    }

    /// Completes when no task runs.
    pub(crate) async fn tasks_ended(&self) {
        while self.has_tasks() {
            let ended = self.tasks.ended.listen();
            if !self.has_tasks() {
                return;
            }
            ended.await;
        }
    }

    /// The last form a wait of this handler took: where the user is.
    #[cfg_attr(not(feature = "persist"), allow(dead_code))]
    pub(crate) fn last_form(&self) -> Option<Responder> {
        self.last_form
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The submission of the form the command opened, if a wait took it and
    /// nobody answered it.
    pub(crate) async fn unanswered_submission(&self) -> Option<Responder> {
        let submission = self
            .submission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        submission.is_unanswered().await.then_some(submission)
    }

    /// Resolves what a handler that returned `Ok` left unanswered: its own
    /// interaction, answered through `responder`, and the form it waited
    /// for. Returns whether an answer was missing.
    pub(crate) async fn settle(&self, responder: &Responder, translator: &Translator) -> bool {
        let missing = responder.answer_missing(translator).await;
        let Some(submission) = self.unanswered_submission().await else {
            return missing;
        };
        if responder.has_followed_up() {
            // The handler answered, only not where the user sent the form.
            submission.dismiss().await;
            return missing;
        }
        submission.answer_missing(translator).await
    }
}

/// What an interaction that a wait takes gets from the handler that waits.
#[cfg(feature = "gateway")]
#[derive(Clone)]
pub(crate) struct Taker {
    states: States,
    /// `None` for an event handler, which has none of this.
    from: Option<Waiting>,
}

/// The use whose handler waits.
#[cfg(feature = "gateway")]
#[derive(Clone)]
struct Waiting {
    this: Arc<OneUse>,
    ephemeral: bool,
    outgoing: Option<crate::middleware::Chain<crate::middleware::point::Outgoing>>,
    opener: Option<Arc<super::router::RouteOrigin>>,
}

#[cfg(feature = "gateway")]
impl Taker {
    /// The handler of `ctx`.
    pub(crate) fn of(ctx: &Ctx) -> Self {
        Self {
            states: ctx.states().clone(),
            from: Some(Waiting {
                this: Arc::clone(ctx.this_use()),
                ephemeral: ctx.answers_privately(),
                outgoing: ctx.outgoing_chain().cloned(),
                opener: ctx.opener().cloned(),
            }),
        }
    }

    /// An event handler with the shared values `states`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn event(states: &States) -> Self {
        Self {
            states: states.clone(),
            from: None,
        }
    }

    /// Makes `taken` belong to the handler. The worker hands waits an
    /// interaction before a router filled in the shared values, and without
    /// a route it knows none of the settings either.
    pub(crate) fn hand_over(&self, taken: &mut super::IncomingInteraction) {
        taken.states = self.states.clone();
        let Some(from) = &self.from else { return };
        taken.this_use = Arc::clone(&from.this);
        taken.opener.clone_from(&from.opener);
        taken
            .responder
            .belong_to(from.ephemeral, from.outgoing.as_ref());
        if taken.core.kind == rda_model::interaction::InteractionType::ModalSubmit {
            let keep = |place: &Mutex<Option<Responder>>| {
                *place.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(taken.responder.clone());
            };
            keep(&from.this.last_form);
            if taken.core.message_id.is_none() {
                keep(&from.this.submission);
            }
        }
    }
}

impl Ctx {
    /// Starts counting `task` as one of this use, for
    /// [`OneUse::may_still_answer`].
    pub(crate) fn track<F>(
        &self,
        task: F,
    ) -> impl Future<Output = ()> + MaybeSend + 'static + use<F>
    where
        F: Future<Output = ()> + MaybeSend + 'static,
    {
        self.this_use().track(task)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_use_knows_its_tasks_until_they_end_or_are_dropped() {
        let this = Arc::<OneUse>::default();
        this.tasks_ended().await;
        let kept = Arc::clone(&this);
        let first = this.track(async move { drop(kept) });
        let second = this.track(std::future::pending());
        assert!(this.may_still_answer());
        first.await;
        assert!(!this.may_still_answer(), "nobody else kept the use");
        let ended = tokio::spawn({
            let this = Arc::clone(&this);
            async move { this.tasks_ended().await }
        });
        tokio::task::yield_now().await;
        assert!(!ended.is_finished());
        drop(second);
        ended.await.unwrap();
    }
}
