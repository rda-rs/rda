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
use self::otel::adopt;

#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
mod otel {
    use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId};
    use rda_base::trace::TraceContext;
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;

    /// Makes `parent` the OpenTelemetry parent of `span` and returns the
    /// span's own context, when an OpenTelemetry layer records the span;
    /// `None` otherwise (no layer installed, or the span filtered out).
    pub(super) fn adopt(
        span: &tracing::Span,
        parent: Option<TraceContext>,
    ) -> Option<TraceContext> {
        if span.is_disabled() {
            return None;
        }
        if let Some(parent) = parent {
            let remote = SpanContext::new(
                TraceId::from(parent.trace_id()),
                SpanId::from(parent.span_id()),
                TraceFlags::new(u8::from(parent.is_sampled())),
                true,
                opentelemetry::trace::TraceState::default(),
            );
            // Fails only when no OpenTelemetry layer records the span.
            let _ = span.set_parent(opentelemetry::Context::new().with_remote_span_context(remote));
        }
        let context = span.context();
        let own = context.span().span_context().clone();
        if !own.is_valid() {
            return None;
        }
        TraceContext::new(
            u128::from_be_bytes(own.trace_id().to_bytes()),
            u64::from_be_bytes(own.span_id().to_bytes()),
            own.is_sampled(),
        )
    }
}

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

    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    #[test]
    fn exported_spans_continue_the_carried_trace() {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
        use tracing_subscriber::layer::SubscriberExt as _;

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
        let parent = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .unwrap();
        let (child, root) = tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("work", trace_id = tracing::field::Empty);
            let child = begin(&span, Some(parent));
            let other = tracing::info_span!("work", trace_id = tracing::field::Empty);
            (child, begin(&other, None))
        });
        let spans = exporter.get_finished_spans().unwrap();
        assert_eq!(spans.len(), 2);
        let exported = |context: TraceContext| {
            spans
                .iter()
                .find(|span| {
                    u64::from_be_bytes(span.span_context.span_id().to_bytes()) == context.span_id()
                })
                .expect("the context is the exported span's")
        };
        let continued = exported(child);
        assert_eq!(
            u128::from_be_bytes(continued.span_context.trace_id().to_bytes()),
            parent.trace_id()
        );
        assert_eq!(
            u64::from_be_bytes(continued.parent_span_id.to_bytes()),
            parent.span_id()
        );
        assert!(continued.parent_span_is_remote);
        let started = exported(root);
        assert_ne!(
            u128::from_be_bytes(started.span_context.trace_id().to_bytes()),
            parent.trace_id()
        );
    }
}
