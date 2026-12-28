//! Recording metrics: the [`MetricsSink`] trait and the in-memory
//! [`Registry`].

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::BuildHasher;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::{Histogram, MetricInfo, MetricKind, find, text};

/// Where RDA's subsystems report their metrics.
///
/// Each method takes a metric name from this module's [catalog](super::CATALOG)
/// and the values of its labels, in the order the catalog lists the label
/// names. A sink ignores names it does not know and label lists of the
/// wrong length, so a recording point can never fail.
///
/// [`Registry`] is the implementation RDA uses; implement the trait to send
/// RDA's metrics to another system instead. `Debug` is required so the
/// options that hold a sink can be printed.
///
/// The methods run on the tasks they measure, such as the one that keeps a
/// shard's connection alive: they must return quickly, without waiting for
/// a network or a full queue, and must not panic. A value that cannot be
/// delivered is best dropped. A [`Registry`] keeps the panics of the sink
/// it [forwards](Registry#forwarding) to away from those tasks; a sink
/// given to a lower layer directly has no such protection.
pub trait MetricsSink: fmt::Debug + Send + Sync + 'static {
    /// Adds `by` to the counter `name`.
    fn add(&self, name: &'static str, labels: &[&str], by: u64);

    /// Sets the gauge `name` to `value`.
    fn set(&self, name: &'static str, labels: &[&str], value: f64);

    /// Records `value` in the histogram `name`; durations in seconds.
    fn observe(&self, name: &'static str, labels: &[&str], value: f64);

    /// Adds one to the counter `name`.
    fn increment(&self, name: &'static str, labels: &[&str]) {
        self.add(name, labels, 1);
    }

    /// Records `duration` in seconds in the histogram `name`.
    fn observe_duration(&self, name: &'static str, labels: &[&str], duration: Duration) {
        self.observe(name, labels, duration.as_secs_f64());
    }
}

/// A shared sink, such as a registry the program also renders itself.
impl<S: MetricsSink + ?Sized> MetricsSink for Arc<S> {
    fn add(&self, name: &'static str, labels: &[&str], by: u64) {
        (**self).add(name, labels, by);
    }

    fn set(&self, name: &'static str, labels: &[&str], value: f64) {
        (**self).set(name, labels, value);
    }

    fn observe(&self, name: &'static str, labels: &[&str], value: f64) {
        (**self).observe(name, labels, value);
    }

    fn increment(&self, name: &'static str, labels: &[&str]) {
        (**self).increment(name, labels);
    }

    fn observe_duration(&self, name: &'static str, labels: &[&str], duration: Duration) {
        (**self).observe_duration(name, labels, duration);
    }
}

/// The label value a family's new series are folded into once the family
/// has [`Registry::series_limit`] series.
pub const OVERFLOW_LABEL: &str = "other";

/// How many series one metric may have by default.
pub const DEFAULT_SERIES_LIMIT: usize = 1000;

/// An in-memory [`MetricsSink`] that renders its metrics in the Prometheus
/// text format.
///
/// It keeps one series per metric and set of label values: counters and
/// gauges as numbers, histograms as fixed buckets ([`MetricInfo::buckets`]).
/// Nothing is global: each bot client owns one, and two registries never
/// share a value.
///
/// # Bounded cardinality
///
/// RDA's labels have few values by design (route templates, event names,
/// command names), but a bug or an unusual bot must not grow memory
/// without bound. Once a metric has [`series_limit`](Self::series_limit)
/// series, every new set of label values is recorded in one series whose
/// labels are all [`OVERFLOW_LABEL`] (`"other"`). A dashboard that shows
/// an `other` series points at a label with too many values.
///
/// ```
/// use rda_base::metrics::{self, MetricsSink, Registry};
///
/// let registry = Registry::new();
/// registry.increment(metrics::REST_429_TOTAL, &["global"]);
/// registry.increment(metrics::REST_429_TOTAL, &["global"]);
/// assert_eq!(registry.value(metrics::REST_429_TOTAL, &["global"]), Some(2.0));
/// assert!(registry.render().contains("rda_rest_429_total{scope=\"global\"} 2\n"));
/// ```
///
/// # Forwarding
///
/// A registry built [`with_forward`](Self::with_forward) also passes every
/// value it records to another sink, such as an adapter to an external
/// metrics system, so the same values are served on `/metrics` and
/// exported there. The forward sink receives the label values the
/// registry kept: past the series limit, the overflow labels. If it
/// panics, that one value is not forwarded; the registry has it, and what
/// recorded it goes on.
pub struct Registry {
    families: Mutex<HashMap<&'static str, Family>>,
    series_limit: usize,
    hasher: RandomState,
    forward: Option<Arc<dyn MetricsSink>>,
}

/// The series of one metric.
struct Family {
    info: &'static MetricInfo,
    /// Series by the hash of their label values; a hash shared by several
    /// label sets holds all of them.
    series: HashMap<u64, Vec<Series>>,
    len: usize,
}

struct Series {
    labels: Box<[Box<str>]>,
    value: Value,
}

enum Value {
    Counter(u64),
    Gauge(f64),
    Histogram(Histogram),
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("metrics", &self.lock().len())
            .field("series_limit", &self.series_limit)
            .field("forward", &self.forward)
            .finish()
    }
}

impl Registry {
    /// An empty registry with [`DEFAULT_SERIES_LIMIT`] series per metric.
    pub fn new() -> Self {
        Self::with_series_limit(DEFAULT_SERIES_LIMIT)
    }

    /// An empty registry that keeps at most `limit` series per metric
    /// (at least one), plus the overflow series; see
    /// [Bounded cardinality](Self#bounded-cardinality).
    pub fn with_series_limit(limit: usize) -> Self {
        Self {
            families: Mutex::new(HashMap::new()),
            series_limit: limit.max(1),
            hasher: RandomState::new(),
            forward: None,
        }
    }

    /// The registry, passing every value it records on to `sink` as
    /// well; see [Forwarding](Self#forwarding).
    ///
    /// The registry stays the source of the Prometheus text; `sink` gets
    /// each counter increment, gauge value and histogram observation
    /// right after the registry stored it, outside the registry's lock.
    /// [`replace_gauge`](Self::replace_gauge) forwards each listed series,
    /// and `0` for each series it removed, since most systems cannot
    /// delete a series.
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rda_base::metrics::{self, MetricsSink, Registry};
    ///
    /// let exported = Arc::new(Registry::new());
    /// let registry = Registry::new().with_forward(exported.clone());
    /// registry.increment(metrics::REST_RETRIES_TOTAL, &[]);
    /// assert_eq!(exported.value(metrics::REST_RETRIES_TOTAL, &[]), Some(1.0));
    /// ```
    #[must_use]
    pub fn with_forward(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.forward = Some(sink);
        self
    }

    /// The sink values are forwarded to, if any.
    pub fn forward(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.forward.as_ref()
    }

    /// How many series one metric may have before new ones are folded
    /// into the overflow series.
    pub fn series_limit(&self) -> usize {
        self.series_limit
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<&'static str, Family>> {
        // Every update is a single assignment, so a poisoned lock still
        // holds consistent values.
        self.families.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `update` on the series of `name` with `labels`, creating it
    /// (or using the overflow series) first. Does nothing for an unknown
    /// name, a label list of the wrong length or a name of another kind.
    ///
    /// Then calls `forward` with the forward sink, if there is one, and
    /// the label values used (the overflow labels when the series was
    /// folded), after the lock is released.
    fn with_series(
        &self,
        name: &'static str,
        labels: &[&str],
        kind: MetricKind,
        update: impl FnOnce(&mut Value),
        forward: impl FnOnce(&dyn MetricsSink, &[&str]),
    ) {
        let Some(info) = find(name) else { return };
        if info.kind != kind || info.labels.len() != labels.len() {
            return;
        }
        let folded = self.update_in(&mut self.lock(), info, labels, update);
        if folded {
            self.pass_on(|sink| forward(sink, &[OVERFLOW_LABEL; 8][..labels.len().min(8)]));
        } else {
            self.pass_on(|sink| forward(sink, labels));
        }
    }

    /// Calls `record` with the forward sink, if there is one. A panic in it
    /// ends here (the panic hook has reported it): the sink is the
    /// program's code, and the tasks that record values must outlive it.
    fn pass_on(&self, record: impl FnOnce(&dyn MetricsSink)) {
        if let Some(sink) = &self.forward {
            let _ = catch_unwind(AssertUnwindSafe(|| record(&**sink)));
        }
    }

    /// [`with_series`](Self::with_series) on locked `families`, for a
    /// checked `info` and `labels`. Returns whether the values went to the
    /// overflow series.
    fn update_in(
        &self,
        families: &mut HashMap<&'static str, Family>,
        info: &'static MetricInfo,
        labels: &[&str],
        update: impl FnOnce(&mut Value),
    ) -> bool {
        let kind = info.kind;
        let family = families.entry(info.name).or_insert_with(|| Family {
            info,
            series: HashMap::new(),
            len: 0,
        });
        let overflow = [OVERFLOW_LABEL; 8];
        let mut labels = labels;
        let mut hash = self.hasher.hash_one(labels);
        let folded = family.len >= self.series_limit && !family.contains(hash, labels);
        if folded {
            // Label lists are short; a metric with more than eight labels
            // does not exist.
            labels = &overflow[..labels.len().min(overflow.len())];
            hash = self.hasher.hash_one(labels);
        }
        let bucket = family.series.entry(hash).or_default();
        let index = match bucket.iter().position(|series| series.matches(labels)) {
            Some(index) => index,
            None => {
                bucket.push(Series {
                    labels: labels.iter().map(|&label| label.into()).collect(),
                    value: match kind {
                        MetricKind::Counter => Value::Counter(0),
                        MetricKind::Gauge => Value::Gauge(0.0),
                        MetricKind::Histogram => Value::Histogram(Histogram::new(info.buckets())),
                    },
                });
                family.len += 1;
                bucket.len() - 1
            }
        };
        update(&mut bucket[index].value);
        folded
    }

    /// Replaces every series of the gauge `name` with `series` (label
    /// values and value pairs), in one step: a render never sees the gauge
    /// half updated.
    ///
    /// Use it for gauges whose set of label values changes, such as one
    /// series per shard or per current state: series not listed are
    /// removed instead of keeping their last value.
    pub fn replace_gauge<'a>(
        &self,
        name: &'static str,
        series: impl IntoIterator<Item = (Vec<&'a str>, f64)>,
    ) {
        let Some(info) = find(name) else { return };
        if info.kind != MetricKind::Gauge {
            return;
        }
        let mut families = self.lock();
        let removed = families.remove(info.name);
        // What to forward once the lock is released: each listed series,
        // then 0 for each earlier series not listed again.
        let mut forwarded: Vec<(Vec<String>, f64)> = Vec::new();
        for (labels, new) in series {
            if labels.len() == info.labels.len() {
                let folded = self.update_in(&mut families, info, &labels, |value| {
                    if let Value::Gauge(gauge) = value {
                        *gauge = new;
                    }
                });
                if self.forward.is_some() {
                    let labels = if folded {
                        vec![OVERFLOW_LABEL.to_owned(); labels.len()]
                    } else {
                        labels.iter().map(|&label| label.to_owned()).collect()
                    };
                    forwarded.push((labels, new));
                }
            }
        }
        if self.forward.is_some()
            && let Some(removed) = removed
        {
            let kept = families.get(info.name);
            for series in removed.series.values().flatten() {
                let labels: Vec<&str> = series.labels.iter().map(AsRef::as_ref).collect();
                let hash = self.hasher.hash_one(labels.as_slice());
                if !kept.is_some_and(|family| family.contains(hash, &labels)) {
                    forwarded.push((labels.iter().map(|&label| label.to_owned()).collect(), 0.0));
                }
            }
        }
        drop(families);
        for (labels, value) in &forwarded {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            self.pass_on(|sink| sink.set(info.name, &labels, *value));
        }
    }

    /// The current value of a counter or gauge series, or of a histogram's
    /// count; `None` when the series was never recorded.
    pub fn value(&self, name: &str, labels: &[&str]) -> Option<f64> {
        let families = self.lock();
        let family = families.get(name)?;
        let series = family
            .series
            .get(&self.hasher.hash_one(labels))?
            .iter()
            .find(|series| series.matches(labels))?;
        #[allow(clippy::cast_precision_loss)]
        Some(match &series.value {
            Value::Counter(count) => *count as f64,
            Value::Gauge(value) => *value,
            Value::Histogram(histogram) => histogram.snapshot().count as f64,
        })
    }

    /// Every recorded metric in the Prometheus text format, with `# HELP`
    /// and `# TYPE` lines; metrics in name order, series in label order.
    /// Serve it with the [`CONTENT_TYPE`](text::CONTENT_TYPE) header.
    pub fn render(&self) -> String {
        let families = self.lock();
        let mut names: Vec<_> = families.keys().copied().collect();
        names.sort_unstable();
        let mut out = String::new();
        for name in names {
            let family = &families[name];
            let mut series: Vec<&Series> = family.series.values().flatten().collect();
            series.sort_by(|a, b| a.labels.cmp(&b.labels));
            text::header(&mut out, name, family.info.kind, family.info.help);
            for series in series {
                let labels: Vec<(&str, &str)> = family
                    .info
                    .labels
                    .iter()
                    .copied()
                    .zip(series.labels.iter().map(AsRef::as_ref))
                    .collect();
                #[allow(clippy::cast_precision_loss)]
                match &series.value {
                    Value::Counter(count) => text::sample(&mut out, name, &labels, *count as f64),
                    Value::Gauge(value) => text::sample(&mut out, name, &labels, *value),
                    Value::Histogram(histogram) => {
                        text::histogram(&mut out, name, &labels, &histogram.snapshot());
                    }
                }
            }
        }
        out
    }
}

impl Family {
    fn contains(&self, hash: u64, labels: &[&str]) -> bool {
        self.series
            .get(&hash)
            .is_some_and(|bucket| bucket.iter().any(|series| series.matches(labels)))
    }
}

impl Series {
    fn matches(&self, labels: &[&str]) -> bool {
        self.labels.len() == labels.len()
            && self
                .labels
                .iter()
                .zip(labels)
                .all(|(own, other)| own.as_ref() == *other)
    }
}

impl MetricsSink for Registry {
    fn add(&self, name: &'static str, labels: &[&str], by: u64) {
        self.with_series(
            name,
            labels,
            MetricKind::Counter,
            |value| {
                if let Value::Counter(count) = value {
                    *count = count.saturating_add(by);
                }
            },
            |sink, labels| sink.add(name, labels, by),
        );
    }

    fn set(&self, name: &'static str, labels: &[&str], new: f64) {
        self.with_series(
            name,
            labels,
            MetricKind::Gauge,
            |value| {
                if let Value::Gauge(gauge) = value {
                    *gauge = new;
                }
            },
            |sink, labels| sink.set(name, labels, new),
        );
    }

    fn observe(&self, name: &'static str, labels: &[&str], observed: f64) {
        self.with_series(
            name,
            labels,
            MetricKind::Histogram,
            |value| {
                if let Value::Histogram(histogram) = value {
                    histogram.observe(observed);
                }
            },
            |sink, labels| sink.observe(name, labels, observed),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{self, CATALOG};

    /// One parsed sample line.
    #[derive(Debug, PartialEq)]
    struct Sample {
        name: String,
        labels: Vec<(String, String)>,
        value: f64,
    }

    /// Parses the text format back, checking its structure: every sample
    /// belongs to the family of the last `# TYPE` line, label values are
    /// properly quoted and values are numbers.
    fn parse(text: &str) -> Vec<Sample> {
        let mut family: Option<(String, String)> = None;
        let mut samples = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (name, kind) = rest.split_once(' ').unwrap();
                assert!(["counter", "gauge", "histogram"].contains(&kind), "{line}");
                assert!(find(name).is_some(), "{line}");
                family = Some((name.to_owned(), kind.to_owned()));
                continue;
            }
            if let Some(rest) = line.strip_prefix("# HELP ") {
                let (name, help) = rest.split_once(' ').unwrap();
                assert!(!help.is_empty() && !help.contains('\n'), "{line}");
                assert!(find(name).is_some(), "{line}");
                continue;
            }
            let (family_name, kind) = family.as_ref().expect("a sample before its # TYPE");
            let (series, value) = line.rsplit_once(' ').unwrap();
            let value = match value {
                "+Inf" => f64::INFINITY,
                "-Inf" => f64::NEG_INFINITY,
                value => value.parse().unwrap_or_else(|_| panic!("{line}")),
            };
            let (name, labels) = match series.split_once('{') {
                Some((name, labels)) => (name, parse_labels(labels.strip_suffix('}').unwrap())),
                None => (series, Vec::new()),
            };
            let allowed = if kind == "histogram" {
                ["_bucket", "_sum", "_count"]
                    .iter()
                    .any(|suffix| name == format!("{family_name}{suffix}"))
            } else {
                name == family_name
            };
            assert!(allowed, "{line} under {family_name}");
            samples.push(Sample {
                name: name.to_owned(),
                labels,
                value,
            });
        }
        samples
    }

    fn parse_labels(mut text: &str) -> Vec<(String, String)> {
        let mut labels = Vec::new();
        while !text.is_empty() {
            let (name, rest) = text.split_once("=\"").unwrap();
            let mut value = String::new();
            let mut chars = rest.char_indices();
            let end = loop {
                match chars.next().unwrap() {
                    (_, '\\') => match chars.next().unwrap().1 {
                        'n' => value.push('\n'),
                        other => value.push(other),
                    },
                    (index, '"') => break index,
                    (_, other) => value.push(other),
                }
            };
            labels.push((name.to_owned(), value));
            text = rest[end + 1..]
                .strip_prefix(',')
                .unwrap_or(&rest[end + 1..]);
        }
        labels
    }

    fn labels(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn rendered_metrics_parse_back_to_the_recorded_values() {
        let registry = Registry::new();
        registry.add(
            metrics::REST_REQUESTS_TOTAL,
            &["/channels/{channel_id}", "GET", "200"],
            3,
        );
        registry.increment(metrics::CLOUDFLARE_BAN_TOTAL, &[]);
        registry.set(metrics::GATEWAY_SHARD_STATUS, &["0", "ready"], 1.0);
        registry.set(metrics::FATAL_STATE, &["a \"quoted\"\nreason"], 1.0);
        registry.observe(metrics::GATEWAY_LATENCY_SECONDS, &["0"], 0.04);
        registry.observe(metrics::GATEWAY_LATENCY_SECONDS, &["0"], 400.0);
        registry.observe(metrics::EXECUTOR_KEY_QUEUE_DEPTH, &[], 3.0);

        let text = registry.render();
        let samples = parse(&text);
        let find = |name: &str, pairs: &[(&str, &str)]| {
            samples
                .iter()
                .find(|sample| sample.name == name && sample.labels == labels(pairs))
                .unwrap_or_else(|| panic!("no {name} {pairs:?} in\n{text}"))
                .value
        };
        assert_eq!(
            find(
                "rda_rest_requests_total",
                &[
                    ("route", "/channels/{channel_id}"),
                    ("method", "GET"),
                    ("status", "200")
                ]
            ),
            3.0
        );
        assert_eq!(find("rda_cloudflare_ban_total", &[]), 1.0);
        assert_eq!(
            find(
                "rda_gateway_shard_status",
                &[("shard", "0"), ("state", "ready")]
            ),
            1.0
        );
        assert_eq!(
            find("rda_fatal_state", &[("reason", "a \"quoted\"\nreason")]),
            1.0
        );
        let bucket = |le| {
            find(
                "rda_gateway_latency_seconds_bucket",
                &[("shard", "0"), ("le", le)],
            )
        };
        assert_eq!(bucket("0.025"), 0.0);
        assert_eq!(bucket("0.05"), 1.0);
        assert_eq!(bucket("300"), 1.0);
        assert_eq!(bucket("+Inf"), 2.0);
        assert_eq!(
            find("rda_gateway_latency_seconds_count", &[("shard", "0")]),
            2.0
        );
        assert!((find("rda_gateway_latency_seconds_sum", &[("shard", "0")]) - 400.04).abs() < 1e-9);
        assert_eq!(
            find("rda_executor_key_queue_depth_bucket", &[("le", "4")]),
            1.0,
            "a count histogram uses the count buckets"
        );
        let buckets: Vec<f64> = samples
            .iter()
            .filter(|sample| sample.name == "rda_gateway_latency_seconds_bucket")
            .map(|sample| sample.value)
            .collect();
        assert!(
            buckets.windows(2).all(|pair| pair[0] <= pair[1]),
            "cumulative"
        );
        assert!(
            text.contains("# TYPE rda_gateway_latency_seconds histogram\n"),
            "{text}"
        );
        assert!(text.contains(
            "# HELP rda_cloudflare_ban_total Responses that looked like a Cloudflare ban.\n"
        ));
    }

    #[test]
    fn unknown_names_wrong_kinds_and_wrong_label_counts_are_ignored() {
        let registry = Registry::new();
        registry.increment("rda_not_a_metric", &[]);
        registry.set(metrics::REST_429_TOTAL, &["global"], 5.0);
        registry.increment(metrics::REST_429_TOTAL, &[]);
        registry.observe(metrics::CLOUDFLARE_BAN_TOTAL, &[], 1.0);
        assert_eq!(registry.render(), "");
        assert_eq!(registry.value(metrics::REST_429_TOTAL, &["global"]), None);
    }

    #[test]
    fn series_past_the_limit_fold_into_the_overflow_series() {
        let registry = Registry::with_series_limit(2);
        for route in ["/a", "/b", "/c", "/d", "/a"] {
            registry.observe(metrics::REST_REQUEST_DURATION_SECONDS, &[route], 0.1);
        }
        let name = metrics::REST_REQUEST_DURATION_SECONDS;
        assert_eq!(
            registry.value(name, &["/a"]),
            Some(2.0),
            "existing series keep counting"
        );
        assert_eq!(registry.value(name, &["/b"]), Some(1.0));
        assert_eq!(registry.value(name, &["/c"]), None);
        assert_eq!(registry.value(name, &[OVERFLOW_LABEL]), Some(2.0));
    }

    #[test]
    fn forwarding_passes_the_kept_values_on() {
        let exported = Arc::new(Registry::new());
        let registry = Registry::with_series_limit(1).with_forward(exported.clone());
        registry.add(metrics::REST_429_TOTAL, &["global"], 2);
        registry.add(metrics::REST_429_TOTAL, &["user"], 1);
        registry.set(metrics::EXECUTOR_ACTIVE_KEYS, &[], 4.0);
        registry.observe(metrics::GATEWAY_OUTBOUND_WAIT_SECONDS, &[], 0.5);
        // Ignored by the registry, so not forwarded either.
        registry.add("rda_unknown_total", &[], 1);
        registry.add(metrics::REST_429_TOTAL, &[], 1);
        let value = |name, labels: &[&str]| exported.value(name, labels);
        assert_eq!(value(metrics::REST_429_TOTAL, &["global"]), Some(2.0));
        assert_eq!(value(metrics::REST_429_TOTAL, &["user"]), None);
        assert_eq!(value(metrics::REST_429_TOTAL, &[OVERFLOW_LABEL]), Some(1.0));
        assert_eq!(value(metrics::EXECUTOR_ACTIVE_KEYS, &[]), Some(4.0));
        assert_eq!(
            value(metrics::GATEWAY_OUTBOUND_WAIT_SECONDS, &[]),
            Some(1.0)
        );
        assert!(!exported.render().contains("unknown"));
        assert!(registry.forward().is_some());
    }

    /// Panics for every value, like one that unwraps a failed send.
    #[derive(Debug)]
    struct Broken;

    impl MetricsSink for Broken {
        fn add(&self, _: &'static str, _: &[&str], _: u64) {
            panic!("the metrics server is away");
        }

        fn set(&self, _: &'static str, _: &[&str], _: f64) {
            panic!("the metrics server is away");
        }

        fn observe(&self, _: &'static str, _: &[&str], _: f64) {
            panic!("the metrics server is away");
        }
    }

    #[test]
    fn a_forward_sink_that_panics_does_not_reach_who_records() {
        let registry = Registry::new().with_forward(Arc::new(Broken));
        registry.increment(metrics::REST_429_TOTAL, &["global"]);
        registry.set(metrics::EXECUTOR_ACTIVE_KEYS, &[], 4.0);
        registry.observe(metrics::GATEWAY_OUTBOUND_WAIT_SECONDS, &[], 0.5);
        registry.replace_gauge(metrics::FATAL_STATE, [(vec!["invalid_shard"], 1.0)]);
        let value = |name, labels: &[&str]| registry.value(name, labels);
        assert_eq!(value(metrics::REST_429_TOTAL, &["global"]), Some(1.0));
        assert_eq!(value(metrics::EXECUTOR_ACTIVE_KEYS, &[]), Some(4.0));
        assert_eq!(
            value(metrics::GATEWAY_OUTBOUND_WAIT_SECONDS, &[]),
            Some(1.0)
        );
        assert_eq!(value(metrics::FATAL_STATE, &["invalid_shard"]), Some(1.0));
    }

    #[test]
    fn replacing_a_gauge_forwards_zero_for_removed_series() {
        let exported = Arc::new(Registry::new());
        let registry = Registry::new().with_forward(exported.clone());
        registry.set(metrics::FATAL_STATE, &["token_invalid"], 1.0);
        registry.replace_gauge(metrics::FATAL_STATE, [(vec!["invalid_shard"], 1.0)]);
        assert_eq!(
            exported.value(metrics::FATAL_STATE, &["token_invalid"]),
            Some(0.0)
        );
        assert_eq!(
            exported.value(metrics::FATAL_STATE, &["invalid_shard"]),
            Some(1.0)
        );
        registry.replace_gauge(metrics::FATAL_STATE, std::iter::empty::<(Vec<&str>, f64)>());
        assert_eq!(
            exported.value(metrics::FATAL_STATE, &["invalid_shard"]),
            Some(0.0)
        );
        assert_eq!(
            registry.value(metrics::FATAL_STATE, &["invalid_shard"]),
            None
        );
    }

    #[test]
    fn replacing_a_gauge_removes_the_series_not_listed() {
        let registry = Registry::new();
        registry.set(metrics::GATEWAY_SHARD_STATUS, &["0", "ready"], 1.0);
        registry.set(metrics::GATEWAY_SHARD_STATUS, &["1", "ready"], 1.0);
        registry.replace_gauge(
            metrics::GATEWAY_SHARD_STATUS,
            [(vec!["0", "resuming"], 1.0), (vec!["0"], 1.0)],
        );
        assert_eq!(
            registry.value(metrics::GATEWAY_SHARD_STATUS, &["0", "resuming"]),
            Some(1.0)
        );
        assert_eq!(
            registry.value(metrics::GATEWAY_SHARD_STATUS, &["1", "ready"]),
            None
        );
        assert_eq!(
            registry.value(metrics::GATEWAY_SHARD_STATUS, &["0", "ready"]),
            None
        );
    }

    #[test]
    fn every_catalog_entry_has_help_text_and_renders() {
        let registry = Registry::new();
        for metric in CATALOG {
            assert!(!metric.help.trim().is_empty(), "{}", metric.name);
            let labels = vec!["x"; metric.labels.len()];
            match metric.kind {
                MetricKind::Counter => registry.increment(metric.name, &labels),
                MetricKind::Gauge => registry.set(metric.name, &labels, 1.0),
                MetricKind::Histogram => registry.observe(metric.name, &labels, 1.0),
            }
        }
        let text = registry.render();
        let samples = parse(&text);
        for metric in CATALOG {
            assert!(
                samples
                    .iter()
                    .any(|sample| sample.name.starts_with(metric.name)),
                "{} is missing",
                metric.name
            );
        }
    }
}
