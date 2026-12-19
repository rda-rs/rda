//! The voice manager's metrics sink, shared by its calls.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rda_base::metrics::MetricsSink;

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
    #[cfg_attr(not(feature = "dave"), allow(dead_code))]
    pub(crate) fn increment(&self, name: &'static str, labels: &[&str]) {
        if let Some(sink) = self.0.get() {
            sink.increment(name, labels);
        }
    }
}
