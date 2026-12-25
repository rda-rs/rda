//! Discord's REST rate limits shared by every isolate of a Worker through
//! a Durable Object.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_http::ratelimit::{DEFAULT_GLOBAL_PER_SECOND, RateLimitHeaders, classify_429};
use rda_http::route::{Method, Route, RouteKind};
use rda_http::transport::{FetchTransport, Transport, TransportConfig, TransportError};
use worker::js_sys;
use worker::wasm_bindgen::JsValue;

use crate::durable::buckets::{
    Call, Grant, Report, SharedBuckets, api_path, decode_grant, encode_grant,
};
use crate::sync::SystemClock;

/// The Durable Object binding the adapter looks for: when the Worker has
/// a binding of this name, every REST client the adapter builds
/// ([`handle`](super::handle), [`scheduled`](super::scheduled),
/// [`JobQueue`](super::JobQueue)) shares its rate limits through it.
pub const RATE_LIMITS_BINDING: &str = "RDA_RATE_LIMITS";

/// The name of the one rate limit object of a namespace.
const OBJECT_NAME: &str = "rda-rate-limits";

/// The URL of requests to the rate limit object; only its path matters.
const LIMITS_URL: &str = "https://rda-rate-limits.internal/limits";

/// The longest a request waits for the shared limits before it is sent
/// anyway (Discord's own 429 handling then takes over).
const MAX_WAIT: Duration = Duration::from_secs(15);

/// The rate limit Durable Object: holds Discord's per-route buckets and
/// the global limit of the bot for every isolate of the Worker, so that
/// isolates together stay within them. See
/// [shared rate limits](super#shared-rate-limits).
///
/// Declare the class in your crate and forward `fetch`:
///
/// ```ignore
/// use worker::wasm_bindgen; // `#[durable_object]` names it
/// use worker::{DurableObject, Env, Request, Response, durable_object};
///
/// #[durable_object]
/// pub struct BotRateLimits(rda::workers::SharedRateLimits);
///
/// impl DurableObject for BotRateLimits {
///     fn new(state: worker::State, env: Env) -> Self {
///         rda::workers::init_logs(&env);
///         Self(rda::workers::SharedRateLimits::new(state, env))
///     }
///
///     async fn fetch(&self, request: Request) -> worker::Result<Response> {
///         self.0.fetch(request).await
///     }
/// }
/// ```
///
/// and bind it as [`RATE_LIMITS_BINDING`]. The rules are those of a single
/// RDA client: the route map learns each route's bucket from Discord's
/// headers (one request at a time on a route whose bucket is unknown), each
/// bucket is kept per hash and major parameter with the lowest remaining
/// count and latest reset of its window, a 429 closes its bucket or the
/// global limit until `Retry-After`, and the global limit is a one-second
/// window of [`DEFAULT_GLOBAL_PER_SECOND`] requests (see
/// [`global_limit`](Self::global_limit)). Interaction, webhook-token and
/// OAuth2 requests never reach the object.
///
/// The state is kept in the object's memory only: when the runtime evicts
/// an idle object, the next one learns the buckets again from the
/// responses, as a newly started client does.
pub struct SharedRateLimits {
    buckets: RefCell<SharedBuckets>,
    clock: SystemClock,
}

impl std::fmt::Debug for SharedRateLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRateLimits").finish_non_exhaustive()
    }
}

impl SharedRateLimits {
    /// The rate limits of the object with `state`, allowing
    /// [`DEFAULT_GLOBAL_PER_SECOND`] requests per second.
    pub fn new(state: worker::State, env: worker::Env) -> Self {
        let _ = (state, env);
        Self {
            buckets: RefCell::new(SharedBuckets::new(DEFAULT_GLOBAL_PER_SECOND)),
            clock: SystemClock::new(),
        }
    }

    /// Allows `per_second` requests per second across all isolates
    /// instead of [`DEFAULT_GLOBAL_PER_SECOND`], for a bot Discord gave a
    /// higher global limit.
    #[must_use]
    pub fn global_limit(self, per_second: u32) -> Self {
        Self {
            buckets: RefCell::new(SharedBuckets::new(per_second)),
            clock: self.clock,
        }
    }

    /// Answers an isolate's call: forward the object's `fetch` here.
    ///
    /// # Errors
    ///
    /// A [`worker::Error`] when the request body cannot be read or the
    /// response cannot be built. A message that cannot be read is answered
    /// `400`.
    pub async fn fetch(&self, mut request: worker::Request) -> worker::Result<worker::Response> {
        let body = request.bytes().await?;
        let Some(call) = Call::decode(&body) else {
            return worker::Response::error(
                "a rate limit message cannot be read; deploy the Worker and the Durable Object \
                 from the same build",
                400,
            );
        };
        let now = self.clock.wall().as_unix_millis();
        // No await while the state is borrowed.
        let grant = self.buckets.borrow_mut().answer(call, now);
        worker::Response::from_bytes(encode_grant(grant))
    }
}

/// A transport that asks the rate limit object before it sends an
/// ordinary bot request and reports the response afterwards, so all
/// isolates share Discord's buckets and global limit. Other requests
/// (interactions, webhook tokens, OAuth2) are sent directly. See
/// [shared rate limits](super#shared-rate-limits).
///
/// Give it to [`HttpBuilder::transport`](rda_http::client::HttpBuilder::transport)
/// when you build a REST client yourself; the adapter's own clients use
/// it whenever the Worker binds [`RATE_LIMITS_BINDING`].
///
/// When the object cannot be reached, requests are sent without it (and a
/// warning logged): the in-process limiter of the client still applies.
/// A request waits for the shared limits at most 15 seconds, then is
/// sent anyway.
///
/// # Errors
///
/// A [`worker::Error`] when the Worker has no Durable Object binding named
/// `binding`.
pub fn shared_rate_limits(env: &worker::Env, binding: &str) -> worker::Result<Arc<dyn Transport>> {
    let stub = env.durable_object(binding)?.get_by_name(OBJECT_NAME)?;
    let transport: Arc<dyn Transport> = Arc::new(Shared(Arc::new(Inner {
        inner: FetchTransport::new(&TransportConfig::default()),
        stub,
        clock: SystemClock::new(),
    })));
    Ok(transport)
}

struct Shared(Arc<Inner>);

struct Inner {
    inner: FetchTransport,
    stub: worker::Stub,
    clock: SystemClock,
}

impl Inner {
    /// Sends `call` to the object.
    async fn ask(&self, call: &Call) -> worker::Result<Option<Grant>> {
        let body = js_sys::Uint8Array::from(call.encode().as_slice());
        let mut init = worker::RequestInit::new();
        init.with_method(worker::Method::Post)
            .with_body(Some(JsValue::from(body)));
        let request = worker::Request::new_with_init(LIMITS_URL, &init)?;
        let mut response = self.stub.fetch_with_request(request).await?;
        let bytes = response.bytes().await?;
        if response.status_code() != 200 {
            return Err(worker::Error::RustError(format!(
                "the rate limit Durable Object answered {}",
                response.status_code()
            )));
        }
        decode_grant(&bytes).ok_or_else(|| {
            worker::Error::RustError("the rate limit Durable Object's answer is malformed".into())
        })
    }

    /// Waits until the object lets the request go; `false` when it was not
    /// asked (unreachable), so there is nothing to report.
    async fn admit(&self, call: &Call) -> bool {
        let mut waited = Duration::ZERO;
        loop {
            match self.ask(call).await {
                Ok(Some(Grant::Go)) => return true,
                Ok(Some(Grant::Wait(wait))) if waited + wait <= MAX_WAIT => {
                    self.clock.sleep(wait).await;
                    waited += wait;
                }
                Ok(Some(Grant::Wait(_))) => {
                    tracing::warn!(
                        ?waited,
                        "a request waited too long for the shared rate limits; sending it"
                    );
                    return false;
                }
                Ok(None) => return false,
                Err(error) => {
                    tracing::warn!(%error, "the rate limit Durable Object cannot be reached; sending without it");
                    return false;
                }
            }
        }
    }
}

impl Transport for Shared {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            let route = method(request.method())
                .zip(api_path(request.uri().path()))
                .and_then(|(method, path)| Route::recognize(method, path))
                .filter(|route| route.kind() == RouteKind::Standard);
            let Some(route) = route else {
                return inner.inner.send(request).await;
            };
            let key = route.key();
            let admitted = inner.admit(&Call::acquire(key)).await;
            // Dropped before its report (a cancelled handler, the end of
            // `waitUntil`), the request is still reported, so the object
            // does not hold a route it is learning for other isolates.
            let mut abandoned = admitted.then(|| Abandoned {
                inner: Arc::clone(&inner),
                key,
                armed: true,
            });
            let result = inner.inner.send(request).await;
            if let Some(guard) = abandoned.as_mut() {
                let report = match &result {
                    Ok(response) => {
                        let header = |name: &str| {
                            response
                                .headers()
                                .get(name)
                                .and_then(|value| value.to_str().ok())
                        };
                        let too_many = (response.status() == http::StatusCode::TOO_MANY_REQUESTS)
                            .then(|| classify_429(header, response.body()));
                        Report::new(RateLimitHeaders::parse(header).as_ref(), too_many)
                    }
                    Err(_) => Report::default(),
                };
                if let Err(error) = inner.ask(&Call::complete(key, report)).await {
                    tracing::warn!(%error, "could not report a response to the rate limit Durable Object");
                }
                // Reported (or tried): dropped during the report, the
                // guard still sends an empty one.
                guard.disarm();
            }
            result
        })
    }
}

/// Sends an empty report for a granted request that was dropped before
/// its response; [`disarm`](Self::disarm)ed once the caller reports it.
struct Abandoned {
    inner: Arc<Inner>,
    key: rda_http::route::RouteKey,
    armed: bool,
}

impl Abandoned {
    /// The response came: the caller reports it.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Abandoned {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (inner, key) = (Arc::clone(&self.inner), self.key);
        worker::wasm_bindgen_futures::spawn_local(async move {
            if let Err(error) = inner.ask(&Call::complete(key, Report::default())).await {
                tracing::debug!(%error, "could not report a dropped request to the rate limit Durable Object");
            }
        });
    }
}

/// The route method of an HTTP method.
fn method(method: &http::Method) -> Option<Method> {
    Some(match *method {
        http::Method::GET => Method::Get,
        http::Method::POST => Method::Post,
        http::Method::PUT => Method::Put,
        http::Method::PATCH => Method::Patch,
        http::Method::DELETE => Method::Delete,
        _ => return None,
    })
}

/// The REST client builder of the adapter, with the shared rate limits when
/// the Worker binds [`RATE_LIMITS_BINDING`].
pub(super) fn with_shared_limits(
    builder: rda_http::client::HttpBuilder,
    env: &worker::Env,
) -> rda_http::client::HttpBuilder {
    match shared_rate_limits(env, RATE_LIMITS_BINDING) {
        Ok(transport) => builder.transport(transport),
        Err(_) => builder,
    }
}
