//! The Prometheus text exposition format (version 0.0.4), the format a
//! Prometheus server scrapes.
//!
//! [`Registry::render`](super::Registry::render) writes its metrics with
//! these functions; use them directly to expose values kept elsewhere in
//! the same format. Serve the text with the [`CONTENT_TYPE`] header.
//!
//! ```
//! use rda_base::metrics::MetricKind;
//! use rda_base::metrics::text;
//!
//! let mut out = String::new();
//! text::header(&mut out, "rda_proxy_refusals_total", MetricKind::Counter, "Requests refused.");
//! text::sample(&mut out, "rda_proxy_refusals_total", &[("reason", "auth")], 3.0);
//! let lines: Vec<&str> = out.lines().collect();
//! assert_eq!(lines[0], "# HELP rda_proxy_refusals_total Requests refused.");
//! assert_eq!(lines[1], "# TYPE rda_proxy_refusals_total counter");
//! assert_eq!(lines[2], r#"rda_proxy_refusals_total{reason="auth"} 3"#);
//! ```

use std::fmt::Write as _;

use super::{HistogramSnapshot, MetricKind};

/// The `Content-Type` of the text format.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The type name of `kind` in a `# TYPE` line.
pub fn type_name(kind: MetricKind) -> &'static str {
    match kind {
        MetricKind::Counter => "counter",
        MetricKind::Gauge => "gauge",
        MetricKind::Histogram => "histogram",
    }
}

/// Writes the `# HELP` and `# TYPE` lines that open the samples of the
/// metric `name`. An empty `help` leaves the `# HELP` line out.
///
/// The help text is written on one line: backslashes and line breaks in it
/// are escaped as the format requires.
pub fn header(out: &mut String, name: &str, kind: MetricKind, help: &str) {
    let help = help.trim();
    if !help.is_empty() {
        let _ = write!(out, "# HELP {name} ");
        for character in help.chars() {
            match character {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                character => out.push(character),
            }
        }
        out.push('\n');
    }
    let _ = writeln!(out, "# TYPE {name} {}", type_name(kind));
}

/// Writes one sample line: `name{label="value",...} value`.
///
/// Label values are escaped (backslash, double quote and line break), so
/// any text is safe as a value. Label names must already be valid
/// Prometheus label names, as the names in
/// [`label`](super::label) are.
pub fn sample(out: &mut String, name: &str, labels: &[(&str, &str)], value: f64) {
    out.push_str(name);
    write_labels(out, labels, None);
    out.push(' ');
    push_value(out, value);
    out.push('\n');
}

/// Writes the samples of a histogram: one `name_bucket` line per bound
/// plus `le="+Inf"`, then `name_sum` and `name_count`.
pub fn histogram(out: &mut String, name: &str, labels: &[(&str, &str)], value: &HistogramSnapshot) {
    let mut bound = String::new();
    for (&upper, &count) in value.bounds.iter().zip(&value.cumulative) {
        bound.clear();
        push_value(&mut bound, upper);
        bucket_line(out, name, labels, &bound, value_of(count));
    }
    bucket_line(out, name, labels, "+Inf", value_of(value.count));
    let _ = write!(out, "{name}_sum");
    write_labels(out, labels, None);
    out.push(' ');
    push_value(out, value.sum);
    let _ = write!(out, "\n{name}_count");
    write_labels(out, labels, None);
    let _ = writeln!(out, " {}", value.count);
}

/// A count as a sample value; counts past 2^53 lose precision, as they do
/// in Prometheus itself.
#[allow(clippy::cast_precision_loss)]
fn value_of(count: u64) -> f64 {
    count as f64
}

fn bucket_line(out: &mut String, name: &str, labels: &[(&str, &str)], le: &str, count: f64) {
    let _ = write!(out, "{name}_bucket");
    write_labels(out, labels, Some(le));
    out.push(' ');
    push_value(out, count);
    out.push('\n');
}

/// Writes `{a="1",b="2"}`, with `le` last when given; nothing when there
/// are no labels.
fn write_labels(out: &mut String, labels: &[(&str, &str)], le: Option<&str>) {
    if labels.is_empty() && le.is_none() {
        return;
    }
    out.push('{');
    let le = le.map(|le| ("le", le));
    for (index, (name, value)) in labels.iter().copied().chain(le).enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(name);
        out.push_str("=\"");
        for character in value.chars() {
            match character {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                character => out.push(character),
            }
        }
        out.push('"');
    }
    out.push('}');
}

/// Writes a sample value: Go's float syntax, which Prometheus parses
/// (`+Inf`, `-Inf`, `NaN`, integers without a fraction).
fn push_value(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str("NaN");
    } else if value == f64::INFINITY {
        out.push_str("+Inf");
    } else if value == f64::NEG_INFINITY {
        out.push_str("-Inf");
    } else {
        let _ = write!(out, "{value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_values_and_help_are_escaped() {
        let mut out = String::new();
        header(&mut out, "rda_x", MetricKind::Gauge, " a \\ b\nc ");
        sample(&mut out, "rda_x", &[("a", "q\"\\\n"), ("b", "")], -0.5);
        sample(&mut out, "rda_x", &[], f64::INFINITY);
        assert_eq!(
            out,
            "# HELP rda_x a \\\\ b\\nc\n# TYPE rda_x gauge\n\
             rda_x{a=\"q\\\"\\\\\\n\",b=\"\"} -0.5\nrda_x +Inf\n"
        );
    }

    #[test]
    fn histograms_write_cumulative_buckets_sum_and_count() {
        let histogram = super::super::Histogram::new(&[0.5, 1.0]);
        histogram.observe(0.25);
        histogram.observe(3.0);
        let mut out = String::new();
        super::histogram(&mut out, "rda_h", &[("shard", "0")], &histogram.snapshot());
        assert_eq!(
            out,
            "rda_h_bucket{shard=\"0\",le=\"0.5\"} 1\n\
             rda_h_bucket{shard=\"0\",le=\"1\"} 1\n\
             rda_h_bucket{shard=\"0\",le=\"+Inf\"} 2\n\
             rda_h_sum{shard=\"0\"} 3.25\n\
             rda_h_count{shard=\"0\"} 2\n"
        );
    }
}
