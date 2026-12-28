//! [`FetchTransport`]: requests through the JavaScript `fetch` function, for
//! `wasm32` targets (Cloudflare Workers, Deno, Node.js, browsers).
//!
//! The helpers at the top hold the transport's decisions as plain
//! functions, so native tests cover them; the transport itself is compiled
//! on `wasm32` only.

use std::time::Duration;

use super::TransportErrorKind;

/// Response headers the transport drops. `fetch` always decompresses
/// the body, so the encoding and the length Discord sent no longer
/// describe the bytes handed back.
const DROPPED_HEADERS: [&str; 2] = ["content-encoding", "content-length"];

/// Whether the response header `name` (lowercase) is passed on.
fn keeps_header(name: &str) -> bool {
    !DROPPED_HEADERS.contains(&name)
}

/// What a rejected `fetch` promise means, from the rejection's `name`.
///
/// A timeout aborts the request through its signal (`TimeoutError`, or
/// `AbortError` in runtimes that report every abort so). Every other
/// rejection is a `TypeError` that does not say whether the request left
/// the machine, so it counts as possibly applied.
fn classify_rejection(name: Option<&str>) -> TransportErrorKind {
    match name {
        Some("TimeoutError" | "AbortError") => TransportErrorKind::Timeout,
        _ => TransportErrorKind::Other,
    }
}

/// Whether a declared `Content-Length` already exceeds `limit`, so the
/// body need not be read.
fn declared_too_large(content_length: Option<&str>, limit: usize) -> bool {
    content_length
        .and_then(|length| length.trim().parse::<u64>().ok())
        .is_some_and(|length| length > limit as u64)
}

/// The timeout in whole milliseconds for `AbortSignal.timeout`, at least
/// one and at most `u32::MAX`.
fn timeout_millis(timeout: Duration) -> u32 {
    u32::try_from(timeout.as_millis())
        .unwrap_or(u32::MAX)
        .max(1)
}

#[cfg(target_arch = "wasm32")]
pub use wasm::FetchTransport;

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::time::Duration;

    use bytes::Bytes;
    use js_sys::{Array, Promise, Reflect, Uint8Array};
    use rda_base::rt::BoxFuture;
    use wasm_bindgen::{JsCast as _, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{AbortSignal, Headers, Request, RequestInit, RequestRedirect, Response};

    use super::super::{
        RequestTimeout, ResponseLimit, Transport, TransportConfig, TransportError,
        TransportErrorKind,
    };
    use super::{classify_rejection, declared_too_large, keeps_header, timeout_millis};

    #[wasm_bindgen::prelude::wasm_bindgen]
    extern "C" {
        /// The global `fetch`: present in Workers, Deno, Node.js 18+ and
        /// browsers alike, unlike `window.fetch`.
        #[wasm_bindgen(js_name = fetch)]
        fn global_fetch(request: &Request) -> Promise;
    }

    /// Sends requests with the JavaScript runtime's `fetch`; the transport
    /// for `wasm32`, used by default there (feature `fetch`).
    ///
    /// It keeps the rules every [`Transport`] follows:
    ///
    /// - **No redirects.** Requests use `redirect: "manual"`. A runtime
    ///   that hides the redirect (browsers answer with an opaque response
    ///   of status 0) produces an error instead of a response.
    /// - **No URL in errors**: messages name only what failed.
    /// - **Timeout and body limit** from [`TransportConfig::timeout`]
    ///   (through `AbortSignal.timeout`) and
    ///   [`TransportConfig::body_limit`]. The connect timeout and the
    ///   pool settings do not apply: the runtime manages connections.
    ///
    /// `fetch` always decompresses bodies; the transport drops the
    /// `Content-Encoding` and `Content-Length` headers, which no longer
    /// match the bytes it returns.
    ///
    /// Browsers refuse to set some headers (such as `User-Agent`) and
    /// would send cookies of the page's origin; run bots in a server-side
    /// runtime such as Cloudflare Workers, Deno or Node.js.
    #[derive(Clone, Debug)]
    pub struct FetchTransport {
        timeout: Duration,
        body_limit: usize,
    }

    impl FetchTransport {
        /// A transport with `config`'s timeout and body limit.
        #[must_use]
        pub fn new(config: &TransportConfig) -> Self {
            Self {
                timeout: config.timeout,
                body_limit: config.body_limit,
            }
        }
    }

    impl Default for FetchTransport {
        fn default() -> Self {
            Self::new(&TransportConfig::default())
        }
    }

    /// An error of `kind` whose message is `message`.
    fn error(kind: TransportErrorKind, message: &str) -> TransportError {
        TransportError::new(kind, Some(message.into()))
    }

    /// The `name` property of a JavaScript error, if it has one.
    fn error_name(value: &JsValue) -> Option<String> {
        Reflect::get(value, &JsValue::from_str("name"))
            .ok()
            .and_then(|name| name.as_string())
    }

    /// Builds the JavaScript request; never mentions the URL on failure.
    fn build(request: &http::Request<Bytes>, timeout: u32) -> Result<Request, TransportError> {
        let headers = Headers::new()
            .map_err(|_| error(TransportErrorKind::Other, "fetch has no Headers class"))?;
        for (name, value) in request.headers() {
            let value = value.to_str().map_err(|_| {
                error(
                    TransportErrorKind::Other,
                    "a request header is not visible ASCII",
                )
            })?;
            headers.append(name.as_str(), value).map_err(|_| {
                error(
                    TransportErrorKind::Other,
                    "the JavaScript runtime refused a request header",
                )
            })?;
        }
        let init = RequestInit::new();
        init.set_method(request.method().as_str());
        init.set_headers(&headers);
        init.set_redirect(RequestRedirect::Manual);
        init.set_signal(Some(&AbortSignal::timeout_with_u32(timeout)));
        if !request.body().is_empty() {
            init.set_body(&Uint8Array::from(request.body().as_ref()));
        }
        Request::new_with_str_and_init(&request.uri().to_string(), &init)
            .map_err(|_| error(TransportErrorKind::Other, "the request could not be built"))
    }

    /// Copies status and headers; refuses the opaque answer to a redirect.
    fn head(response: &Response) -> Result<http::response::Builder, TransportError> {
        let status = http::StatusCode::from_u16(response.status()).map_err(|_| {
            error(
                TransportErrorKind::Other,
                "the response was a redirect, which is not followed",
            )
        })?;
        let mut builder = http::Response::builder().status(status);
        let entries = js_sys::try_iter(&response.headers()).ok().flatten();
        for entry in entries.into_iter().flatten() {
            let Ok(entry) = entry else { continue };
            let pair = Array::from(&entry);
            let (Some(name), Some(value)) = (pair.get(0).as_string(), pair.get(1).as_string())
            else {
                continue;
            };
            if keeps_header(&name) {
                builder = builder.header(name, value);
            }
        }
        Ok(builder)
    }

    impl Transport for FetchTransport {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            let limit = ResponseLimit::of(&request, self.body_limit);
            let timeout = request
                .extensions()
                .get::<RequestTimeout>()
                .map_or(self.timeout, |timeout| timeout.over(self.timeout));
            let timeout = timeout_millis(timeout);
            Box::pin(async move {
                let request = build(&request, timeout)?;
                let response = JsFuture::from(global_fetch(&request))
                    .await
                    .map_err(|rejection| {
                        let kind = classify_rejection(error_name(&rejection).as_deref());
                        error(kind, "fetch failed")
                    })?
                    .dyn_into::<Response>()
                    .map_err(|_| error(TransportErrorKind::Other, "fetch returned no Response"))?;
                let declared = response.headers().get("content-length").ok().flatten();
                if declared_too_large(declared.as_deref(), limit) {
                    return Err(TransportError::new(TransportErrorKind::BodyTooLarge, None));
                }
                let builder = head(&response)?;
                let buffer = response
                    .array_buffer()
                    .map_err(|_| error(TransportErrorKind::Other, "the body could not be read"))?;
                let buffer = JsFuture::from(buffer).await.map_err(|rejection| {
                    let kind = classify_rejection(error_name(&rejection).as_deref());
                    error(kind, "reading the body failed")
                })?;
                let body = Uint8Array::new(&buffer);
                if body.length() as usize > limit {
                    return Err(TransportError::new(TransportErrorKind::BodyTooLarge, None));
                }
                builder.body(Bytes::from(body.to_vec())).map_err(|error| {
                    TransportError::new(TransportErrorKind::Other, Some(Box::new(error)))
                })
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoded_body_drops_its_encoding_and_length() {
        assert!(!keeps_header("content-encoding"));
        assert!(!keeps_header("content-length"));
        assert!(keeps_header("x-ratelimit-remaining"));
        assert!(keeps_header("content-type"));
    }

    #[test]
    fn only_aborts_count_as_timeouts() {
        assert_eq!(
            classify_rejection(Some("TimeoutError")),
            TransportErrorKind::Timeout
        );
        assert_eq!(
            classify_rejection(Some("AbortError")),
            TransportErrorKind::Timeout
        );
        // A network failure may come after the request was sent.
        assert_eq!(
            classify_rejection(Some("TypeError")),
            TransportErrorKind::Other
        );
        assert_eq!(classify_rejection(None), TransportErrorKind::Other);
    }

    #[test]
    fn a_declared_length_over_the_limit_is_refused_early() {
        assert!(declared_too_large(Some("1025"), 1024));
        assert!(!declared_too_large(Some("1024"), 1024));
        assert!(!declared_too_large(Some(" 12 "), 1024));
        assert!(!declared_too_large(Some("lots"), 1024));
        assert!(!declared_too_large(None, 1024));
    }

    #[test]
    fn timeouts_fit_the_abort_signal() {
        assert_eq!(timeout_millis(Duration::from_secs(15)), 15_000);
        assert_eq!(timeout_millis(Duration::ZERO), 1);
        assert_eq!(timeout_millis(Duration::MAX), u32::MAX);
    }
}
