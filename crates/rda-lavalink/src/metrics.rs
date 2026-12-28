//! The client's metrics sink, shared by its nodes.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rda_base::metrics::{self, MetricsSink};

use crate::node::NodeStatus;

/// Where a client reports its metrics: set once, by
/// [`LavalinkBuilder::metrics`](crate::LavalinkBuilder::metrics) or
/// [`Lavalink::attach_metrics`](crate::Lavalink::attach_metrics), and read by
/// every node, also by one that was connected before.
#[derive(Default)]
pub(crate) struct Metrics(OnceLock<Arc<dyn MetricsSink>>);

impl fmt::Debug for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metrics")
            .field("attached", &self.0.get().is_some())
            .finish()
    }
}

impl Metrics {
    /// Sets the sink if none is set yet; whether it was set.
    pub(crate) fn attach(&self, sink: Arc<dyn MetricsSink>) -> bool {
        self.0.set(sink).is_ok()
    }

    /// Adds one to the counter `name`, if a sink is set.
    pub(crate) fn increment(&self, name: &'static str, labels: &[&str]) {
        if let Some(sink) = self.0.get() {
            sink.increment(name, labels);
        }
    }

    /// Sets the gauges of a node to `status`. Its load is reported once the
    /// node has sent it.
    pub(crate) fn node(&self, status: &NodeStatus) {
        let Some(sink) = self.0.get() else {
            return;
        };
        let node = [status.name.as_str()];
        let up = if status.connected { 1.0 } else { 0.0 };
        sink.set(metrics::LAVALINK_NODE_UP, &node, up);
        if let Some(stats) = &status.stats {
            let playing = f64::from(stats.playing_players);
            sink.set(metrics::LAVALINK_NODE_PLAYING_PLAYERS, &node, playing);
            sink.set(metrics::LAVALINK_NODE_PENALTY, &node, status.penalty);
        }
    }

    /// Connecting to `node` failed: `error`, or no answer in time. Counts a
    /// failed DNS lookup or TLS handshake too.
    pub(crate) fn connect_failed(&self, node: &str, error: &tokio_websockets::Error) {
        self.increment(
            metrics::LAVALINK_NODE_FAILURES_TOTAL,
            &[node, "connect_fail"],
        );
        if matches!(error, tokio_websockets::Error::CannotResolveHost) {
            self.increment(metrics::DNS_FAILURES_TOTAL, &[]);
        }
        if let Some(kind) = rda_rt::tls::failure_kind(error) {
            self.increment(metrics::TLS_FAILURES_TOTAL, &[kind]);
        }
    }
}
