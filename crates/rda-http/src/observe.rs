//! The REST metrics an [`Http`](crate::client::Http) client records, when
//! it has a [`MetricsSink`].

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};

use crate::circuit::{CircuitClass, CircuitState};
use crate::client::Priority;
use crate::ratelimit::TooManyKind;
use crate::route::Route;
use crate::transport::TransportError;

/// The sink of one client, set at most once.
#[derive(Default)]
pub(crate) struct RestMetrics(OnceLock<Arc<dyn MetricsSink>>);

impl RestMetrics {
    pub(crate) fn new(sink: Option<Arc<dyn MetricsSink>>) -> Self {
        let cell = OnceLock::new();
        if let Some(sink) = sink {
            let _ = cell.set(sink);
        }
        Self(cell)
    }

    /// Sets the sink if none is set yet; whether it was set.
    pub(crate) fn attach(&self, sink: Arc<dyn MetricsSink>) -> bool {
        self.0.set(sink).is_ok()
    }

    pub(crate) fn sink(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.0.get()
    }

    /// A response from Discord (or the proxy): its status, and how long
    /// the exchange took.
    pub(crate) fn response(&self, route: &Route, status: u16, took: Duration) {
        let Some(sink) = self.sink() else { return };
        // The template, never the path: paths hold IDs and tokens.
        let template = route.template();
        // Status codes are few (HTTP defines under a hundred), so the
        // label stays bounded.
        let status = status.to_string();
        sink.increment(
            metrics::REST_REQUESTS_TOTAL,
            &[template, route.method().as_str(), &status],
        );
        sink.observe_duration(metrics::REST_REQUEST_DURATION_SECONDS, &[template], took);
    }

    /// A 429 of `kind`.
    pub(crate) fn too_many(&self, kind: TooManyKind) {
        let Some(sink) = self.sink() else { return };
        sink.increment(metrics::REST_429_TOTAL, &[kind.scope()]);
        if kind == TooManyKind::Cloudflare {
            sink.increment(metrics::CLOUDFLARE_BAN_TOTAL, &[]);
        }
    }

    /// A use of the deprecated `item` (an operation ID or `Schema.field`;
    /// the list is fixed at build time, so the label stays bounded).
    pub(crate) fn deprecated(&self, item: &str) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::DEPRECATED_USAGE_TOTAL, &[item]);
        }
    }

    /// A request a dry run refused.
    pub(crate) fn dry_run_blocked(&self, route: &Route) {
        if let Some(sink) = self.sink() {
            sink.increment(
                metrics::REST_DRY_RUN_BLOCKED_TOTAL,
                &[route.method().as_str()],
            );
        }
    }

    /// A `GET` that joined an identical one in flight instead of going out.
    pub(crate) fn coalesced(&self, route: &Route) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_COALESCED_TOTAL, &[route.template()]);
        }
    }

    /// A page of the list at `route` (a route template) was fetched.
    pub(crate) fn page(&self, route: &'static str) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_PAGINATION_PAGES_TOTAL, &[route]);
        }
    }

    /// A request about to be sent again.
    pub(crate) fn retry(&self) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_RETRIES_TOTAL, &[]);
        }
    }

    /// An exchange that timed out.
    pub(crate) fn timeout(&self) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_TIMEOUTS_TOTAL, &[]);
        }
    }

    /// An exchange failed with `error`: counts a failed DNS lookup or TLS
    /// handshake, if one is behind it.
    pub(crate) fn exchange_failed(&self, error: &TransportError) {
        let Some(sink) = self.sink() else { return };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if error.is_dns_failure() {
                sink.increment(metrics::DNS_FAILURES_TOTAL, &[]);
            }
            if let Some(kind) = rda_rt::tls::failure_kind(error) {
                sink.increment(metrics::TLS_FAILURES_TOTAL, &[kind]);
            }
        }
        // The JavaScript runtime's `fetch` does not say why it failed.
        #[cfg(target_arch = "wasm32")]
        let _ = (sink, error);
    }

    /// A 401 on `route` although the bot token works.
    pub(crate) fn auth_mismatch(&self, route: &Route) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_AUTH_MISMATCH_TOTAL, &[route.template()]);
        }
    }

    /// The circuit breaker of `class` changed to `state`.
    pub(crate) fn circuit(&self, class: CircuitClass, state: CircuitState) {
        if let Some(sink) = self.sink() {
            sink.set(
                metrics::REST_CIRCUIT_STATE,
                &[class.as_str()],
                state.gauge(),
            );
        }
    }

    /// How many requests now wait for the breakers in gateway-only mode.
    pub(crate) fn gateway_only_queued(&self, waiting: usize) {
        if let Some(sink) = self.sink() {
            sink.set(metrics::REST_GATEWAY_ONLY_QUEUED, &[], waiting as f64);
        }
    }

    /// A request that waited in gateway-only mode was given up: `reason`
    /// is `expired` or `queue_full`.
    pub(crate) fn gateway_only_dropped(&self, reason: &'static str) {
        if let Some(sink) = self.sink() {
            sink.increment(metrics::REST_GATEWAY_ONLY_DROPPED_TOTAL, &[reason]);
        }
    }

    /// How long a request of `priority` waited for the rate limiter.
    pub(crate) fn waited(&self, priority: Priority, waited: Duration) {
        if let Some(sink) = self.sink() {
            sink.observe_duration(
                metrics::REST_RATELIMIT_WAIT_SECONDS,
                &[priority.as_str()],
                waited,
            );
        }
    }
}
