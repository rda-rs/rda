//! [`Transport`]: the layer that sends one HTTP request and returns its
//! response.
//!
//! The client builds the request (URL, headers, body) and the rate limiter
//! decides when it goes; a transport only moves bytes. Swapping it is how tests
//! talk to a mock Discord, and how a recording or dry-run layer is added.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};

/// The largest response body a transport accepts by default (16 MiB).
pub const DEFAULT_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// Sends HTTP requests.
///
/// Implementations must not follow redirects (a redirect would carry the
/// `Authorization` header elsewhere), must not decompress bodies on their own,
/// and must never put the request URL into an error, because it can contain a
/// token.
pub trait Transport: MaybeSend + MaybeSync + 'static {
    /// Sends `request` and reads the whole response body.
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>>;
}

/// What went wrong in a [`Transport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransportErrorKind {
    /// No connection could be made; the request was not sent.
    Connect,
    /// The request timed out; Discord may or may not have applied it.
    Timeout,
    /// The response body was larger than the limit.
    BodyTooLarge,
    /// Any other failure while sending or reading; the request may have been
    /// applied.
    Other,
}

/// A failure to exchange a request and response.
///
/// Its message never contains the request URL.
///
/// Cloning is cheap: the underlying error is shared, not copied. This lets
/// the client hand the same failure to every caller of a coalesced `GET`.
#[derive(Clone, Debug)]
pub struct TransportError {
    kind: TransportErrorKind,
    // Shared rather than boxed so the error can be cloned without requiring
    // the source to be `Clone`.
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl TransportError {
    /// An error of `kind`, caused by `source` if given.
    pub fn new(
        kind: TransportErrorKind,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            kind,
            source: source.map(Arc::from),
        }
    }

    /// What went wrong.
    pub fn kind(&self) -> TransportErrorKind {
        self.kind
    }

    /// Whether Discord may have received and applied the request, so that
    /// repeating a non-idempotent request could apply it twice.
    pub fn maybe_applied(&self) -> bool {
        self.kind != TransportErrorKind::Connect
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            TransportErrorKind::Connect => {
                "could not connect to Discord; check the network and the base URL"
            }
            TransportErrorKind::Timeout => "the request to Discord timed out",
            TransportErrorKind::BodyTooLarge => "Discord's response was larger than the body limit",
            TransportErrorKind::Other => "the HTTP exchange with Discord failed",
        })?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

/// Connection settings of the built-in transports (`ReqwestTransport` on
/// native targets, `FetchTransport` on `wasm32`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TransportConfig {
    /// How long establishing a connection (TCP and TLS) may take. Default 5 s.
    pub connect_timeout: Duration,
    /// How long a whole request may take, body included. Default 15 s.
    pub timeout: Duration,
    /// How long an unused pooled connection is kept. Default 90 s.
    pub pool_idle_timeout: Duration,
    /// The largest response body accepted. Default 16 MiB.
    pub body_limit: usize,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(15),
            pool_idle_timeout: Duration::from_secs(90),
            body_limit: DEFAULT_BODY_LIMIT,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::ReqwestTransport;

#[cfg(any(all(feature = "fetch", target_arch = "wasm32"), test))]
mod fetch;
#[cfg(all(feature = "fetch", target_arch = "wasm32"))]
pub use fetch::FetchTransport;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::time::Duration;

    use bytes::{Bytes, BytesMut};
    use rda_base::rt::BoxFuture;

    use super::{Transport, TransportConfig, TransportError, TransportErrorKind};

    /// The default transport: HTTP/2 over TLS (rustls with the operating
    /// system's certificate verifier and the crypto provider of the
    /// feature `tls-aws-lc` or `tls-ring`), with connection pooling.
    ///
    /// Redirects are not followed and bodies are not decompressed.
    /// Certificate verification cannot be turned off. Needs a tokio runtime.
    #[derive(Clone, Debug)]
    pub struct ReqwestTransport {
        client: reqwest::Client,
        body_limit: usize,
    }

    impl ReqwestTransport {
        /// A transport with `config`.
        ///
        /// # Errors
        ///
        /// Fails when no TLS backend is compiled in (neither the feature
        /// `tls-aws-lc` nor `tls-ring`) or the TLS backend cannot be
        /// initialized (for example when the platform's certificate store
        /// is unavailable).
        pub fn new(config: &TransportConfig) -> Result<Self, TransportError> {
            Self::with_tls(config, None, None)
        }

        /// A transport with `config` for connections to a proxy: the
        /// proxy's certificate is checked against the private CA of `tls`
        /// (when set) instead of the operating system's store, and its
        /// client certificate (when set) is presented to servers that ask
        /// for one.
        ///
        /// [`HttpBuilder::rest_proxy`](crate::client::HttpBuilder::rest_proxy)
        /// builds one by itself for a [`RestProxy`](crate::proxy::RestProxy)
        /// with [TLS settings](crate::proxy::RestProxy::tls); use this for
        /// other requests to a proxy.
        ///
        /// # Errors
        ///
        /// As [`new`](Self::new), and when the client certificate's key does
        /// not fit the certificate.
        pub fn with_proxy_tls(
            config: &TransportConfig,
            tls: &crate::proxy::ProxyTls,
        ) -> Result<Self, TransportError> {
            let (roots, identity) = tls.parts();
            Self::with_tls(config, roots, identity)
        }

        fn with_tls(
            config: &TransportConfig,
            roots: Option<&rda_rt::tls::TrustRoots>,
            identity: Option<&rda_rt::tls::Identity>,
        ) -> Result<Self, TransportError> {
            // The provider is named here, never taken from rustls's
            // process-wide default, which is ambiguous when both
            // backends are compiled in.
            let tls = rda_rt::tls::client_config_with(&[b"h2", b"http/1.1"], roots, identity)
                .map_err(|error| {
                    TransportError::new(TransportErrorKind::Other, Some(Box::new(error)))
                })?;
            let client = reqwest::Client::builder()
                .tls_backend_preconfigured(tls)
                .connect_timeout(config.connect_timeout)
                .timeout(config.timeout)
                .pool_idle_timeout(config.pool_idle_timeout)
                .redirect(reqwest::redirect::Policy::none())
                .http2_adaptive_window(true)
                .http2_keep_alive_interval(Duration::from_secs(30))
                .build()
                .map_err(strip)?;
            Ok(Self {
                client,
                body_limit: config.body_limit,
            })
        }
    }

    /// Classifies a reqwest error and drops its URL, which may hold a token.
    fn strip(error: reqwest::Error) -> TransportError {
        let timeout = error.is_timeout();
        let connect = error.is_connect();
        let error = error.without_url();
        let kind = match (timeout, connect) {
            (true, _) => TransportErrorKind::Timeout,
            (_, true) => TransportErrorKind::Connect,
            _ => TransportErrorKind::Other,
        };
        TransportError::new(kind, Some(Box::new(error)))
    }

    impl Transport for ReqwestTransport {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            let client = self.client.clone();
            let limit = self.body_limit;
            Box::pin(async move {
                let request = reqwest::Request::try_from(request).map_err(strip)?;
                let mut response = client.execute(request).await.map_err(strip)?;
                let mut builder = http::Response::builder().status(response.status());
                if let Some(headers) = builder.headers_mut() {
                    *headers = std::mem::take(response.headers_mut());
                }
                let mut body = BytesMut::new();
                while let Some(chunk) = response.chunk().await.map_err(strip)? {
                    if body.len() + chunk.len() > limit {
                        return Err(TransportError::new(TransportErrorKind::BodyTooLarge, None));
                    }
                    body.extend_from_slice(&chunk);
                }
                builder.body(body.freeze()).map_err(|error| {
                    TransportError::new(TransportErrorKind::Other, Some(Box::new(error)))
                })
            })
        }
    }
}
