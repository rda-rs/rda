//! The proxy's counters, served in the Prometheus text format on the
//! metrics port and, with `--otlp-endpoint`, exported over OTLP.
//!
//! The values live in a [`Registry`] under the names of rda-base's metric
//! catalog, so `/metrics` and the OTLP export carry the same names,
//! labels and help texts. Labels are low-cardinality by construction:
//! routes are templates (`/channels/{channel_id}/messages`), never raw
//! paths, and there are no IDs, tokens or client addresses.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rda_base::metrics::{self, MetricsSink, Registry};
use rda_http::proxy::ProxyRefusal;
use rda_http::ratelimit::TooManyKind;

/// Counters of one proxy.
#[derive(Debug)]
pub(crate) struct Metrics {
    /// Every series; renders `/metrics` and forwards to the OTLP export.
    registry: Registry,
    /// Whether the shared rate limits are in use (a cluster is configured);
    /// their series exist only then.
    shared: AtomicBool,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Metrics {
    /// Counters that also pass every value to `forward`, if set (the
    /// OTLP export's meter).
    ///
    /// The upstream error counter and the invalid request gauge start at
    /// `0`, so they are served before anything happened.
    pub(crate) fn new(forward: Option<Arc<dyn MetricsSink>>) -> Self {
        let registry = match forward {
            Some(sink) => Registry::new().with_forward(sink),
            None => Registry::new(),
        };
        registry.add(metrics::PROXY_UPSTREAM_ERRORS_TOTAL, &[], 0);
        registry.set(metrics::REST_INVALID_REQUESTS_WINDOW, &[], 0.0);
        Self {
            registry,
            shared: AtomicBool::new(false),
        }
    }

    /// Counts a forwarded request.
    pub(crate) fn request(&self, method: &'static str, route: &'static str, status: u16) {
        let status = status.to_string();
        self.registry
            .increment(metrics::REST_REQUESTS_TOTAL, &[route, method, &status]);
    }

    /// Counts a refusal.
    pub(crate) fn refusal(&self, refusal: ProxyRefusal) {
        self.registry
            .increment(metrics::PROXY_REFUSALS_TOTAL, &[refusal.as_str()]);
    }

    /// Counts a 429 from Discord.
    pub(crate) fn too_many(&self, kind: TooManyKind) {
        self.registry
            .increment(metrics::REST_429_TOTAL, &[kind.scope()]);
    }

    /// Counts a failed exchange with Discord.
    pub(crate) fn upstream_error(&self) {
        self.registry
            .increment(metrics::PROXY_UPSTREAM_ERRORS_TOTAL, &[]);
    }

    /// Sets the invalid request window gauge.
    pub(crate) fn invalid_window(&self, count: u32) {
        self.registry
            .set(metrics::REST_INVALID_REQUESTS_WINDOW, &[], f64::from(count));
    }

    /// Counts a wait for the shared rate limits (a bucket or the global
    /// limit was used up across the cluster).
    pub(crate) fn shared_wait(&self) {
        self.share();
        self.registry
            .increment(metrics::PROXY_SHARED_LIMIT_WAITS_TOTAL, &[]);
    }

    /// Counts a failed call to the shared rate limits.
    pub(crate) fn shared_error(&self) {
        self.share();
        self.registry
            .increment(metrics::PROXY_SHARED_LIMIT_ERRORS_TOTAL, &[]);
    }

    /// Records whether the shared rate limits answered.
    pub(crate) fn shared_reachable(&self, reachable: bool) {
        self.share();
        self.registry.set(
            metrics::PROXY_SHARED_LIMITS_UP,
            &[],
            f64::from(u8::from(reachable)),
        );
    }

    /// Starts the counters of the shared rate limits at `0` the first
    /// time they are used.
    fn share(&self) {
        if !self.shared.swap(true, Ordering::Relaxed) {
            self.registry
                .add(metrics::PROXY_SHARED_LIMIT_WAITS_TOTAL, &[], 0);
            self.registry
                .add(metrics::PROXY_SHARED_LIMIT_ERRORS_TOTAL, &[], 0);
        }
    }

    /// The Prometheus text exposition of every counter: metrics in name
    /// order, series in label order.
    pub(crate) fn render(&self) -> String {
        self.registry.render()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_render_with_template_labels() {
        let metrics = Metrics::default();
        metrics.request("GET", "/channels/{channel_id}", 200);
        metrics.request("GET", "/channels/{channel_id}", 200);
        metrics.refusal(ProxyRefusal::Auth);
        metrics.too_many(TooManyKind::Shared);
        metrics.invalid_window(3);
        let text = metrics.render();
        assert!(text.contains(
            "rda_rest_requests_total{route=\"/channels/{channel_id}\",method=\"GET\",status=\"200\"} 2"
        ));
        assert!(text.contains("rda_proxy_refusals_total{reason=\"auth\"} 1"));
        assert!(text.contains("rda_rest_429_total{scope=\"shared\"} 1"));
        assert!(text.contains("rda_rest_invalid_requests_window 3"));
        assert!(text.contains("# HELP rda_rest_429_total "), "{text}");
        assert!(text.contains("# TYPE rda_proxy_refusals_total counter\n"));
        assert!(!text.contains("rda_proxy_shared"), "no cluster, no series");
    }

    #[test]
    fn shared_limit_series_appear_with_a_cluster() {
        let metrics = Metrics::default();
        metrics.shared_reachable(false);
        metrics.shared_wait();
        metrics.shared_error();
        metrics.shared_error();
        let text = metrics.render();
        assert!(text.contains("rda_proxy_shared_limits_up 0"), "{text}");
        assert!(text.contains("rda_proxy_shared_limit_waits_total 1"));
        assert!(text.contains("rda_proxy_shared_limit_errors_total 2"));
        assert!(text.contains("# TYPE rda_proxy_shared_limits_up gauge\n"));
    }

    /// What the proxy served before its counters moved onto the
    /// registry, for the values recorded in `the_served_text_is_pinned`.
    /// Only the order of metrics and series may differ.
    const SERVED: &str = r#"# HELP rda_rest_requests_total REST requests, by route template, method and response status.
# TYPE rda_rest_requests_total counter
rda_rest_requests_total{route="/channels/{channel_id}",method="GET",status="200"} 1
rda_rest_requests_total{route="/channels/{channel_id}/messages",method="POST",status="429"} 1
# HELP rda_rest_429_total `429 Too Many Requests` responses, by scope (`user`, `global`, `shared`).
# TYPE rda_rest_429_total counter
rda_rest_429_total{scope="shared"} 1
# HELP rda_proxy_refusals_total Requests the proxy answered itself instead of forwarding them, by reason.
# TYPE rda_proxy_refusals_total counter
rda_proxy_refusals_total{reason="auth"} 1
# HELP rda_proxy_upstream_errors_total Requests the proxy could not exchange with Discord.
# TYPE rda_proxy_upstream_errors_total counter
rda_proxy_upstream_errors_total 1
# HELP rda_rest_invalid_requests_window Invalid requests (responses 401, 403 and 429, except a 429 of the `shared` scope) in the current 10-minute window; Discord bans an IP address that reaches 10,000.
# TYPE rda_rest_invalid_requests_window gauge
rda_rest_invalid_requests_window 3
# HELP rda_proxy_shared_limits_up Whether the last call to the rate limits shared in Redis succeeded (1) or the proxy uses its fallback (0).
# TYPE rda_proxy_shared_limits_up gauge
rda_proxy_shared_limits_up 1
# HELP rda_proxy_shared_limit_waits_total Times a request waited because a bucket or the global limit was used up across the proxy cluster.
# TYPE rda_proxy_shared_limit_waits_total counter
rda_proxy_shared_limit_waits_total 1
# HELP rda_proxy_shared_limit_errors_total Calls to the rate limits shared in Redis that failed.
# TYPE rda_proxy_shared_limit_errors_total counter
rda_proxy_shared_limit_errors_total 0
"#;

    /// The lines of `text`, sorted.
    fn sorted(text: &str) -> Vec<&str> {
        let mut lines: Vec<&str> = text.lines().collect();
        lines.sort_unstable();
        lines
    }

    #[test]
    fn the_served_text_is_pinned() {
        let metrics = Metrics::default();
        metrics.request("GET", "/channels/{channel_id}", 200);
        metrics.request("POST", "/channels/{channel_id}/messages", 429);
        metrics.refusal(ProxyRefusal::Auth);
        metrics.too_many(TooManyKind::Shared);
        metrics.upstream_error();
        metrics.invalid_window(3);
        metrics.shared_reachable(true);
        metrics.shared_wait();
        let text = metrics.render();
        assert_eq!(sorted(&text), sorted(SERVED), "{text}");
        // Each header still opens its own samples.
        let types = text.find("# TYPE rda_rest_429_total counter\n").unwrap();
        let sample = text.find("rda_rest_429_total{scope=").unwrap();
        assert!(types < sample);
    }

    #[test]
    fn values_are_forwarded() {
        let exported = Arc::new(Registry::new());
        let metrics = Metrics::new(Some(exported.clone()));
        metrics.refusal(ProxyRefusal::Auth);
        metrics.shared_error();
        let value = |name, labels: &[&str]| exported.value(name, labels);
        assert_eq!(value(metrics::PROXY_REFUSALS_TOTAL, &["auth"]), Some(1.0));
        assert_eq!(
            value(metrics::PROXY_SHARED_LIMIT_ERRORS_TOTAL, &[]),
            Some(1.0)
        );
        assert_eq!(
            value(metrics::PROXY_SHARED_LIMIT_WAITS_TOTAL, &[]),
            Some(0.0)
        );
        assert_eq!(value(metrics::PROXY_UPSTREAM_ERRORS_TOTAL, &[]), Some(0.0));
    }
}
