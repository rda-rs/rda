//! The proxy's counters, served in the Prometheus text format on the
//! metrics port.
//!
//! Labels are low-cardinality by construction: routes are templates
//! (`/channels/{channel_id}/messages`), never raw paths, and there are no
//! IDs, tokens or client addresses.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use rda_http::proxy::ProxyRefusal;
use rda_http::ratelimit::TooManyKind;

/// Counters of one proxy.
#[derive(Debug, Default)]
pub(crate) struct Metrics {
    /// Forwarded requests by method, route template and Discord's status.
    requests: Mutex<BTreeMap<(&'static str, &'static str, u16), u64>>,
    /// Requests the proxy answered itself, by reason.
    refusals: Mutex<BTreeMap<&'static str, u64>>,
    /// 429s from Discord by kind.
    too_many: Mutex<BTreeMap<&'static str, u64>>,
    /// Requests that could not be exchanged with Discord.
    upstream_errors: AtomicU64,
    /// Invalid requests in the current ten-minute window.
    invalid_window: AtomicU32,
}

fn bump<K: Ord>(map: &Mutex<BTreeMap<K, u64>>, key: K) {
    *map.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_default() += 1;
}

/// A copy of `map`, so rendering does not hold the lock.
fn snapshot<K: Ord + Clone>(map: &Mutex<BTreeMap<K, u64>>) -> BTreeMap<K, u64> {
    map.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

impl Metrics {
    /// Counts a forwarded request.
    pub(crate) fn request(&self, method: &'static str, route: &'static str, status: u16) {
        bump(&self.requests, (method, route, status));
    }

    /// Counts a refusal.
    pub(crate) fn refusal(&self, refusal: ProxyRefusal) {
        bump(&self.refusals, refusal.as_str());
    }

    /// Counts a 429 from Discord.
    pub(crate) fn too_many(&self, kind: TooManyKind) {
        let scope = match kind {
            TooManyKind::Global => "global",
            TooManyKind::Bucket => "user",
            TooManyKind::Shared => "shared",
            TooManyKind::Sublimit => "sublimit",
            _ => "cloudflare",
        };
        bump(&self.too_many, scope);
    }

    /// Counts a failed exchange with Discord.
    pub(crate) fn upstream_error(&self) {
        self.upstream_errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Sets the invalid request window gauge.
    pub(crate) fn invalid_window(&self, count: u32) {
        self.invalid_window.store(count, Ordering::Relaxed);
    }

    /// The Prometheus text exposition of every counter.
    pub(crate) fn render(&self) -> String {
        let mut out = String::new();

        out.push_str("# TYPE rda_rest_requests_total counter\n");
        for ((method, route, status), count) in snapshot(&self.requests) {
            let _ = writeln!(
                out,
                "rda_rest_requests_total{{method=\"{method}\",route=\"{route}\",status=\"{status}\"}} {count}"
            );
        }
        out.push_str("# TYPE rda_rest_429_total counter\n");
        for (scope, count) in snapshot(&self.too_many) {
            let _ = writeln!(out, "rda_rest_429_total{{scope=\"{scope}\"}} {count}");
        }
        out.push_str("# TYPE rda_proxy_refusals_total counter\n");
        for (reason, count) in snapshot(&self.refusals) {
            let _ = writeln!(
                out,
                "rda_proxy_refusals_total{{reason=\"{reason}\"}} {count}"
            );
        }
        let _ = writeln!(
            out,
            "# TYPE rda_proxy_upstream_errors_total counter\nrda_proxy_upstream_errors_total {}",
            self.upstream_errors.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "# TYPE rda_rest_invalid_requests_window gauge\nrda_rest_invalid_requests_window {}",
            self.invalid_window.load(Ordering::Relaxed)
        );
        out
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
            "rda_rest_requests_total{method=\"GET\",route=\"/channels/{channel_id}\",status=\"200\"} 2"
        ));
        assert!(text.contains("rda_proxy_refusals_total{reason=\"auth\"} 1"));
        assert!(text.contains("rda_rest_429_total{scope=\"shared\"} 1"));
        assert!(text.contains("rda_rest_invalid_requests_window 3"));
    }
}
