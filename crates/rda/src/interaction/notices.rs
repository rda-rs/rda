//! What the author of a bot is told about interactions that went wrong
//! without an error to report: nobody answered, the answer came too late,
//! someone else answered, or no handler is registered.
//!
//! One wrong handler can cause the same line on every use, so each notice
//! is logged at its own level once per handler and at DEBUG afterwards.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_model::interaction::InteractionType;

use super::responder::Trouble;
use super::router::{logging_installed, print_to_stderr};
use super::{InteractionCore, Responder};
use crate::error::ErrorKind;

/// The most different notices remembered; more are logged at DEBUG, so
/// that names coming from outside cannot fill the memory or the log.
const REMEMBERED: usize = 1024;

/// Which notice a line is, to log each once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Late,
    AnsweredElsewhere,
    NoAnswer,
    ErrorNotAnswered,
    NoHandler,
}

/// The notices one router logged.
#[derive(Debug, Default)]
pub(crate) struct Notices(Mutex<HashSet<(Kind, String)>>);

impl Notices {
    /// Whether `kind` was not logged for `about` yet.
    fn is_first(&self, kind: Kind, about: &str) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.len() < REMEMBERED && seen.insert((kind, about.to_owned()))
    }

    /// Logs what went wrong with the first answer to an interaction
    /// `handler` got, if anything did.
    pub(crate) fn first_answer(&self, handler: &str, responder: &Responder) {
        match responder.trouble() {
            None => {}
            Some(Trouble::Late { after }) => self.late(handler, after),
            Some(Trouble::AnsweredElsewhere) => {
                // The cause is the whole process, not one handler.
                if self.is_first(Kind::AnsweredElsewhere, "") {
                    warn(handler, None, ANSWERED_ELSEWHERE);
                } else {
                    tracing::debug!(handler, "{ANSWERED_ELSEWHERE}");
                }
            }
        }
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Callback": the initial response must be sent within 3
    // seconds of receiving the event.
    fn late(&self, handler: &str, after: Duration) {
        let text = format!(
            "Discord refused the first answer to an interaction as too late, {:.1} s after the \
             interaction arrived here. It must be there within 3 s, so the user saw \"The \
             application did not respond\". Usual causes are blocking code in a handler (move it \
             into `tokio::task::spawn_blocking`), an overloaded host or a slow connection",
            after.as_secs_f64()
        );
        if self.is_first(Kind::Late, handler) {
            let docs = ErrorKind::InteractionExpired.docs_url();
            warn(handler, Some(&docs), &text);
        } else {
            tracing::debug!(handler, "{text}");
        }
    }

    /// Logs that `handler` returned without an answer.
    pub(crate) fn no_answer(&self, handler: &str) {
        const TEXT: &str = "the handler returned `Ok` without answering, so the user got a note \
             that there is nothing to show; answer with `ctx.reply(..)` on every path (a button or \
             menu can use `ctx.defer_update()`)";
        if self.is_first(Kind::NoAnswer, handler) {
            warn(handler, None, TEXT);
        } else {
            tracing::debug!(handler, "{TEXT}");
        }
    }

    /// Logs that `handler` failed and that the error handler which took its
    /// error returned without an answer.
    pub(crate) fn error_not_answered(&self, handler: &str) {
        const TEXT: &str = "an error handler returned `Ok` without answering, so the user got a \
             note that the interaction failed; answer with `ctx.reply(..)` or \
             `ctx.reply_default()`, or return `ctx.propagate()`";
        if self.is_first(Kind::ErrorNotAnswered, handler) {
            warn(handler, None, TEXT);
        } else {
            tracing::debug!(handler, "{TEXT}");
        }
    }

    /// Logs that no handler is registered for the interaction `core`.
    ///
    /// An unknown command is a mistake or an old deployment, so it is a
    /// warning. A click may also be on an old message whose wait is over,
    /// which is normal, so it is only information.
    pub(crate) fn no_handler(&self, core: &InteractionCore) {
        let name = core.name.as_deref().unwrap_or("?");
        let (about, text) = match core.kind {
            InteractionType::ApplicationCommand => (
                name.to_owned(),
                format!(
                    "the command `{name}` was used, but no handler is registered for it; add it \
                     to `.commands(..)`, or remove it from Discord if it is an old one. Commands \
                     a server made itself are handled with `.unknown_command(..)`"
                ),
            ),
            InteractionType::ApplicationCommandAutocomplete => (
                format!("{name} autocomplete"),
                format!(
                    "Discord asked for suggestions for the command `{name}`, but no autocomplete \
                     handler is registered for it"
                ),
            ),
            InteractionType::MessageComponent | InteractionType::ModalSubmit => {
                let custom_id = core.custom_id.as_deref().unwrap_or_default();
                // The library's own waits: a click after they ended.
                if custom_id.starts_with("rda:") {
                    return;
                }
                let start = fixed_start(custom_id);
                let (what, how) = if core.kind == InteractionType::ModalSubmit {
                    ("form was sent", "`.modals(..)`")
                } else {
                    ("button or menu was used", "`.components(..)`")
                };
                (
                    format!("{what} {start}"),
                    format!(
                        "a {what} whose custom ID starts with `{start}`, but no handler is \
                         registered for it; add its handler with {how}. This is normal when code \
                         that waited for it has stopped waiting"
                    ),
                )
            }
            _ => return,
        };
        let known = !self.is_first(Kind::NoHandler, &about);
        if known {
            tracing::debug!("{text}");
        } else if core.name.is_some() {
            warn(name, None, &text);
        } else {
            tracing::info!("{text}");
        }
    }
}

const ANSWERED_ELSEWHERE: &str = "someone else had already answered an interaction this bot \
     handled, so its first answer was lost; most likely a second copy of the bot runs with the \
     same token (each copy runs every handler), or other code of yours answers the interaction \
     itself";

/// Logs `text` as a warning, and prints it when the program has no log.
fn warn(handler: &str, docs: Option<&str>, text: &str) {
    tracing::warn!(handler, docs, "{text}");
    if !logging_installed() {
        print_to_stderr(&format!("rda: handler `{handler}`: {text}"));
    }
}

/// Logs that the panic breaker of `handler` opened for `cooldown`.
pub(crate) fn breaker_opened(handler: &str, panics: usize, cooldown: Duration) {
    let text = format!(
        "the handler panicked {panics} times within a minute and is switched off for {} s; \
         meanwhile its users are told that it is temporarily unavailable",
        cooldown.as_secs()
    );
    warn(handler, None, &text);
}

/// Logs that the panic breaker of `handler` closed again.
pub(crate) fn breaker_closed(handler: &str) {
    tracing::info!(handler, "the handler is switched on again after its panics");
}

/// The start of a custom ID that is the same for every use, for the log:
/// its leading letters, `-` and `_`. Never the whole ID, which can carry
/// data the bot put there.
fn fixed_start(custom_id: &str) -> &str {
    const MAX_CHARS: usize = 32;
    let end = custom_id
        .bytes()
        .take(MAX_CHARS)
        .take_while(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'-' | b'_'))
        .count();
    &custom_id[..end]
}

/// `text` cut to what one message holds, with an ellipsis at the end when
/// something is missing.
pub(crate) fn fit_message(text: String) -> String {
    use rda_http::builders::MAX_CONTENT_CHARS;
    if text.chars().count() <= MAX_CONTENT_CHARS {
        return text;
    }
    let mut cut: String = text.chars().take(MAX_CONTENT_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_notice_is_new_once_and_the_memory_is_bounded() {
        let notices = Notices::default();
        assert!(notices.is_first(Kind::NoAnswer, "ping"));
        assert!(!notices.is_first(Kind::NoAnswer, "ping"));
        assert!(notices.is_first(Kind::Late, "ping"));
        notices.error_not_answered("ping");
        assert!(
            !notices.is_first(Kind::ErrorNotAnswered, "ping"),
            "logged, though the handler itself was named before"
        );
        for index in 0..2 * REMEMBERED {
            notices.is_first(Kind::NoHandler, &index.to_string());
        }
        assert_eq!(notices.0.lock().unwrap().len(), REMEMBERED);
    }

    /// Counts the events above DEBUG.
    #[derive(Default)]
    struct Loud(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl tracing::Subscriber for Loud {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() < tracing::Level::DEBUG
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn a_user_who_closes_a_form_is_not_a_failed_handler() {
        use crate::Error;
        use crate::interaction::router::log_handler_error;

        let loud = Loud::default();
        let count = std::sync::Arc::clone(&loud.0);
        crate::test_logs::with_default(loud, || {
            log_handler_error(Some("report"), &Error::timed_out("no answer"));
            assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
            log_handler_error(Some("report"), &Error::internal("bug"));
            assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn a_custom_id_is_shown_without_its_data() {
        assert_eq!(fixed_start("vote:42:secret"), "vote");
        assert_eq!(fixed_start("close-ticket-9"), "close-ticket-");
        assert_eq!(fixed_start("Über"), "");
        assert_eq!(fixed_start(&"x".repeat(100)).len(), 32);
    }

    #[test]
    fn a_long_text_is_cut_to_one_message() {
        assert_eq!(fit_message("ü".repeat(2000)), "ü".repeat(2000));
        let cut = fit_message("ü".repeat(2001));
        assert_eq!(cut.chars().count(), 2000);
        assert!(cut.ends_with("ü…"));
    }
}
