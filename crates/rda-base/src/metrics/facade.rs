//! [`MetricsFacade`]: RDA's metrics through the `metrics` 0.25 facade
//! (feature `metrics-025`).

use std::sync::OnceLock;

use metrics::{Key, Label, Level, Metadata, Unit};

use super::{CATALOG, MetricInfo, MetricKind, MetricsSink, find};

/// The metadata every forwarded metric is registered with.
static METADATA: Metadata<'static> = Metadata::new("rda", Level::INFO, Some(module_path!()));

/// A [`MetricsSink`] that forwards every value to the
/// [`metrics`](https://docs.rs/metrics/0.25) 0.25 facade, so any exporter
/// built on it (Prometheus, StatsD, Datadog, ...) receives RDA's metrics
/// together with the program's own.
///
/// Counters, gauges and histograms keep their catalog name (with the
/// `rda_` prefix) and get one label per catalog label name, holding the
/// value RDA reported. Values reach the recorder that is current when
/// they are recorded: the one installed with
/// `metrics::set_global_recorder`, or a local one set with
/// `metrics::with_local_recorder`. Without a recorder they are discarded,
/// as the facade does for every metric.
///
/// The first value recorded through a `MetricsFacade` also describes
/// every metric of the [catalog](super::CATALOG) to that recorder: its
/// help text, and its unit (seconds for `_seconds` metrics, bytes for
/// `_bytes` metrics). Call [`describe`](Self::describe) to describe them
/// again, for example after installing another recorder.
///
/// This sink never installs a recorder itself; the program owns that
/// choice. Like every sink, it ignores names that are not in the catalog,
/// values of the wrong kind and label lists of the wrong length.
///
/// To feed it from a bot client, pass it to the client builder's
/// `metrics_sink` (in the `rda` crate); the client's own registry keeps
/// serving `/metrics` alongside.
///
/// # Examples
///
/// ```
/// use rda_base::metrics::{self, MetricsFacade, MetricsSink};
///
/// let sink = MetricsFacade::new();
/// // With a recorder installed, this becomes
/// // `rda_rest_429_total{scope="global"}` there.
/// sink.increment(metrics::REST_429_TOTAL, &["global"]);
/// ```
#[derive(Debug, Default)]
pub struct MetricsFacade {
    described: OnceLock<()>,
}

impl MetricsFacade {
    /// A sink that forwards to the facade's current recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Describes every metric of the [catalog](super::CATALOG) to the
    /// current recorder: its help text and unit. Done automatically
    /// before the first value is recorded; repeat it when the recorder
    /// changes.
    pub fn describe(&self) {
        metrics::with_recorder(|recorder| {
            for info in CATALOG {
                let unit = unit(info);
                let help = info.help;
                match info.kind {
                    MetricKind::Counter => {
                        recorder.describe_counter(info.name.into(), unit, help.into())
                    }
                    MetricKind::Gauge => {
                        recorder.describe_gauge(info.name.into(), unit, help.into())
                    }
                    MetricKind::Histogram => {
                        recorder.describe_histogram(info.name.into(), unit, help.into());
                    }
                }
            }
        });
    }

    /// The facade key of `name` with `labels`, if the catalog has a
    /// metric of `kind` with that many labels.
    fn key(&self, name: &'static str, labels: &[&str], kind: MetricKind) -> Option<Key> {
        let info = find(name)?;
        if info.kind != kind || info.labels.len() != labels.len() {
            return None;
        }
        self.described.get_or_init(|| self.describe());
        let labels: Vec<Label> = info
            .labels
            .iter()
            .zip(labels)
            .map(|(&key, &value)| Label::new(key, value.to_owned()))
            .collect();
        Some(Key::from_parts(info.name, labels))
    }
}

/// The facade unit of a catalog metric, from its name's suffix.
fn unit(info: &MetricInfo) -> Option<Unit> {
    if info.name.ends_with("_seconds") {
        Some(Unit::Seconds)
    } else if info.name.ends_with("_bytes") {
        Some(Unit::Bytes)
    } else {
        None
    }
}

impl MetricsSink for MetricsFacade {
    fn add(&self, name: &'static str, labels: &[&str], by: u64) {
        if let Some(key) = self.key(name, labels, MetricKind::Counter) {
            metrics::with_recorder(|recorder| {
                recorder.register_counter(&key, &METADATA).increment(by)
            });
        }
    }

    fn set(&self, name: &'static str, labels: &[&str], value: f64) {
        if let Some(key) = self.key(name, labels, MetricKind::Gauge) {
            metrics::with_recorder(|recorder| recorder.register_gauge(&key, &METADATA).set(value));
        }
    }

    fn observe(&self, name: &'static str, labels: &[&str], value: f64) {
        if let Some(key) = self.key(name, labels, MetricKind::Histogram) {
            metrics::with_recorder(|recorder| {
                recorder.register_histogram(&key, &METADATA).record(value);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use metrics::{
        Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, KeyName, Recorder, SharedString,
    };

    use super::*;
    use crate::metrics::{self as names};

    /// What the test recorder saw: values by rendered key, and
    /// descriptions by name.
    #[derive(Debug, Default)]
    struct Seen {
        values: HashMap<String, Vec<f64>>,
        units: HashMap<String, Option<Unit>>,
        help: HashMap<String, String>,
    }

    #[derive(Clone, Debug, Default)]
    struct TestRecorder(Arc<Mutex<Seen>>);

    /// One series of the test recorder; every update is logged.
    struct Handle {
        key: String,
        seen: Arc<Mutex<Seen>>,
    }

    impl Handle {
        fn push(&self, value: f64) {
            let mut seen = self.seen.lock().unwrap();
            seen.values.entry(self.key.clone()).or_default().push(value);
        }
    }

    impl CounterFn for Handle {
        #[allow(clippy::cast_precision_loss)]
        fn increment(&self, value: u64) {
            self.push(value as f64);
        }
        #[allow(clippy::cast_precision_loss)]
        fn absolute(&self, value: u64) {
            self.push(value as f64);
        }
    }

    impl GaugeFn for Handle {
        fn increment(&self, value: f64) {
            self.push(value);
        }
        fn decrement(&self, value: f64) {
            self.push(-value);
        }
        fn set(&self, value: f64) {
            self.push(value);
        }
    }

    impl HistogramFn for Handle {
        fn record(&self, value: f64) {
            self.push(value);
        }
    }

    impl TestRecorder {
        fn handle(&self, key: &Key) -> Arc<Handle> {
            let labels: Vec<String> = key
                .labels()
                .map(|label| format!("{}={}", label.key(), label.value()))
                .collect();
            Arc::new(Handle {
                key: format!("{}{{{}}}", key.name(), labels.join(",")),
                seen: Arc::clone(&self.0),
            })
        }

        fn describe(&self, key: &KeyName, unit: Option<Unit>, help: &SharedString) {
            let mut seen = self.0.lock().unwrap();
            seen.units.insert(key.as_str().to_owned(), unit);
            seen.help.insert(key.as_str().to_owned(), help.to_string());
        }
    }

    impl Recorder for TestRecorder {
        fn describe_counter(&self, key: KeyName, unit: Option<Unit>, help: SharedString) {
            self.describe(&key, unit, &help);
        }
        fn describe_gauge(&self, key: KeyName, unit: Option<Unit>, help: SharedString) {
            self.describe(&key, unit, &help);
        }
        fn describe_histogram(&self, key: KeyName, unit: Option<Unit>, help: SharedString) {
            self.describe(&key, unit, &help);
        }
        fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
            Counter::from_arc(self.handle(key))
        }
        fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
            Gauge::from_arc(self.handle(key))
        }
        fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
            Histogram::from_arc(self.handle(key))
        }
    }

    #[test]
    fn values_reach_the_recorder_with_named_labels() {
        let recorder = TestRecorder::default();
        let sink = MetricsFacade::new();
        metrics::with_local_recorder(&recorder, || {
            sink.add(names::REST_429_TOTAL, &["global"], 2);
            sink.set(names::GATEWAY_SHARD_STATUS, &["3", "ready"], 1.0);
            sink.observe(
                names::REST_REQUEST_DURATION_SECONDS,
                &["/gateway/bot"],
                0.25,
            );
            sink.increment(names::EVENTS_UNKNOWN_TOTAL, &[]);
        });
        let seen = recorder.0.lock().unwrap();
        assert_eq!(seen.values["rda_rest_429_total{scope=global}"], [2.0]);
        assert_eq!(
            seen.values["rda_gateway_shard_status{shard=3,state=ready}"],
            [1.0]
        );
        assert_eq!(
            seen.values["rda_rest_request_duration_seconds{route=/gateway/bot}"],
            [0.25]
        );
        assert_eq!(seen.values["rda_events_unknown_total{}"], [1.0]);
    }

    #[test]
    fn the_catalog_is_described_once_with_units() {
        let recorder = TestRecorder::default();
        let sink = MetricsFacade::new();
        metrics::with_local_recorder(&recorder, || {
            sink.increment(names::REST_RETRIES_TOTAL, &[]);
        });
        let seen = recorder.0.lock().unwrap();
        assert_eq!(seen.help.len(), CATALOG.len());
        assert_eq!(
            seen.units[names::REST_REQUEST_DURATION_SECONDS],
            Some(Unit::Seconds)
        );
        assert_eq!(seen.units[names::GATEWAY_BUFFERED_BYTES], Some(Unit::Bytes));
        assert_eq!(seen.units[names::CACHE_BYTES_ESTIMATE], None);
        assert_eq!(seen.units[names::REST_RETRIES_TOTAL], None);
        assert!(seen.help[names::REST_RETRIES_TOTAL].contains("sent again"));
    }

    #[test]
    fn unknown_names_wrong_kinds_and_label_counts_are_ignored() {
        let recorder = TestRecorder::default();
        let sink = MetricsFacade::new();
        metrics::with_local_recorder(&recorder, || {
            sink.add("rda_unknown_total", &[], 1);
            sink.set(names::REST_429_TOTAL, &["global"], 1.0);
            sink.add(names::REST_429_TOTAL, &[], 1);
        });
        let seen = recorder.0.lock().unwrap();
        assert!(seen.values.is_empty(), "{:?}", seen.values);
        // Nothing valid was recorded, so nothing was described either.
        assert!(seen.help.is_empty());
    }
}
