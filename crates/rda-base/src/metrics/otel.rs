//! [`OtelMeterSink`]: RDA's metrics recorded into an OpenTelemetry 0.33
//! [`Meter`] (feature `otel-033`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Gauge, Histogram, Meter};

use super::{MetricInfo, MetricKind, MetricsSink, find};

/// A [`MetricsSink`] that records every value into an
/// [OpenTelemetry](https://docs.rs/opentelemetry/0.33) 0.33 [`Meter`], so
/// RDA's metrics reach whatever exporter the meter's provider has (OTLP,
/// Prometheus, stdout, ...).
///
/// Each catalog metric becomes one instrument, created the first time a
/// value is recorded for it: counters as `u64` counters, gauges as `f64`
/// gauges and histograms as `f64` histograms with the catalog's fixed
/// bucket bounds ([`MetricInfo::buckets`]) as explicit boundaries. An
/// instrument keeps the catalog name (with the `rda_` prefix) and help
/// text, and gets the unit `s` for `_seconds` metrics and `By` for
/// `_bytes` metrics. The catalog's label names become attribute keys.
///
/// The sink records into the meter it was given and never touches the
/// global meter provider. With the `rda` crate's `telemetry` module
/// (feature `otel-033`), `Telemetry::otlp` sets up a meter provider with
/// an OTLP exporter and gives clients built afterwards a sink like this
/// one; build one yourself to use a provider of your own, and pass it to
/// the client builder's `metrics_sink`.
///
/// Like every sink, it ignores names that are not in the catalog, values
/// of the wrong kind and label lists of the wrong length.
///
/// # Examples
///
/// ```
/// use opentelemetry::metrics::MeterProvider as _;
/// use rda_base::metrics::{self, MetricsSink, OtelMeterSink};
///
/// // A meter from any provider; the no-op provider records nothing.
/// let provider = opentelemetry::metrics::noop::NoopMeterProvider::new();
/// let sink = OtelMeterSink::new(provider.meter("rda"));
/// sink.increment(metrics::REST_429_TOTAL, &["global"]);
/// ```
pub struct OtelMeterSink {
    meter: Meter,
    instruments: Mutex<HashMap<&'static str, Instrument>>,
}

/// The instrument of one catalog metric.
#[derive(Clone)]
enum Instrument {
    Counter(Counter<u64>),
    Gauge(Gauge<f64>),
    Histogram(Histogram<f64>),
}

impl OtelMeterSink {
    /// A sink that records into `meter`. Name the meter after RDA (such
    /// as `"rda"`) so its metrics are told apart from the program's own.
    pub fn new(meter: Meter) -> Self {
        Self {
            meter,
            instruments: Mutex::new(HashMap::new()),
        }
    }

    /// The meter values are recorded into.
    pub fn meter(&self) -> &Meter {
        &self.meter
    }

    /// The instrument of `name`, if the catalog has a metric of `kind`
    /// with `labels.len()` labels, created on first use.
    fn instrument(
        &self,
        name: &'static str,
        labels: &[&str],
        kind: MetricKind,
    ) -> Option<(&'static MetricInfo, Instrument)> {
        let info = find(name)?;
        if info.kind != kind || info.labels.len() != labels.len() {
            return None;
        }
        let instruments = || {
            self.instruments
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if let Some(instrument) = instruments().get(info.name) {
            return Some((info, instrument.clone()));
        }
        // Built outside the lock; a concurrent first use builds a second
        // handle to the same instrument, which the SDK deduplicates.
        let instrument = self.build(info);
        Some((
            info,
            instruments().entry(info.name).or_insert(instrument).clone(),
        ))
    }

    /// Creates the instrument of a catalog metric.
    fn build(&self, info: &'static MetricInfo) -> Instrument {
        let unit = if info.name.ends_with("_seconds") {
            "s"
        } else if info.name.ends_with("_bytes") {
            "By"
        } else {
            ""
        };
        match info.kind {
            MetricKind::Counter => Instrument::Counter(
                self.meter
                    .u64_counter(info.name)
                    .with_description(info.help)
                    .with_unit(unit)
                    .build(),
            ),
            MetricKind::Gauge => Instrument::Gauge(
                self.meter
                    .f64_gauge(info.name)
                    .with_description(info.help)
                    .with_unit(unit)
                    .build(),
            ),
            MetricKind::Histogram => Instrument::Histogram(
                self.meter
                    .f64_histogram(info.name)
                    .with_description(info.help)
                    .with_unit(unit)
                    .with_boundaries(info.buckets().to_vec())
                    .build(),
            ),
        }
    }
}

/// The attributes of a series: the catalog's label names with RDA's
/// values.
fn attributes(info: &MetricInfo, labels: &[&str]) -> Vec<KeyValue> {
    info.labels
        .iter()
        .zip(labels)
        .map(|(&key, &value)| KeyValue::new(key, value.to_owned()))
        .collect()
}

impl fmt::Debug for OtelMeterSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let instruments = self
            .instruments
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("OtelMeterSink")
            .field("instruments", &instruments)
            .finish_non_exhaustive()
    }
}

impl MetricsSink for OtelMeterSink {
    fn add(&self, name: &'static str, labels: &[&str], by: u64) {
        if let Some((info, Instrument::Counter(counter))) =
            self.instrument(name, labels, MetricKind::Counter)
        {
            counter.add(by, &attributes(info, labels));
        }
    }

    fn set(&self, name: &'static str, labels: &[&str], value: f64) {
        if let Some((info, Instrument::Gauge(gauge))) =
            self.instrument(name, labels, MetricKind::Gauge)
        {
            gauge.record(value, &attributes(info, labels));
        }
    }

    fn observe(&self, name: &'static str, labels: &[&str], value: f64) {
        if let Some((info, Instrument::Histogram(histogram))) =
            self.instrument(name, labels, MetricKind::Histogram)
        {
            histogram.record(value, &attributes(info, labels));
        }
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry::metrics::MeterProvider as _;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, Metric, MetricData};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};

    use super::*;
    use crate::metrics::{self as names, DURATION_BUCKETS};

    /// Records with a sink on a fresh provider, then hands what the
    /// in-memory exporter received to `inspect`.
    fn export(record: impl FnOnce(&OtelMeterSink), inspect: impl FnOnce(&[&Metric])) {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        let sink = OtelMeterSink::new(provider.meter("rda"));
        record(&sink);
        provider.force_flush().unwrap();
        let exported = exporter.get_finished_metrics().unwrap();
        let metrics: Vec<&Metric> = exported
            .iter()
            .flat_map(|resource| resource.scope_metrics())
            .flat_map(|scope| scope.metrics())
            .collect();
        inspect(&metrics);
        provider.shutdown().unwrap();
    }

    fn find_metric<'a>(metrics: &[&'a Metric], name: &str) -> &'a Metric {
        metrics
            .iter()
            .copied()
            .find(|metric| metric.name() == name)
            .unwrap_or_else(|| panic!("{name} not exported"))
    }

    fn attribute(attributes: impl Iterator<Item = KeyValue>, key: &str) -> String {
        attributes
            .into_iter()
            .find(|attribute| attribute.key.as_str() == key)
            .map(|attribute| attribute.value.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn counters_gauges_and_histograms_are_exported() {
        export(
            |sink| {
                sink.add(names::REST_429_TOTAL, &["global"], 2);
                sink.increment(names::REST_429_TOTAL, &["global"]);
                sink.set(names::GATEWAY_SHARD_STATUS, &["3", "ready"], 1.0);
                sink.observe(names::REST_REQUEST_DURATION_SECONDS, &["/gateway/bot"], 0.2);
            },
            check_exported,
        );
    }

    fn check_exported(metrics: &[&Metric]) {
        let counter = find_metric(metrics, names::REST_429_TOTAL);
        assert!(counter.description().contains("Too Many Requests"));
        let AggregatedMetrics::U64(MetricData::Sum(sum)) = counter.data() else {
            panic!("{:?}", counter.data());
        };
        let point = sum.data_points().next().unwrap();
        assert_eq!(point.value(), 3);
        assert_eq!(attribute(point.attributes().cloned(), "scope"), "global");

        let gauge = find_metric(metrics, names::GATEWAY_SHARD_STATUS);
        let AggregatedMetrics::F64(MetricData::Gauge(gauge)) = gauge.data() else {
            panic!("{:?}", gauge.data());
        };
        let point = gauge.data_points().next().unwrap();
        assert_eq!(point.value(), 1.0);
        assert_eq!(attribute(point.attributes().cloned(), "shard"), "3");
        assert_eq!(attribute(point.attributes().cloned(), "state"), "ready");

        let histogram = find_metric(metrics, names::REST_REQUEST_DURATION_SECONDS);
        assert_eq!(histogram.unit(), "s");
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = histogram.data() else {
            panic!("{:?}", histogram.data());
        };
        let point = histogram.data_points().next().unwrap();
        assert_eq!(point.count(), 1);
        assert_eq!(point.bounds().collect::<Vec<_>>(), DURATION_BUCKETS);
    }

    #[test]
    fn unknown_names_wrong_kinds_and_label_counts_are_ignored() {
        export(
            |sink| {
                sink.add("rda_unknown_total", &[], 1);
                sink.set(names::REST_429_TOTAL, &["global"], 1.0);
                sink.add(names::REST_429_TOTAL, &[], 1);
                assert!(format!("{sink:?}").contains("instruments: 0"));
            },
            |metrics| assert!(metrics.is_empty(), "{metrics:?}"),
        );
    }
}
