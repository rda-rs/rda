//! Handing an interaction to its route.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Sleep};
use rda_http::builders::Reply;
use rda_model::interaction::{ApplicationCommandType, InteractionType};

use super::super::autocomplete::AutocompleteCtx;
use super::super::command::ResponseSettings;
use super::super::component::ComponentCtx;
use super::super::ctx::{Ctx, take_interaction};
use super::super::modal::ModalCtx;
use super::super::notices::{self, Notices};
use super::super::worker::InteractionHandler;
use super::super::{IncomingInteraction, InteractionCore, Responder};
use super::{
    BREAKER_PANICS, EXPIRED, ErrorSource, Route, RouteOrigin, Router, UNAVAILABLE, UNKNOWN,
    UNKNOWN_LABEL, is_prompt, log_handler_error, present, run_error_handlers,
};
use crate::error::{Error, ErrorKind, Result};
use crate::middleware::{Chain, point};
use crate::texts::{self, Translator};
use crate::unwind::CatchPanic;

impl InteractionHandler for Router {
    fn settings(&self, interaction: &IncomingInteraction) -> ResponseSettings {
        // The worker asks for the settings of every interaction, also of
        // those a View or a waiting handler takes instead of a route, so
        // their replies pass the outgoing middleware too: a View's those of
        // the handler that opened it, and like its they are ephemeral.
        let Some(route) = self.find(&interaction.core) else {
            let origin = view_origin(interaction);
            let scopes = origin.as_ref().map_or(&[][..], |origin| &origin.scopes);
            self.attach_outgoing(interaction, scopes);
            return if origin.is_some_and(|origin| origin.ephemeral) {
                ResponseSettings::new().ephemeral(true)
            } else {
                ResponseSettings::default()
            };
        };
        self.attach_outgoing(interaction, &self.scopes_of(&route, interaction));
        route
            .settings
            .as_ref()
            .map(|settings| settings(interaction))
            .unwrap_or_default()
    }

    fn handle(&self, mut interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        let route = self.find(&interaction.core);
        let scopes = route
            .as_ref()
            .map(|route| self.scopes_of(route, &interaction))
            .unwrap_or_default();
        self.attach_outgoing(&interaction, &scopes);
        let chains = Chains {
            commands: self.chain(&scopes),
            components: self.chain(&scopes),
            modals: self.chain(&scopes),
            autocomplete: self.chain(&scopes),
        };
        // The command's first (innermost), the global one last.
        let error_handlers = self.error_handlers(&scopes);
        let clock = Arc::clone(&self.clock);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let label = self.metric_label(&interaction.core);
        let shown = interaction
            .command_path()
            .map_or_else(|| label.clone(), std::borrow::Cow::into_owned);
        if let Some(route) = &route {
            let origin = self.origin(route, &interaction, &label, scopes);
            interaction.origin = Some(Arc::new(origin));
        }
        // Each subcommand is a handler of its own. Names that servers chose
        // stay `unknown`: there can be any number of them.
        let label = if label == UNKNOWN_LABEL {
            label
        } else {
            shown.clone()
        };
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let responder = interaction.responder.clone();
            let http = responder.http().clone();
            let Some(route) = route else {
                notices.no_handler(&interaction.core);
                let text = if is_prompt(&interaction.core) {
                    translator.show_key(texts::VIEW_EXPIRED, EXPIRED)
                } else {
                    translator.show_key(texts::NOT_AVAILABLE, UNKNOWN)
                };
                let unknown = Reply::new().content(text).ephemeral();
                if interaction.core.kind != InteractionType::ApplicationCommandAutocomplete {
                    let _ = responder.reply(unknown).await;
                }
                return;
            };
            let path = if route.scopes.is_some() {
                shown.as_str()
            } else {
                ""
            };
            let autocomplete =
                interaction.core.kind == InteractionType::ApplicationCommandAutocomplete;
            let (open, closed) = route.breakers.check(path, clock.mono());
            if closed {
                crate::observe::handler_circuit(&http, &label, false);
                notices::breaker_closed(&label);
            }
            if open {
                if autocomplete {
                    // Only choices can answer it; no suggestions it is.
                    return;
                }
                let _ = responder
                    .reply(
                        Reply::new()
                            .content(
                                translator.show_key(texts::TEMPORARILY_UNAVAILABLE, UNAVAILABLE),
                            )
                            .ephemeral(),
                    )
                    .await;
                return;
            }
            let core = interaction.core.clone();
            let states = interaction.states.clone();
            let deadline = interaction.deadline.clone();
            let this_use = Arc::clone(&interaction.this_use);
            let call = CatchPanic::call(|| invoke(Arc::clone(&route), interaction, &chains));
            let started = clock.mono();
            let outcome = match &deadline {
                Some(deadline) => before(call, clock.sleep_until(deadline.at)).await,
                None => Some(call.await),
            };
            crate::observe::handler_duration(
                &http,
                &label,
                clock.mono().saturating_duration_since(started),
            );
            let timed_out = outcome.is_none();
            let result = match outcome {
                Some(Ok(result)) => result,
                // The handler's future is dropped here; the error handlers
                // still get to answer before the worker's final cutoff.
                None => Err(deadline.as_ref().map_or_else(
                    || Error::internal("the handler timed out"),
                    |deadline| {
                        deadline.expire();
                        Error::timeout(deadline.limit)
                    },
                )),
                Some(Err(panic)) => {
                    let now = clock.mono();
                    if let Some(until) = route.breakers.record_panic(path, now, &label) {
                        crate::observe::handler_circuit(&http, &label, true);
                        notices::breaker_opened(
                            &label,
                            BREAKER_PANICS,
                            until.saturating_duration_since(now),
                        );
                    }
                    crate::observe::handler_panic(&http, &label);
                    // The route label (command name or registered custom ID
                    // prefix), never the custom ID itself: it can carry
                    // signed state and user input.
                    Err(Error::internal(format!(
                        "the handler for `{shown}` panicked{panic}"
                    )))
                }
            };
            let ending = match result {
                Ok(()) => Ending::Fine,
                Err(error) => {
                    crate::observe::handler_error(&http, &label, &error);
                    log_handler_error(Some(&shown), &error);
                    let mut ending = Ending::of(&error);
                    // The user waits where they sent the form, if the
                    // handler got that far.
                    let submission = this_use.unanswered_submission().await;
                    let answer = submission.as_ref().unwrap_or(&responder);
                    let source = ErrorSource::Interaction {
                        core: core.clone(),
                        responder: answer.clone(),
                        states,
                    };
                    let unhandled =
                        run_error_handlers(&error_handlers, error, &source, &translator).await;
                    // An autocomplete request can only be answered with
                    // choices: an empty list, and the error is only logged.
                    // After a timeout Discord says itself that there are none.
                    if autocomplete {
                        if !timed_out {
                            let none = Vec::<crate::interaction::autocomplete::Suggestion>::new();
                            let _ = crate::interaction::autocomplete::suggest(answer, none).await;
                        }
                    } else if let Some(error) = unhandled {
                        present(answer, &error, &translator).await;
                        ending = ending.presented();
                    }
                    if !matches!(ending, Ending::Failed)
                        && let Some(submission) = submission
                        && submission.is_unanswered().await
                    {
                        // Nothing was to be told; the form still has to close.
                        submission.dismiss().await;
                    }
                    ending
                }
            };
            // Only a command and a form it opened show that no answer came;
            // a task the handler started may still send it.
            if core.message_id.is_none()
                && !autocomplete
                && this_use.may_still_answer()
                && (responder.is_unanswered().await
                    || this_use.unanswered_submission().await.is_some())
            {
                if !responder.is_armed() {
                    responder.arm_auto_defer(responder.is_ephemeral_by_default());
                }
                let tracker = responder.tracker().clone();
                let (responder, shown) = (responder.clone(), shown.clone());
                let notices = Arc::clone(&notices);
                drop(tracker.spawn(async move {
                    let ended = std::pin::pin!(this_use.tasks_ended());
                    if let Some(deadline) = &deadline {
                        let _ = before(ended, clock.sleep_until(deadline.at)).await;
                    } else {
                        ended.await;
                    }
                    ending
                        .settle(&this_use, &responder, &translator, &notices, &shown)
                        .await;
                }));
            } else {
                ending
                    .settle(&this_use, &responder, &translator, &notices, &shown)
                    .await;
            }
            notices.first_answer(&shown, &responder);
        })
    }

    fn handle_view(
        &self,
        mut interaction: IncomingInteraction,
        views: crate::interaction::view::Views,
    ) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        // A View has no route of its own: what applies to the handler that
        // opened it applies to its clicks too, the global error handler
        // last.
        let origin = views.origin_of(&interaction.core);
        let error_handlers =
            self.error_handlers(origin.as_ref().map_or(&[], |origin| &origin.scopes));
        interaction.origin.clone_from(&origin);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let core = interaction.core.clone();
            let responder = interaction.responder.clone();
            let states = interaction.states.clone();
            let label = origin.as_ref().map_or("view", |origin| &origin.label);
            let plugin = origin.as_ref().and_then(|origin| origin.plugin);
            let work = async move {
                if let Some(plugin) = plugin {
                    crate::interaction::commands::check_on(&interaction, plugin).await?;
                }
                views.dispatch(interaction).await
            };
            let result = match CatchPanic(Box::pin(work)).await {
                Ok(result) => result,
                Err(panic) => {
                    crate::observe::handler_panic(responder.http(), "view");
                    Err(Error::internal(format!(
                        "the handler for `{label}` panicked{panic}"
                    )))
                }
            };
            notices.first_answer(label, &responder);
            let Err(error) = result else {
                return;
            };
            crate::observe::handler_error(responder.http(), "view", &error);
            log_handler_error(Some(label), &error);
            let mut ending = Ending::of(&error);
            let source = ErrorSource::Interaction {
                core,
                responder: responder.clone(),
                states,
            };
            if let Some(error) =
                run_error_handlers(&error_handlers, error, &source, &translator).await
            {
                present(&responder, &error, &translator).await;
                ending = ending.presented();
            }
            ending
                .settle_one(&responder, &translator, &notices, label)
                .await;
        })
    }

    fn has_interaction_middleware(&self) -> bool {
        !self.middlewares.chain::<point::Interaction>().is_empty()
    }

    fn enter(
        &self,
        mut interaction: IncomingInteraction,
        onward: crate::interaction::worker::Onward,
    ) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        let chain = self.middlewares.chain::<point::Interaction>();
        let ctx = match Ctx::new(interaction.clone()) {
            Ok(ctx) => ctx,
            // Without a user or a channel there is no context; the handler
            // reports it.
            Err(_) => return onward.run(interaction),
        };
        // It has no route yet, so only the global error handler applies.
        let error_handlers = self.error_handlers(&[]);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let autocomplete = interaction.core.kind == InteractionType::ApplicationCommandAutocomplete;
        let source = ErrorSource::Interaction {
            core: interaction.core.clone(),
            responder: interaction.responder.clone(),
            states: interaction.states.clone(),
        };
        let responder = interaction.responder;
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let went_on = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&went_on);
            let work = chain.run(ctx, move |ctx: Ctx| match take_interaction(ctx) {
                Ok(interaction) => {
                    flag.store(true, Ordering::Relaxed);
                    let work = onward.run(interaction);
                    Box::pin(async move {
                        work.await;
                        Ok(())
                    })
                }
                Err(error) => Box::pin(async move { Err(error) }),
            });
            let result = CatchPanic(work).await.unwrap_or_else(|panic| {
                Err(Error::internal(format!(
                    "an interaction middleware panicked{panic}"
                )))
            });
            // What went on is answered by whoever got it, maybe later.
            let went_on = went_on.load(Ordering::Relaxed);
            let error = match result {
                Ok(()) if went_on => return,
                Ok(()) => {
                    responder.answer_missing(&translator).await;
                    return;
                }
                Err(error) => error,
            };
            crate::observe::handler_error(responder.http(), "middleware", &error);
            log_handler_error(Some("interaction middleware"), &error);
            if went_on {
                return;
            }
            let mut ending = Ending::of(&error);
            if let Some(error) =
                run_error_handlers(&error_handlers, error, &source, &translator).await
                && !autocomplete
            {
                present(&responder, &error, &translator).await;
                ending = ending.presented();
            }
            ending
                .settle_one(&responder, &translator, &notices, "interaction middleware")
                .await;
        })
    }
}

/// How the handler of an interaction ended, which decides what the user is
/// told when nobody answered.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// It returned `Ok`.
    Fine,
    /// With an error that is nothing to tell: the user did not answer a
    /// wait in time, saw a note already, or cannot be told any more.
    Quiet,
    /// With another error, which an error handler took: it answers, unless
    /// it forgot to.
    Failed,
    /// With another error, which the default presentation told the user.
    Told,
}

impl Ending {
    fn of(error: &Error) -> Self {
        if error.is_shown()
            || matches!(
                error.kind(),
                ErrorKind::InteractionExpired | ErrorKind::WaitTimedOut
            )
        {
            Self::Quiet
        } else {
            Self::Failed
        }
    }

    /// The ending once the default presentation got the error.
    fn presented(self) -> Self {
        match self {
            Self::Failed => Self::Told,
            other => other,
        }
    }

    /// Resolves what is still without an answer once nothing can answer it
    /// any more: the interaction, and the form its handler waited for.
    async fn settle(
        self,
        this_use: &crate::interaction::one_use::OneUse,
        responder: &Responder,
        translator: &Translator,
        notices: &Notices,
        handler: &str,
    ) {
        match self {
            Self::Fine => {
                if this_use.settle(responder, translator).await {
                    notices.no_answer(handler);
                }
            }
            Self::Quiet => {
                this_use.settle(responder, translator).await;
            }
            Self::Failed | Self::Told => {
                // The note belongs where the user sent the form, if there
                // was one.
                let submission = this_use.unanswered_submission().await;
                let answer = submission.as_ref().unwrap_or(responder);
                self.settle_one(answer, translator, notices, handler).await;
            }
        }
    }

    /// Like [`settle`](Self::settle), for an interaction without a form.
    async fn settle_one(
        self,
        responder: &Responder,
        translator: &Translator,
        notices: &Notices,
        handler: &str,
    ) {
        match self {
            Self::Failed => {
                if responder.answer_failure(translator).await {
                    notices.error_not_answered(handler);
                }
            }
            Self::Fine | Self::Quiet => {
                responder.answer_missing(translator).await;
            }
            Self::Told => {}
        }
    }
}

/// Where the View `interaction` clicks on was opened.
fn view_origin(interaction: &IncomingInteraction) -> Option<Arc<RouteOrigin>> {
    interaction.views.as_ref()?.origin_of(&interaction.core)
}

/// Moves the last of `items` to `place`, in place of what is there.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(super) fn replace_with_last<T>(items: &mut Vec<T>, place: Option<usize>) {
    if let Some(place) = place.filter(|place| place + 1 < items.len()) {
        drop(items.swap_remove(place));
    }
}

/// Discord's number for the kind of command `core` invokes.
pub(super) fn command_type(core: &InteractionCore) -> i64 {
    // discord: interactions/application-commands.mdx, "Application
    // Command Object": the type defaults to 1 (CHAT_INPUT).
    core.command_type.map_or(1, ApplicationCommandType::value)
}

/// `work`'s output, or `None` if `deadline` fires first.
pub(crate) async fn before<T>(
    mut work: impl Future<Output = T> + Unpin,
    mut deadline: Sleep,
) -> Option<T> {
    std::future::poll_fn(|cx| {
        if let Poll::Ready(output) = Pin::new(&mut work).poll(cx) {
            return Poll::Ready(Some(output));
        }
        Pin::new(&mut deadline).poll(cx).map(|()| None)
    })
    .await
}

/// The middleware chains of one interaction's route: the global ones
/// first (outermost), then each scope's, the command's last.
struct Chains {
    commands: Chain<point::Command>,
    components: Chain<point::Component>,
    modals: Chain<point::Modal>,
    autocomplete: Chain<point::Autocomplete>,
}

/// Calls `route` for `interaction`, through the middleware of the
/// interaction's kind when there are any: command middleware for
/// commands, component middleware for clicks, modal middleware for
/// submissions and autocomplete middleware for autocomplete requests.
fn invoke(
    route: Arc<Route>,
    interaction: IncomingInteraction,
    chains: &Chains,
) -> BoxFuture<'static, Result> {
    let empty = match interaction.core.kind {
        InteractionType::ApplicationCommand => chains.commands.is_empty(),
        InteractionType::MessageComponent => chains.components.is_empty(),
        InteractionType::ModalSubmit => chains.modals.is_empty(),
        InteractionType::ApplicationCommandAutocomplete => chains.autocomplete.is_empty(),
        _ => true,
    };
    if empty {
        return route.handler.call(interaction);
    }
    let kind = interaction.core.kind;
    let ctx = match Ctx::new(interaction) {
        Ok(ctx) => ctx,
        Err(error) => return Box::pin(async move { Err(error) }),
    };
    match kind {
        // A middleware hands on the context it was given (or a clone), so
        // each still answers the interaction; a failed conversion only
        // stops this use.
        InteractionType::ApplicationCommand => {
            chains
                .commands
                .run(ctx, move |ctx: Ctx| match take_interaction(ctx) {
                    Ok(interaction) => route.handler.call(interaction),
                    Err(error) => Box::pin(async move { Err(error) }),
                })
        }
        InteractionType::MessageComponent => {
            match ComponentCtx::new(ctx) {
                Ok(ctx) => chains.components.run(ctx, move |ctx: ComponentCtx| {
                    match take_interaction(ctx.into_ctx()) {
                        Ok(interaction) => route.handler.call(interaction),
                        Err(error) => Box::pin(async move { Err(error) }),
                    }
                }),
                Err(error) => Box::pin(async move { Err(error) }),
            }
        }
        InteractionType::ModalSubmit => match ModalCtx::new(ctx) {
            Ok(ctx) => chains.modals.run(ctx, move |ctx: ModalCtx| {
                match take_interaction(ctx.into_ctx()) {
                    Ok(interaction) => route.handler.call(interaction),
                    Err(error) => Box::pin(async move { Err(error) }),
                }
            }),
            Err(error) => Box::pin(async move { Err(error) }),
        },
        _ => match AutocompleteCtx::from_command_ctx(ctx) {
            Ok(ctx) => chains.autocomplete.run(ctx, move |ctx: AutocompleteCtx| {
                route.handler.call(ctx.into_interaction())
            }),
            Err(error) => Box::pin(async move { Err(error) }),
        },
    }
}
