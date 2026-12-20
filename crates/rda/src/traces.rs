//! Starting the trace of one unit of work: an event's dispatch or an
//! interaction's handler.
//!
//! The work gets a [`TraceContext`]: a child of the context its source
//! carried (an event from a broker), or a new root. With OpenTelemetry
//! export (`otel-033`) it is the context of the work's OpenTelemetry
//! span, whose parent becomes the carried context, so the IDs in log
//! lines, error references and exported spans agree. The context is
//! recorded on the span as `trace_id` and made current while the work
//! runs (see [`rda_base::trace`]), which gives errors their correlation
//! ID and REST requests to a REST proxy their `traceparent`.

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
    }
}
