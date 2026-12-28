//! Sending requests through a REST proxy.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{HeaderValue, RETRY_AFTER};

use crate::error::HttpError;
#[cfg(not(target_arch = "wasm32"))]
use crate::proxy::RestProxy;
use crate::proxy::{INVALID_REQUESTS_HEADER, PROXY_HEADER, ProxyRefusal};
use crate::route::Route;
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::TransportError;
use crate::transport::{Transport, TransportErrorKind};

/// The REST proxy a client sends through.
pub(super) struct ProxyTarget {
    pub(super) url: String,
    /// `Proxy-Authorization`, marked sensitive.
    pub(super) authorization: Option<HeaderValue>,
    /// The transport for requests to the proxy when it has TLS settings of
    /// its own; otherwise they share the client's transport.
    pub(super) transport: Option<Arc<dyn Transport>>,
}

/// The transport of a REST proxy with TLS settings, if it has them.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn proxy_transport(
    proxy: &RestProxy,
) -> Result<Option<Arc<dyn Transport>>, TransportError> {
    let Some(tls) = proxy.proxy_tls() else {
        return Ok(None);
    };
    if !proxy.url().starts_with("https://") {
        return Err(TransportError::new(
            TransportErrorKind::Other,
            Some(
                "the REST proxy has TLS settings but its URL is not https://; use an https:// \
                 URL or drop the TLS settings"
                    .into(),
            ),
        ));
    }
    let transport = crate::transport::ReqwestTransport::with_proxy_tls(
        &crate::transport::TransportConfig::default(),
        tls,
    )?;
    Ok(Some(Arc::new(transport)))
}

/// What a proxy's own answer means for the request.
pub(super) enum ProxyOutcome {
    /// Fail with this error.
    Fail(HttpError),
    /// The proxy could not exchange the request with Discord: handle it
    /// like a transport failure of this kind.
    Upstream(TransportErrorKind),
}

/// Reads an answer the REST proxy made itself (marked with
/// [`PROXY_HEADER`]); `None` for a response forwarded from Discord.
pub(super) fn proxy_outcome(
    route: &Route,
    response: &http::Response<Bytes>,
) -> Option<ProxyOutcome> {
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let refusal = header(PROXY_HEADER)?;
    let status = response.status().as_u16();
    let route = route.to_string();
    Some(match ProxyRefusal::parse(refusal) {
        Some(ProxyRefusal::RateLimited) => ProxyOutcome::Fail(HttpError::__rate_limited(
            route,
            header(RETRY_AFTER.as_str())
                .and_then(crate::ratelimit::seconds)
                .unwrap_or(Duration::from_secs(1)),
        )),
        Some(ProxyRefusal::Brake) => ProxyOutcome::Fail(HttpError::InvalidRequestBrake {
            route,
            count: header(INVALID_REQUESTS_HEADER)
                .and_then(|count| count.trim().parse().ok())
                .unwrap_or(0),
        }),
        Some(ProxyRefusal::Upstream) if status == 502 => {
            ProxyOutcome::Upstream(TransportErrorKind::Connect)
        }
        Some(ProxyRefusal::Upstream) => ProxyOutcome::Upstream(TransportErrorKind::Timeout),
        Some(refusal) => ProxyOutcome::Fail(HttpError::Proxy {
            route,
            refusal,
            status,
        }),
        // A newer proxy's refusal this client does not know.
        None => ProxyOutcome::Fail(HttpError::Proxy {
            route,
            refusal: ProxyRefusal::Unavailable,
            status,
        }),
    })
}

/// What a request through a REST proxy may take beyond its wait there and
/// its timeout, so that the proxy's answer about a timeout arrives instead
/// of a second one here.
pub(super) const PROXY_GRACE: Duration = Duration::from_secs(5);
