//! The state and counters of a gateway proxy, and its management
//! endpoints: `/healthz`, `/readyz` and `/metrics` on the metrics port.
//!
//! Liveness only says the process answers: a Discord outage must not get
//! the proxy restarted, which would cost identifies. Readiness says every
//! shard of the range has a session (READY or RESUMED since its last
//! disconnect) and the proxy is not shutting down. Both answer with a
//! status word only.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use rda_base::metrics::{MetricKind, Registry, text};
use rda_base::rt::BoxFuture;

use super::commands::CommandStats;
use crate::server::Handler;

/// What a gateway proxy reports.
#[derive(Debug, Default)]
pub(crate) struct GatewayStats {
    /// Events stored in the broker.
    pub(crate) published: AtomicU64,
    /// Publish round trips that failed (and were retried).
    pub(crate) failures: AtomicU64,
    /// Worker commands.
    pub(crate) commands: CommandStats,
    /// The shards' metrics (reconnects, latency, events), from the shard
    /// tasks.
    pub(crate) shard_metrics: Arc<Registry>,
    /// Whether each shard of the range has a session, by shard number.
    sessions: Mutex<BTreeMap<u32, bool>>,
    /// Set once the proxy shuts down.
    stopping: AtomicBool,
}

impl GatewayStats {
    /// Starts tracking `shard`, without a session.
    pub(crate) fn add_shard(&self, shard: u32) {
        self.sessions().insert(shard, false);
    }

    /// Records whether `shard` has a session now.
    pub(crate) fn set_session(&self, shard: u32, connected: bool) {
        self.sessions().insert(shard, connected);
    }

    /// Marks the proxy as shutting down: it is no longer ready.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }

    /// Whether every shard has a session and the proxy is not stopping.
    pub(crate) fn is_ready(&self) -> bool {
        let sessions = self.sessions();
        !self.stopping.load(Ordering::Relaxed)
            && !sessions.is_empty()
            && sessions.values().all(|connected| *connected)
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, BTreeMap<u32, bool>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The Prometheus text exposition of the proxy's counters and the
    /// shards' metrics.
    pub(crate) fn render(&self) -> String {
        let mut out = self.shard_metrics.render();
        let counter = |out: &mut String, name: &str, help: &str, value: u64| {
            text::header(out, name, MetricKind::Counter, help);
            text::sample(out, name, &[], as_f64(value));
        };
        counter(
            &mut out,
            "rda_proxy_gateway_published_total",
            "Gateway events the proxy stored in the broker.",
            self.published.load(Ordering::Relaxed),
        );
        counter(
            &mut out,
            "rda_proxy_gateway_publish_failures_total",
            "Publish round trips to the broker that failed and were retried.",
            self.failures.load(Ordering::Relaxed),
        );
        let name = "rda_proxy_gateway_commands_total";
        text::header(
            &mut out,
            name,
            MetricKind::Counter,
            "Gateway commands from workers, by outcome: sent on the shard, failed, stale \
             (waited too long), rejected (did not decode).",
        );
        let commands = &self.commands;
        for (outcome, value) in [
            ("sent", &commands.sent),
            ("failed", &commands.failed),
            ("stale", &commands.stale),
            ("rejected", &commands.rejected),
        ] {
            text::sample(
                &mut out,
                name,
                &[("outcome", outcome)],
                as_f64(value.load(Ordering::Relaxed)),
            );
        }
        let (total, connected) = {
            let sessions = self.sessions();
            let connected = sessions.values().filter(|connected| **connected).count();
            (sessions.len(), connected)
        };
        for (name, help, value) in [
            ("rda_proxy_gateway_shards", "Shards this proxy runs.", total),
            (
                "rda_proxy_gateway_shards_connected",
                "Shards of this proxy with a gateway session.",
                connected,
            ),
        ] {
            text::header(&mut out, name, MetricKind::Gauge, help);
            text::sample(
                &mut out,
                name,
                &[],
                as_f64(u64::try_from(value).unwrap_or(u64::MAX)),
            );
        }
        out
    }
}

#[allow(clippy::cast_precision_loss)]
fn as_f64(value: u64) -> f64 {
    value as f64
}

/// The management endpoints of a gateway proxy.
pub(crate) struct GatewayManagement(pub(crate) Arc<GatewayStats>);

impl Handler for GatewayManagement {
    fn call(&self, request: Request<Bytes>) -> BoxFuture<'_, Response<Bytes>> {
        let (status, content_type, body) = match request.uri().path() {
            "/healthz" => (StatusCode::OK, "text/plain", "ok\n".to_owned()),
            "/readyz" if self.0.is_ready() => (StatusCode::OK, "text/plain", "ready\n".to_owned()),
            "/readyz" => (
                StatusCode::SERVICE_UNAVAILABLE,
                "text/plain",
                "not ready\n".to_owned(),
            ),
            "/metrics" => (StatusCode::OK, text::CONTENT_TYPE, self.0.render()),
            _ => (
                StatusCode::NOT_FOUND,
                "text/plain",
                "not found\n".to_owned(),
            ),
        };
        let response = Response::builder()
            .status(status)
            .header(CONTENT_TYPE, content_type)
            .body(Bytes::from(body))
            .unwrap_or_else(|_| Response::new(Bytes::new()));
        Box::pin(async move { response })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(management: &GatewayManagement, path: &str) -> (StatusCode, String) {
        let request = Request::get(path).body(Bytes::new()).unwrap();
        let response = management.call(request).await;
        let status = response.status();
        (
            status,
            String::from_utf8(response.into_body().to_vec()).unwrap(),
        )
    }

    #[tokio::test]
    async fn ready_once_every_shard_has_a_session_until_stopping() {
        let stats = Arc::new(GatewayStats::default());
        let management = GatewayManagement(Arc::clone(&stats));
        assert_eq!(get(&management, "/healthz").await.0, StatusCode::OK);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "no shard yet"
        );
        stats.add_shard(0);
        stats.add_shard(1);
        stats.set_session(0, true);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        stats.set_session(1, true);
        assert_eq!(
            get(&management, "/readyz").await,
            (StatusCode::OK, "ready\n".to_owned())
        );
        stats.stop();
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            get(&management, "/snapshot/1").await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn metrics_cover_publishing_commands_and_shards() {
        let stats = Arc::new(GatewayStats::default());
        stats.add_shard(3);
        stats.set_session(3, true);
        stats.published.store(7, Ordering::Relaxed);
        stats.commands.sent.store(2, Ordering::Relaxed);
        let (status, body) = get(&GatewayManagement(stats), "/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("rda_proxy_gateway_published_total 7"),
            "{body}"
        );
        assert!(body.contains("rda_proxy_gateway_commands_total{outcome=\"sent\"} 2"));
        assert!(body.contains("rda_proxy_gateway_shards_connected 1"));
        assert!(body.contains("# TYPE rda_proxy_gateway_shards gauge\n"));
    }
}
