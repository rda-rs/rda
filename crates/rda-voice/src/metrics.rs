//! The voice manager's metrics sink, shared by its calls.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rda_base::metrics::{self, MetricsSink};

/// Where a voice manager reports its metrics: set once, by
/// [`VoiceBuilder::metrics`](crate::VoiceBuilder::metrics) or
/// [`Voice::attach_metrics`](crate::Voice::attach_metrics), and read by
/// every call, also those started before it was set.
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

    /// Connecting to a voice server failed with `error`: counts a failed
    /// DNS lookup or TLS handshake.
    pub(crate) fn connect_failed(&self, error: &tokio_websockets::Error) {
        if matches!(error, tokio_websockets::Error::CannotResolveHost) {
            self.increment(metrics::DNS_FAILURES_TOTAL, &[]);
        }
        if let Some(kind) = rda_rt::tls::failure_kind(error) {
            self.increment(metrics::TLS_FAILURES_TOTAL, &[kind]);
        }
    }
}
