//! The spans of a job: a short `job.enqueue` span where it is saved, and a
//! `job.run` span for every run, a trace of its own that links back to the
//! enqueue span (see [`crate::traces`]).
//!
//! The enqueue span has the OpenTelemetry kind `producer` (the messaging
//! conventions' kind for sending a message to a queue) and is a child of
//! the work that enqueues; its context is the one saved with the job. It
//! records the job's type (`name`), the `queue`, the kind of store
//! (`store`), the trace ID (`trace_id`) and, once the store answered,
//! the job's ID (`job`) and the `outcome`: `created`, `existing` (a job
//! with the same unique key was already waiting) or `failed`, which also
//! sets the span status `ERROR`.
//!
//! The span is a root with the OpenTelemetry kind `consumer` (the
//! messaging conventions' kind for processing a message from a queue). It
//! records the job's type (`name`), ID (`job`), attempt, queue, the kind
//! of store it came from (`store`), the trace ID of the run
//! (`trace_id`) and of the enqueuer (`linked_trace_id`, empty when the
//! job was saved without one), and once the run is over its `outcome`;
//! a run that failed also gets the span status `ERROR`.

use rda_base::trace::TraceContext;
use rda_store::queue::{ClaimedJob, Enqueued};
use tracing::field::Empty;

use super::settle::Write;
use crate::error::Result;

/// Starts the span of saving a job of type `name` to a store of kind
/// `store`, and the trace context of the enqueue: a child of the current
/// one (or a new root outside any trace), to be saved with the job so its
/// runs link to this span.
pub(super) fn enqueue_span(
    name: &'static str,
    store: &'static str,
) -> (tracing::Span, TraceContext) {
    let span = tracing::info_span!(
        "job.enqueue",
        otel.kind = "producer",
        name = name,
        queue = Empty,
        store = store,
        job = Empty,
        outcome = Empty,
        otel.status_code = Empty,
        trace_id = Empty,
    );
    let trace = crate::traces::begin(&span, rda_base::trace::current());
    (span, trace)
}

/// Records on the enqueue `span` the store queue the job goes to.
pub(super) fn record_queue(span: &tracing::Span, queue: &str) {
    span.record("queue", super::queues::job_queue(queue));
}

/// Records on the enqueue `span` how saving the job ended.
pub(super) fn record_enqueued(span: &tracing::Span, enqueued: &Result<Enqueued>) {
    let outcome = match enqueued {
        Ok(enqueued) => {
            span.record("job", enqueued.id().0);
            match enqueued {
                Enqueued::Existing(_) => "existing",
                Enqueued::Replaced { .. } => "replaced",
                _ => "created",
            }
        }
        Err(_) => "failed",
    };
    record(span, outcome, enqueued.is_err());
}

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
