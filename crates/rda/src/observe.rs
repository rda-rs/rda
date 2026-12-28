//! Reporting the metrics of handlers, interactions, jobs and tasks.
//!
//! Each of them holds the run's REST client, and the bot client attaches
//! its metrics registry to that client when it starts (see
//! `Http::attach_metrics`), so the sink is reached through it. Without a
//! sink nothing is recorded.

use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_http::client::Http;

use crate::error::{Error, ErrorKind};
use crate::interaction::InteractionKind;

/// The sink of `http`, if it has one.
fn sink(http: &Http) -> Option<&dyn MetricsSink> {
    http.metrics().map(|sink| &**sink)
}

/// The sink of the OTLP export `telemetry::init_with` set up, for a bot
/// built without a sink of its own.
#[cfg_attr(not(any(feature = "gateway", feature = "http-mode")), allow(dead_code))]
pub(crate) fn telemetry_sink() -> Option<std::sync::Arc<dyn MetricsSink>> {
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    if let Some(sink) = crate::telemetry::meter_sink() {
        return Some(std::sync::Arc::new(sink));
    }
    None
}

/// The `kind` label of an interaction.
pub(crate) fn interaction_kind(kind: InteractionKind) -> &'static str {
    match kind {
        InteractionKind::Command => "command",
        InteractionKind::Component => "component",
        InteractionKind::ModalSubmit => "modal_submit",
        InteractionKind::Autocomplete => "autocomplete",
    }
}

/// A handler (named `handler`: a command, a component or modal prefix,
/// or an event name) returned `error`.
pub(crate) fn handler_error(http: &Http, handler: &str, error: &Error) {
    if let Some(sink) = sink(http) {
        sink.increment(metrics::HANDLER_ERRORS_TOTAL, &[handler, error.code()]);
    }
}

/// A handler panicked.
pub(crate) fn handler_panic(http: &Http, handler: &str) {
    if let Some(sink) = sink(http) {
        sink.increment(metrics::HANDLER_PANICS_TOTAL, &[handler]);
    }
}

/// The panic breaker of a handler opened (`open`) or closed again.
pub(crate) fn handler_circuit(http: &Http, handler: &str, open: bool) {
    if let Some(sink) = sink(http) {
        sink.set(
            metrics::HANDLER_CIRCUIT_OPEN,
            &[handler],
            f64::from(u8::from(open)),
        );
    }
}

/// A handler ran for `took`.
pub(crate) fn handler_duration(http: &Http, handler: &str, took: Duration) {
    if let Some(sink) = sink(http) {
        sink.observe_duration(metrics::HANDLER_DURATION_SECONDS, &[handler], took);
    }
}

/// An edit RDA wanted to make to a message of its own (to remove the
/// buttons of something that ended) failed with `error` and is left out.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) fn edit_skipped(http: &Http, error: &Error) {
    let reason = if matches!(error.kind(), ErrorKind::InteractionExpired) {
        "token_expired"
    } else if error.is_not_found() {
        "message_gone"
    } else {
        "failed"
    };
    count_with(http, metrics::EDITS_SKIPPED_TOTAL, &[reason]);
}

/// Increments the counter `name` without labels.
pub(crate) fn count(http: &Http, name: &'static str) {
    if let Some(sink) = sink(http) {
        sink.increment(name, &[]);
    }
}

/// Increments the counter `name` with `labels`.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) fn count_with(http: &Http, name: &'static str, labels: &[&str]) {
    if let Some(sink) = sink(http) {
        sink.increment(name, labels);
    }
}

/// Records `took` in the histogram `name` with `labels`.
pub(crate) fn duration(http: &Http, name: &'static str, labels: &[&str], took: Duration) {
    if let Some(sink) = sink(http) {
        sink.observe_duration(name, labels, took);
    }
}
