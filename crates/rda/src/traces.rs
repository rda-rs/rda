//! Starting the trace of one unit of work: an event's dispatch, an
//! interaction's handler, a job's run or a task's run.
//!
//! The work gets a [`TraceContext`]: a child of the context its source
//! carried (an event from a broker), or a new root. With OpenTelemetry
//! export (`otel-033`) it is the context of the work's OpenTelemetry
//! span, whose parent becomes the carried context, so the IDs in log
//! lines, error references and exported spans agree. The context is
//! recorded on the span as `trace_id` and made current while the work
//! runs (see [`rda_base::trace`]), which gives errors their correlation
//! ID and REST requests to a REST proxy their `traceparent`.
//!
//! Deferred work (a job run, which may start long after it was enqueued,
//! be retried, and run in another process) does not continue the trace
//! of the work that asked for it: it starts a trace of its own with a
//! *link* to that work ([`begin_linked`]), as the OpenTelemetry
//! conventions for messaging recommend. The work that asks is a short
//! span of the kind `producer` (`job.enqueue`) in the enqueuer's trace,
//! whose context is saved with the job, so the link of every run points
//! at it. Each attempt is then its own trace, short and complete, and a
//! backend still leads from it to the enqueue and the enqueuer and back.

use rda_base::trace::TraceContext;

/// The context of the work `span` covers, below `parent` if there is one,
/// recorded on `span` (which declares an empty `trace_id` field).
pub(crate) fn begin(span: &tracing::Span, parent: Option<TraceContext>) -> TraceContext {
    let context = adopt(span, parent).unwrap_or_else(|| match parent {
        Some(parent) => parent.new_child(),
        None => TraceContext::new_root(),
    });
    span.record(
        "trace_id",
        tracing::field::display(format_args!("{:032x}", context.trace_id())),
    );
    context
}

/// The context of deferred work `span` covers: a new trace, linked to
/// `link` (the context of the work that asked for it) when there is one,
/// recorded on `span` (which declares an empty `trace_id` field). Create
/// `span` without a parent (`parent: None`), so it is a root.
// Used by jobs and flows, which need `gateway` (or `worker-09` on wasm32).
#[cfg_attr(
    not(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    )),
    allow(dead_code)
)]
pub(crate) fn begin_linked(span: &tracing::Span, link: Option<TraceContext>) -> TraceContext {
    if let Some(link) = link {
        self::link(span, link);
    }
    begin(span, None)
}

/// `trace`'s trace ID as the 32 hex digits logs and spans record.
// Used by jobs and flows, which need `gateway` (or `worker-09` on wasm32).
#[cfg_attr(
    not(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    )),
    allow(dead_code)
)]
pub(crate) fn trace_id(trace: TraceContext) -> String {
    format!("{:032x}", trace.trace_id())
}

/// Links `span` to `link`, the context of other work it follows from;
/// call it before `span` is first entered. Without OpenTelemetry export
/// there are no links: spans that call it name the linked trace in a
/// `linked_trace_id` field instead, which log lines show.
// Used by jobs and flows, which need `gateway` (or `worker-09` on wasm32).
#[cfg_attr(
    not(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    )),
    allow(dead_code)
)]
#[cfg(not(all(feature = "otel-033", not(target_arch = "wasm32"))))]
pub(crate) fn link(_span: &tracing::Span, _link: TraceContext) {}

#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
#[cfg_attr(not(feature = "gateway"), allow(unused_imports))]
pub(crate) use rda_http::otlp::link_span as link;

/// Without OpenTelemetry export no span has a context of its own.
#[cfg(not(all(feature = "otel-033", not(target_arch = "wasm32"))))]
fn adopt(_span: &tracing::Span, _parent: Option<TraceContext>) -> Option<TraceContext> {
    None
}

#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
use rda_http::otlp::adopt_span as adopt;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_continues_its_parent_or_starts_a_root() {
        let span = tracing::info_span!("work", trace_id = tracing::field::Empty);
        let parent = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        let child = begin(&span, Some(parent));
        assert_eq!(child.trace_id(), parent.trace_id());
        assert_ne!(child.span_id(), parent.span_id());
        let root = begin(&span, None);
        assert_ne!(root.trace_id(), parent.trace_id());
        let linked = begin_linked(&span, Some(parent));
        assert_ne!(linked.trace_id(), parent.trace_id(), "a trace of its own");
        assert_eq!(trace_id(parent), "0af7651916cd43dd8448eb211c80319c");
    }
}
