//! The `job.run` span: one per run of a job, a trace of its own that links
//! back to the work that enqueued the job (see [`crate::traces`]).
//!
//! The span is a root with the OpenTelemetry kind `consumer` (the
//! messaging conventions' kind for processing a message from a queue). It
//! records the job's type (`name`), ID (`job`), attempt, queue, the kind
//! of store it came from (`store`), the trace ID of the run
//! (`trace_id`) and of the enqueuer (`linked_trace_id`, empty when the
//! job was saved without one), and once the run is over its `outcome`;
//! a run that failed also gets the span status `ERROR`.

use rda_base::trace::TraceContext;
use rda_store::queue::ClaimedJob;
use tracing::field::Empty;

use super::settle::Write;

/// Starts the span of a run of `claim`, a job of type `name` from a store
/// of kind `store`, and the trace context the run works in.
pub(super) fn run_span(
    claim: &ClaimedJob,
    name: &'static str,
    store: &'static str,
) -> (tracing::Span, TraceContext) {
    let linked = claim.trace.map(crate::traces::trace_id);
    let span = tracing::info_span!(
        parent: None,
        "job.run",
        otel.kind = "consumer",
        name = name,
        job = claim.id.0,
        attempt = claim.attempt,
        queue = super::queues::job_queue(&claim.queue),
        store = store,
        outcome = Empty,
        otel.status_code = Empty,
        trace_id = Empty,
        linked_trace_id = linked.as_deref(),
    );
    let trace = crate::traces::begin_linked(&span, claim.trace);
    (span, trace)
}

/// Records on `span` how the run ended, from what is written for it.
pub(super) fn record_write(span: &tracing::Span, write: &Write) {
    let (outcome, failed) = match write {
        Write::Complete => ("completed", false),
        Write::Expire => ("expired", false),
        Write::Release(_) => ("released", false),
        Write::Fail(..) => ("retry", true),
        Write::Note(..) => ("snoozed", false),
        Write::Bury(..) => ("dead", true),
    };
    record(span, outcome, failed);
}

/// Records `outcome` on `span`, with the status `ERROR` when `failed`.
pub(super) fn record(span: &tracing::Span, outcome: &'static str, failed: bool) {
    span.record("outcome", outcome);
    if failed {
        span.record("otel.status_code", "ERROR");
    }
}
