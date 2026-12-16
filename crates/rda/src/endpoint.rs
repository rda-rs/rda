//! What the HTTP endpoints exchange with the server in front of them:
//! the request as received, the response to write, and the limits every
//! server applies. Shared by the built-in server (native targets) and
//! by handlers embedded in another server or a serverless platform.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Mono;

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

/// The endpoints by path.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Routes = Vec<(String, Arc<dyn Endpoint>)>;

/// How long running handlers get to finish after the server stops.
pub(crate) const SHUTDOWN_ALLOWANCE: Duration = Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;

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
