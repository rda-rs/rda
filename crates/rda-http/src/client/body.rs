//! A request body, and what is sent beside it.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::HeaderValue;

use crate::transport::is_upload;

/// A request body with its content type.
///
/// Its `Debug` output shows the content type and the length, not the
/// bytes, which may hold credentials (an OAuth2 token request's form).
#[derive(Clone)]
#[non_exhaustive]
pub struct Body {
    /// The bytes sent.
    pub bytes: Bytes,
    /// The `Content-Type` header value.
    pub content_type: &'static str,
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Body")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

impl Body {
    /// A body of `bytes` sent with the `Content-Type` `content_type`.
    pub fn new(bytes: impl Into<Bytes>, content_type: &'static str) -> Self {
        Self {
            bytes: bytes.into(),
            content_type,
        }
    }

    /// A JSON body.
    pub fn json(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            content_type: "application/json",
        }
    }

    /// Whether sending the body takes the time of an upload.
    pub(super) fn is_upload(&self) -> bool {
        is_upload(self.content_type, self.bytes.len())
    }
}

/// The condition of [`Request::only_if`](crate::request::Request::only_if).
#[derive(Clone)]
pub(crate) struct Condition(Arc<dyn Fn() -> bool + Send + Sync>);

impl Condition {
    pub(crate) fn new(wanted: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(wanted))
    }
}

impl fmt::Debug for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Condition(..)")
    }
}

/// Headers one request sends besides the client's own, and how it may be
/// sent.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExtraHeaders {
    /// `X-Audit-Log-Reason`, already encoded.
    pub(crate) reason: Option<HeaderValue>,
    /// An `Authorization` value that replaces the bot token, such as a
    /// user's bearer token. Marked sensitive.
    pub(crate) authorization: Option<HeaderValue>,
    /// Headers added with [`Request::header`](crate::request::Request::header),
    /// in the order they were added. Marked sensitive.
    pub(crate) other: Vec<(http::HeaderName, HeaderValue)>,
    /// The timeout set for this request alone.
    pub(crate) timeout: Option<Duration>,
    /// Asked right before each attempt.
    pub(crate) condition: Option<Condition>,
    /// Whether the caller said the request is safe to repeat, whatever its
    /// method. Not a header.
    pub(crate) idempotent: bool,
}

impl ExtraHeaders {
    /// Whether the request is like any other of its route, so that callers
    /// may share one.
    pub(super) fn is_empty(&self) -> bool {
        self.reason.is_none()
            && self.authorization.is_none()
            && self.other.is_empty()
            && self.timeout.is_none()
            && self.condition.is_none()
    }

    /// Whether the request is still to be sent.
    pub(super) fn wanted(&self) -> bool {
        self.condition
            .as_ref()
            .is_none_or(|condition| (condition.0)())
    }
}
