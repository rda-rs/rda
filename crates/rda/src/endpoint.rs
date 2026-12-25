//! What the HTTP endpoints exchange with the server in front of them:
//! the request as received, the response to write, and the limits every
//! server applies. Shared by the built-in server (native targets) and
//! by handlers embedded in another server or a serverless platform.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Mono;
use rda_rt::crypto::VerifyError;

/// The largest request body accepted: 1 MiB.
pub(crate) const MAX_BODY: usize = 1024 * 1024;

/// Whether a `Content-Length` header value announces a body larger than
/// [`MAX_BODY`], so the request can be refused with `413` before its body
/// is read. A value that is not a plain number says nothing about the
/// size: the body is then read (up to the limit) and checked.
#[cfg_attr(
    not(all(feature = "worker-09", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) fn declared_too_large(content_length: &str) -> bool {
    let length = content_length.trim();
    !length.is_empty()
        && length.bytes().all(|byte| byte.is_ascii_digit())
        && length
            .parse::<usize>()
            .map_or(true, |length| length > MAX_BODY)
}

/// One request whose head and body were read in full.
#[derive(Debug)]
pub(crate) struct Request {
    /// The headers, names lowercased, in arrival order.
    pub(crate) headers: Vec<(String, String)>,
    /// The raw body.
    pub(crate) body: Vec<u8>,
    /// When its first byte arrived.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) received_at: Mono,
}

impl Request {
    /// The value of the first header named `name` (lowercase), if any.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A response to write.
#[derive(Debug)]
pub(crate) struct Response {
    /// The status line's code and reason, such as `200 OK`.
    pub(crate) status: &'static str,
    /// The body's content type, if it has a body.
    pub(crate) content_type: Option<&'static str>,
    /// The body.
    pub(crate) body: Vec<u8>,
    /// Extra header lines, each ending in CRLF; written by the built-in
    /// server only.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) headers: &'static str,
    /// Run once the response is delivered; see [`on_written`](Self::on_written).
    written: Option<OnWritten>,
}

/// What a [`Response`] runs once it is delivered.
struct OnWritten(Box<dyn FnOnce() + Send>);

impl std::fmt::Debug for OnWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnWritten")
    }
}

impl Response {
    /// The three-digit code the status line starts with.
    pub(crate) fn status_code(&self) -> u16 {
        self.status
            .get(..3)
            .and_then(|code| code.parse().ok())
            .unwrap_or(500)
    }

    /// A response with no body.
    pub(crate) fn empty(status: &'static str) -> Self {
        Self {
            status,
            content_type: None,
            body: Vec::new(),
            headers: "",
            written: None,
        }
    }

    /// A response with a short plain-text body.
    pub(crate) fn text(status: &'static str, text: &str) -> Self {
        Self {
            status,
            content_type: Some("text/plain; charset=utf-8"),
            body: format!("{text}\n").into_bytes(),
            headers: "",
            written: None,
        }
    }

    /// A response with `body` of type `content_type`.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) fn with_body(
        status: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    ) -> Self {
        Self {
            status,
            content_type: Some(content_type),
            body,
            headers: "",
            written: None,
        }
    }

    /// Runs `written` once the response is delivered, and never when it
    /// is not (the closure is dropped instead).
    ///
    /// What "delivered" means depends on the server in front: the
    /// built-in server runs it after the response bytes were written to
    /// the connection in full, and drops it when the write fails or times
    /// out. Where the response is handed to another server (an
    /// `InteractionHandler` embedded in one, or a Cloudflare Worker), which
    /// cannot report its writes, it runs when the response is handed over.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    #[must_use]
    pub(crate) fn on_written(mut self, written: impl FnOnce() + Send + 'static) -> Self {
        self.written = Some(OnWritten(Box::new(written)));
        self
    }

    /// Runs the closure given to [`on_written`](Self::on_written), if any:
    /// the response was delivered.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) fn delivered(&mut self) {
        if let Some(OnWritten(written)) = self.written.take() {
            written();
        }
    }
}

/// Answers the requests of one path of the built-in server.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait Endpoint: MaybeSend + MaybeSync + 'static {
    /// The response to `request`.
    fn handle(&self, request: Request) -> BoxFuture<'static, Response>;
}

/// What the built-in server answers.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct Routes {
    /// The endpoints by path, answering `POST`.
    pub(crate) endpoints: Vec<(String, Arc<dyn Endpoint>)>,
    /// The paths that answer `GET` and `HEAD` with `200`, for health
    /// checks.
    pub(crate) health: Vec<String>,
}

/// What is wrong with a `path` set for `what`, if anything: requests name
/// paths with a leading `/`, so any other would never be found.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn path_problem(what: &str, path: &str) -> Option<String> {
    (!path.starts_with('/')).then(|| format!("{what} `{path}` must start with `/`"))
}

/// How often a request refused for its age is logged as a warning.
const CLOCK_WARNING_INTERVAL: Duration = Duration::from_secs(60);

/// How many wrong signatures in a row, before the first right one, hint at
/// a wrong public key. Discord itself sends a few on purpose.
const KEY_WARNING_AFTER: u32 = 3;

/// Logs the requests an endpoint refuses for their signature: at DEBUG,
/// since anyone can send one, but as a warning when the refusals point at
/// a mistake in the bot's setup, which nothing else would show.
#[derive(Default)]
pub(crate) struct Refusals(Mutex<RefusalState>);

#[derive(Default)]
struct RefusalState {
    /// Whether a signature was ever right: then the key is.
    key_works: bool,
    /// Wrong signatures so far, counted until one is right.
    wrong: u32,
    /// When the next warning about the clock may be logged.
    clock_warning_at: Option<Mono>,
}

/// What a refusal says about the setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint {
    Nothing,
    Clock,
    Key,
}

impl Refusals {
    /// The signature of a request was right.
    pub(crate) fn verified(&self) {
        self.lock().key_works = true;
    }

    /// Logs that `what` (such as `interaction`) was refused with `error`
    /// at `now`.
    pub(crate) fn refused(&self, what: &'static str, error: &VerifyError, now: Mono) {
        let hint = self.lock().hint(error, now);
        match hint {
            Hint::Clock => tracing::warn!(
                %error,
                "refused a correctly signed {what} request for its time; synchronise this \
                 machine's clock (NTP), or Discord's requests keep failing"
            ),
            Hint::Key => tracing::warn!(
                "refused {KEY_WARNING_AFTER} {what} requests for their signature and accepted \
                 none so far; if Discord cannot reach the bot, check that the public key is \
                 the one on the application's General Information page"
            ),
            Hint::Nothing => tracing::debug!(%error, "refused a {what} request"),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RefusalState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RefusalState {
    fn hint(&mut self, error: &VerifyError, now: Mono) -> Hint {
        match error {
            // Only checked once the signature was found right.
            VerifyError::OutsideWindow { .. } => {
                self.key_works = true;
                if self.clock_warning_at.is_some_and(|at| now < at) {
                    return Hint::Nothing;
                }
                self.clock_warning_at = Some(now.saturating_add(CLOCK_WARNING_INTERVAL));
                Hint::Clock
            }
            VerifyError::BadSignature if !self.key_works => {
                self.wrong = self.wrong.saturating_add(1);
                if self.wrong == KEY_WARNING_AFTER {
                    Hint::Key
                } else {
                    Hint::Nothing
                }
            }
            _ => Hint::Nothing,
        }
    }
}

/// How long running handlers get to finish after the server stops.
pub(crate) const SHUTDOWN_ALLOWANCE: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_that_point_at_the_setup_are_told_apart() {
        use rda_base::time::Wall;
        let late = VerifyError::OutsideWindow {
            signed_at: Wall::from_unix_millis(0),
            now: Wall::from_unix_millis(90_000),
        };
        let start = Mono::from_nanos(0);
        let mut state = RefusalState::default();
        // Three wrong signatures and never a right one: once.
        let hints: Vec<_> = (0..5)
            .map(|_| state.hint(&VerifyError::BadSignature, start))
            .collect();
        let quiet = Hint::Nothing;
        assert_eq!(hints, [quiet, quiet, Hint::Key, quiet, quiet]);
        // Headers that are no signature at all say nothing about the key.
        let mut state = RefusalState::default();
        for _ in 0..5 {
            assert_eq!(state.hint(&VerifyError::MalformedSignature, start), quiet);
        }
        // The clock: at most once a minute. The key is known to be right.
        assert_eq!(state.hint(&late, start), Hint::Clock);
        assert_eq!(state.hint(&late, start), quiet);
        let later = start.saturating_add(CLOCK_WARNING_INTERVAL);
        assert_eq!(state.hint(&late, later), Hint::Clock);
        for _ in 0..5 {
            assert_eq!(state.hint(&VerifyError::BadSignature, later), quiet);
        }
    }

    #[test]
    fn a_declared_length_past_the_limit_is_too_large() {
        assert!(!declared_too_large("0"));
        assert!(!declared_too_large(&MAX_BODY.to_string()));
        assert!(!declared_too_large(" 512 "));
        assert!(declared_too_large(&(MAX_BODY + 1).to_string()));
        assert!(declared_too_large("99999999999999999999999"));
        // Not a number: the size is checked on the body instead.
        for unknown in ["", "-1", "+3", "1e9", "abc"] {
            assert!(!declared_too_large(unknown), "{unknown:?}");
        }
    }
}
