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
///
/// A request may carry a [`RequestTimeout`] in its extensions when it needs
/// another time limit than the transport's own, such as an upload. Honour
/// it with [`RequestTimeout::over`]; a transport that ignores it works, but
/// gives every request the same time. In the same way a request may carry a
/// [`ResponseLimit`], when its response may be larger or must be smaller than
/// the transport's own limit, such as a file that is downloaded.
pub trait Transport: MaybeSend + MaybeSync + 'static {
    /// Sends `request` and reads the whole response body.
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>>;
}

/// How long a request with a large body may take by default: files at the
/// upload limit still arrive over a connection of about 1 Mbit/s.
pub const DEFAULT_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// From this size on, a body counts as an upload whatever its type: images
/// also travel inside JSON (avatars, emojis, role icons).
const UPLOAD_SIZE: usize = 256 * 1024;

/// How long one request may take when that differs from the transport's own
/// limit ([`TransportConfig::timeout`]). The client puts it into the
/// extensions of the [`http::Request`] it hands to a [`Transport`].
///
/// ```
/// use std::time::Duration;
///
/// use rda_http::transport::RequestTimeout;
///
/// let own = Duration::from_secs(15);
/// let minute = Duration::from_secs(60);
/// assert_eq!(RequestTimeout::exactly(minute).over(own), minute);
/// assert_eq!(RequestTimeout::at_least(minute).over(own), minute);
/// // A transport that already allows more keeps its limit.
/// assert_eq!(RequestTimeout::at_least(minute).over(2 * minute), 2 * minute);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestTimeout {
    exact: Option<Duration>,
    at_least: Duration,
    waiting: Duration,
}

impl RequestTimeout {
    /// Exactly `timeout`, longer or shorter than the transport's limit.
    #[must_use]
    pub fn exactly(timeout: Duration) -> Self {
        Self {
            exact: Some(timeout),
            ..Self::default()
        }
    }

    /// The transport's limit, or `timeout` if that is longer.
    #[must_use]
    pub fn at_least(timeout: Duration) -> Self {
        Self {
            at_least: timeout,
            ..Self::default()
        }
    }

    /// The limit for a request with a body of `length` bytes and the
    /// `Content-Type` `content_type`: at least [`DEFAULT_UPLOAD_TIMEOUT`]
    /// for an upload (a `multipart/form-data` body, or any of 256 KiB and
    /// more), otherwise the transport's own.
    #[must_use]
    pub fn for_body(content_type: &str, length: usize) -> Self {
        if is_upload(content_type, length) {
            Self::at_least(DEFAULT_UPLOAD_TIMEOUT)
        } else {
            Self::default()
        }
    }

    /// Allows `wait` on top, for a server that holds the request before it
    /// works on it (a REST proxy whose rate limiter lets it wait).
    #[must_use]
    pub fn plus_wait(mut self, wait: Duration) -> Self {
        self.waiting = self.waiting.saturating_add(wait);
        self
    }

    /// How long the request may take, on a transport whose own limit is
    /// `default`.
    #[must_use]
    pub fn over(self, default: Duration) -> Duration {
        self.exact
            .unwrap_or_else(|| default.max(self.at_least))
            .saturating_add(self.waiting)
    }
}

/// Whether a body is large enough to need the time of an upload.
pub(crate) fn is_upload(content_type: &str, length: usize) -> bool {
    content_type.starts_with("multipart/") || length >= UPLOAD_SIZE
}

/// How large the response body of one request may be when that differs from
/// the transport's own limit ([`TransportConfig::body_limit`]).
/// [`Http::download`](crate::client::Http::download) puts it into the
/// extensions of the [`http::Request`] it hands to a [`Transport`].
///
/// ```
/// use rda_http::transport::ResponseLimit;
///
/// let mut request = http::Request::new(bytes::Bytes::new());
/// assert_eq!(ResponseLimit::of(&request, 1000), 1000);
/// request.extensions_mut().insert(ResponseLimit::new(5000));
/// assert_eq!(ResponseLimit::of(&request, 1000), 5000);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResponseLimit(u64);

impl ResponseLimit {
    /// At most `bytes` bytes.
    #[must_use]
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    /// The number of bytes allowed.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// The limit that holds for the response to `request`, on a transport
    /// whose own limit is `default`.
    #[must_use]
    pub fn of<B>(request: &http::Request<B>, default: usize) -> usize {
        request.extensions().get::<Self>().map_or(default, |limit| {
            usize::try_from(limit.0).unwrap_or(usize::MAX)
        })
    }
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

    /// Whether a host name could not be looked up (known for the built-in
    /// native transport only).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_dns_failure(&self) -> bool {
        let mut next = std::error::Error::source(self);
        while let Some(error) = next {
            if error.is::<native::LookupFailed>() {
                return true;
            }
            next = error.source();
        }
        false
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
    /// How long a whole request may take, body included. Default 15 s. A
    /// request with a [`RequestTimeout`] of its own, such as an upload,
    /// may take longer.
    pub timeout: Duration,
    /// How long an unused pooled connection is kept. Default 90 s.
    pub pool_idle_timeout: Duration,
    /// The largest response body accepted. Default 16 MiB. A request with a
    /// [`ResponseLimit`] of its own, such as the download of a file, may
    /// get more or less.
    pub body_limit: usize,
    /// The outbound proxy for `https://` addresses. Default: the one
    /// of the environment (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    /// `http://` addresses are always reached directly, since a proxy
    /// would read their requests. Not on `wasm32`.
    #[cfg(not(target_arch = "wasm32"))]
    pub network_proxy: NetworkProxy,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(15),
            pool_idle_timeout: Duration::from_secs(90),
            body_limit: DEFAULT_BODY_LIMIT,
            #[cfg(not(target_arch = "wasm32"))]
            network_proxy: NetworkProxy::from_env(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::ReqwestTransport;
#[cfg(not(target_arch = "wasm32"))]
pub use rda_rt::proxy::{InvalidNetworkProxy, NetworkProxy, ProxyKind, ProxyServer};

#[cfg(any(all(feature = "fetch", target_arch = "wasm32"), test))]
mod fetch;
#[cfg(all(feature = "fetch", target_arch = "wasm32"))]
pub use fetch::FetchTransport;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::fmt;
    use std::time::Duration;

    use bytes::{Bytes, BytesMut};
    use rda_base::rt::BoxFuture;
    use reqwest::dns::{Addrs, Name, Resolve, Resolving};

    use rda_rt::proxy::NetworkProxy;

    use super::{
        RequestTimeout, ResponseLimit, Transport, TransportConfig, TransportError,
        TransportErrorKind,
    };

    /// The operating system's name lookup, as reqwest does by default, with
    /// failures that can be told from other connection errors.
    struct SystemResolver;

    impl Resolve for SystemResolver {
        fn resolve(&self, name: Name) -> Resolving {
            Box::pin(async move {
                let found = tokio::net::lookup_host((name.as_str(), 0))
                    .await
                    .map_err(LookupFailed)?;
                let found: Vec<_> = found.collect();
                Ok(Box::new(found.into_iter()) as Addrs)
            })
        }
    }

    /// A host name could not be looked up.
    #[derive(Debug)]
    pub(super) struct LookupFailed(std::io::Error);

    impl fmt::Display for LookupFailed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the host name could not be looked up")
        }
    }

    impl std::error::Error for LookupFailed {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    /// The default transport: HTTP/2 over TLS (rustls with the operating
    /// system's certificate verifier and the crypto provider of the
    /// feature `tls-aws-lc` or `tls-ring`), with connection pooling.
    ///
    /// Redirects are not followed and bodies are not decompressed.
    /// Certificate verification cannot be turned off. Needs a tokio runtime.
    ///
    /// Behind an outbound proxy ([`TransportConfig::network_proxy`]),
    /// requests to `https://` addresses go through a tunnel the proxy
    /// cannot read.
    #[derive(Clone, Debug)]
    pub struct ReqwestTransport {
        client: reqwest::Client,
        body_limit: usize,
        timeout: Duration,
        network_proxy: NetworkProxy,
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
            // reqwest's own reading of the environment would also send
            // plain `http://` requests, token included, to a proxy.
            let mut builder = reqwest::Client::builder().no_proxy();
            if let Some(proxy) = tunnels(&config.network_proxy)? {
                builder = builder.proxy(proxy);
            }
            let client = builder
                .tls_backend_preconfigured(tls)
                .dns_resolver(SystemResolver)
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
                timeout: config.timeout,
                network_proxy: config.network_proxy.clone(),
            })
        }
    }

    /// `proxy` for reqwest: which requests it tunnels, and how it
    /// authenticates to the proxy.
    fn tunnels(proxy: &NetworkProxy) -> Result<Option<reqwest::Proxy>, TransportError> {
        let Some(server) = proxy.server() else {
            return Ok(None);
        };
        let invalid = |error: Box<dyn std::error::Error + Send + Sync>| {
            TransportError::new(TransportErrorKind::Other, Some(error))
        };
        // SOCKS has no headers: reqwest takes the login from the URL.
        let address: reqwest::Url = server
            .client_url()
            .parse()
            .map_err(|_| invalid("the address of the network proxy is not a valid URL".into()))?;
        let authorization = match server.authorization() {
            Some(value) => {
                let mut value =
                    http::HeaderValue::from_str(value).map_err(|error| invalid(error.into()))?;
                value.set_sensitive(true);
                Some(value)
            }
            None => None,
        };
        let proxy = proxy.clone();
        let tunnels = reqwest::Proxy::custom(move |url| {
            let port = url.port_or_known_default()?;
            let used = url.scheme() == "https"
                && matches!(proxy.server_for(url.host_str()?, port), Ok(Some(_)));
            used.then(|| address.clone())
        });
        Ok(Some(match authorization {
            Some(value) => tunnels.custom_http_auth(value),
            None => tunnels,
        }))
    }

    /// Like [`strip`], and names the proxy when a tunnel through one could
    /// not be made: "check the network" does not lead anyone to it.
    fn explain(error: reqwest::Error, proxy: Option<String>) -> TransportError {
        let (true, Some(proxy)) = (error.is_connect(), proxy) else {
            return strip(error);
        };
        let error = error.without_url();
        let mut cause: &dyn std::error::Error = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        TransportError::new(
            TransportErrorKind::Connect,
            Some(
                format!(
                    "no connection through the network proxy {proxy}: {cause}; check the \
                     proxy's address, user name and password (HTTPS_PROXY or the \
                     `network_proxy` setting)"
                )
                .into(),
            ),
        )
    }

    /// Classifies a reqwest error and drops its URL, which may hold a token.
    fn strip(error: reqwest::Error) -> TransportError {
        // A connection that took too long is both, and what counts is that
        // the request was never sent.
        let kind = if error.is_connect() {
            TransportErrorKind::Connect
        } else if error.is_timeout() {
            TransportErrorKind::Timeout
        } else {
            TransportErrorKind::Other
        };
        let error = error.without_url();
        TransportError::new(kind, Some(Box::new(error)))
    }

    impl Transport for ReqwestTransport {
        fn send(
            &self,
            request: http::Request<Bytes>,
        ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
            let client = self.client.clone();
            let limit = ResponseLimit::of(&request, self.body_limit);
            let timeout = request
                .extensions()
                .get::<RequestTimeout>()
                .map(|timeout| timeout.over(self.timeout));
            let proxy = match request.uri() {
                uri if uri.scheme_str() == Some("https") => self
                    .network_proxy
                    .server_for(
                        uri.host().unwrap_or_default(),
                        uri.port_u16().unwrap_or(443),
                    )
                    .map(|server| server.map(ToString::to_string)),
                _ => Ok(None),
            };
            Box::pin(async move {
                let proxy = proxy.map_err(|error| {
                    TransportError::new(TransportErrorKind::Connect, Some(Box::new(error)))
                })?;
                let mut request = reqwest::Request::try_from(request).map_err(strip)?;
                if let Some(timeout) = timeout {
                    *request.timeout_mut() = Some(timeout);
                }
                let mut response = client
                    .execute(request)
                    .await
                    .map_err(|error| explain(error, proxy))?;
                let mut builder = http::Response::builder().status(response.status());
                if let Some(headers) = builder.headers_mut() {
                    *headers = std::mem::take(response.headers_mut());
                }
                let mut body = BytesMut::new();
                while let Some(chunk) = response.chunk().await.map_err(strip)? {
                    if chunk.len() > limit - body.len() {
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
