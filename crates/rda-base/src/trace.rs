//! W3C trace context: the IDs that tie together the work done for one
//! event across processes.
//!
//! A bot split over several processes handles one Discord event in many
//! places: the gateway proxy receives it, a broker carries it, a worker
//! runs its handler, and the handler's REST calls go through the REST
//! proxy. A [`TraceContext`] names that whole trip: a 128-bit trace ID
//! shared by every step, the 64-bit ID of the current step (span) and a
//! sampled flag. It travels between processes as a W3C
//! [`traceparent`](https://www.w3.org/TR/trace-context/#traceparent-header)
//! value such as `00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01`
//! (in the event envelope, in broker message headers and in the REST
//! proxy's request headers), so OpenTelemetry and any other tracing system
//! that speaks W3C trace context can join the steps up.
//!
//! The trace ID also gives the short **correlation ID** of an error
//! ([`TraceContext::correlation_id`]): the first six hex digits of the
//! trace ID, shown to the user next to an internal error and written to
//! the log line of the same error.
//!
//! # The current trace
//!
//! Work for one event runs inside [`TraceContext::scope`], which makes
//! the context [`current`] while the work runs (on whichever thread polls
//! it), so code deep inside it (a REST call, an error reply) can read it
//! without passing it along. This works on every executor and needs no
//! tracing subscriber; it is independent of whether OpenTelemetry is used.
//!
//! ```
//! use rda_base::trace::{self, TraceContext};
//!
//! let header = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
//! let context = TraceContext::from_traceparent(header).unwrap();
//! assert_eq!(context.correlation_id(), "4bf92f");
//! assert_eq!(context.to_string(), header);
//!
//! assert_eq!(trace::current(), None);
//! trace::with_current(context, || {
//!     assert_eq!(trace::current(), Some(context));
//! });
//! ```

use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::future::Future;
use std::hash::BuildHasher;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::task::{Context, Poll};

/// The name of the W3C trace context header (and of the field that holds
/// the same value elsewhere, such as in broker message headers).
pub const TRACEPARENT: &str = "traceparent";

/// The trace flags bit that says the trace is sampled (recorded).
const SAMPLED: u8 = 0x01;

/// A W3C trace context: trace ID, current span ID and trace flags.
///
/// Both IDs are never zero; the constructors refuse zero IDs, as the W3C
/// format does. See the [module documentation](self) for how it is used.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceContext {
    // The trace ID's high and low halves: two `u64`s keep the type 8-byte
    // aligned (a `u128` would double its size inside event envelopes),
    // and the non-zero span ID lets `Option<TraceContext>` take no space
    // of its own.
    trace_id: [u64; 2],
    span_id: NonZeroU64,
    flags: u8,
}

impl TraceContext {
    /// A context with `trace_id` and `span_id`, sampled or not; `None`
    /// when either ID is zero (the W3C format's invalid value).
    pub fn new(trace_id: u128, span_id: u64, sampled: bool) -> Option<Self> {
        Self::from_parts(trace_id, span_id, if sampled { SAMPLED } else { 0 })
    }

    /// A context from its parts; `None` when an ID is zero.
    fn from_parts(trace_id: u128, span_id: u64, flags: u8) -> Option<Self> {
        if trace_id == 0 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)] // the halves, on purpose
        Some(Self {
            trace_id: [(trace_id >> 64) as u64, trace_id as u64],
            span_id: NonZeroU64::new(span_id)?,
            flags,
        })
    }

    /// A new sampled trace with random IDs: the root of the work for an
    /// event that arrived without a trace context.
    ///
    /// The IDs come from the standard library's per-process random hash
    /// keys: unique enough to tell traces apart, but not suitable as
    /// secrets. On targets without a random source (such as
    /// `wasm32-unknown-unknown`) the keys are fixed, so the IDs are unique
    /// within one process only.
    pub fn new_root() -> Self {
        Self {
            trace_id: [random_id().get(), random_id().get()],
            span_id: random_id(),
            flags: SAMPLED,
        }
    }

    /// A context in the same trace for a new span below this one, with a
    /// random span ID and the same flags.
    pub fn new_child(&self) -> Self {
        Self {
            span_id: random_id(),
            ..*self
        }
    }

    /// Parses a W3C `traceparent` value:
    /// `{version}-{trace-id}-{parent-id}-{trace-flags}`, lowercase hex.
    ///
    /// Version `00` must be exactly that long. A later version is
    /// accepted as long as it starts with the same four fields (anything
    /// after them, separated by `-`, is ignored), as the specification
    /// asks; version `ff` is invalid. Returns `None` for anything else,
    /// including zero IDs, so a malformed header from outside simply
    /// starts a new trace.
    // W3C Trace Context, section 3.2 "Traceparent Header" and 4.3
    // "Versioning of traceparent".
    pub fn from_traceparent(value: &str) -> Option<Self> {
        let value = value.trim_matches([' ', '\t']);
        let bytes = value.as_bytes();
        if bytes.len() < 55 {
            return None;
        }
        let version = hex_field(value.get(0..2)?)?;
        if version == 0xff || (version == 0 && bytes.len() != 55) {
            return None;
        }
        if bytes.len() > 55 && bytes.get(55) != Some(&b'-') {
            return None;
        }
        if bytes.get(2) != Some(&b'-')
            || bytes.get(35) != Some(&b'-')
            || bytes.get(52) != Some(&b'-')
        {
            return None;
        }
        let trace_id = hex_field(value.get(3..35)?)?;
        let span_id = u64::try_from(hex_field(value.get(36..52)?)?).ok()?;
        let flags = u8::try_from(hex_field(value.get(53..55)?)?).ok()?;
        // Only the sampled bit is defined; the others are not passed on.
        Self::from_parts(trace_id, span_id, flags & SAMPLED)
    }

    /// The `traceparent` value (version `00`) for this context; the same
    /// text as [`Display`](fmt::Display).
    pub fn traceparent(&self) -> String {
        self.to_string()
    }

    /// The 128-bit trace ID shared by every span of the trace.
    pub fn trace_id(&self) -> u128 {
        (u128::from(self.trace_id[0]) << 64) | u128::from(self.trace_id[1])
    }

    /// The 64-bit ID of the current span.
    pub fn span_id(&self) -> u64 {
        self.span_id.get()
    }

    /// Whether the trace is sampled: whether a tracing system records it.
    pub fn is_sampled(&self) -> bool {
        self.flags & SAMPLED != 0
    }

    /// A context in the same trace for a new span `span_id` below this
    /// one, with the same flags; `None` when `span_id` is zero.
    pub fn child(&self, span_id: u64) -> Option<Self> {
        Self::from_parts(self.trace_id(), span_id, self.flags)
    }

    /// The trace ID's first six hex digits: the correlation ID shown to a
    /// user next to an internal error and written to the error's log
    /// line, so the two can be matched.
    pub fn correlation_id(&self) -> String {
        format!("{:06x}", self.trace_id[0] >> 40)
    }

    /// Runs `future` with this context [current] whenever it is
    /// polled, and the previous one restored in between.
    ///
    /// Nested scopes work as expected: the innermost context is current.
    pub fn scope<F: Future>(self, future: F) -> Traced<F> {
        Traced {
            future: Box::pin(future),
            context: self,
        }
    }
}

/// A random, non-zero 64-bit ID: every `RandomState` gets fresh keys, so
/// hashing the same value with a new one gives a new number.
fn random_id() -> NonZeroU64 {
    NonZeroU64::new(RandomState::new().hash_one(0x5ca1_ab1e_u64)).unwrap_or(NonZeroU64::MIN)
}

/// Parses a field of lowercase hex digits (uppercase is invalid in a
/// `traceparent`).
fn hex_field(field: &str) -> Option<u128> {
    if field.is_empty()
        || field.len() > 32
        || !field
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    u128::from_str_radix(field, 16).ok()
}

impl fmt::Display for TraceContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "00-{:032x}-{:016x}-{:02x}",
            self.trace_id(),
            self.span_id,
            self.flags
        )
    }
}

impl fmt::Debug for TraceContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TraceContext")
            .field(&format_args!("{self}"))
            .finish()
    }
}

thread_local! {
    /// The context of the work being polled on this thread.
    static CURRENT: Cell<Option<TraceContext>> = const { Cell::new(None) };
}

/// The trace context of the work running now: the one of the innermost
/// [`TraceContext::scope`] or [`with_current`] around the caller, or
/// `None` outside any.
pub fn current() -> Option<TraceContext> {
    CURRENT.with(Cell::get)
}

/// Runs `work` with `context` [current], then restores the
/// previous one (also when `work` panics).
pub fn with_current<R>(context: TraceContext, work: impl FnOnce() -> R) -> R {
    let _restore = Restore(CURRENT.with(|current| current.replace(Some(context))));
    work()
}

/// Puts the previous context back when dropped.
struct Restore(Option<TraceContext>);

impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.0));
    }
}

/// A future that runs with a trace context current: see
/// [`TraceContext::scope`].
#[must_use = "futures do nothing unless polled"]
pub struct Traced<F> {
    future: Pin<Box<F>>,
    context: TraceContext,
}

impl<F> Traced<F> {
    /// The context the future runs with.
    pub fn context(&self) -> TraceContext {
        self.context
    }
}

impl<F> fmt::Debug for Traced<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Traced")
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

impl<F: Future> Future for Traced<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        with_current(this.context, || this.future.as_mut().poll(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::*;

    const HEADER: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[test]
    fn traceparent_round_trips() {
        let context = TraceContext::from_traceparent(HEADER).unwrap();
        assert_eq!(
            context.trace_id(),
            0x4bf9_2f35_77b3_4da6_a3ce_929d_0e0e_4736
        );
        assert_eq!(context.span_id(), 0x00f0_67aa_0ba9_02b7);
        assert!(context.is_sampled());
        assert_eq!(context.traceparent(), HEADER);
        assert_eq!(context.correlation_id(), "4bf92f");
        let unsampled = TraceContext::new(1, 2, false).unwrap();
        assert_eq!(
            unsampled.to_string(),
            "00-00000000000000000000000000000001-0000000000000002-00"
        );
        assert_eq!(unsampled.correlation_id(), "000000");
        assert_eq!(
            TraceContext::from_traceparent(&unsampled.to_string()),
            Some(unsampled)
        );
    }

    #[test]
    fn malformed_values_are_refused() {
        for value in [
            "",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e473g-00f067aa0ba902b7-01",
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01x",
        ] {
            assert_eq!(TraceContext::from_traceparent(value), None, "{value}");
        }
        assert_eq!(TraceContext::new(0, 1, true), None);
        assert_eq!(TraceContext::new(1, 0, true), None);
    }

    #[test]
    fn later_versions_keep_the_known_fields() {
        let context = TraceContext::from_traceparent(
            "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03-future",
        )
        .unwrap();
        assert_eq!(context.span_id(), 0x00f0_67aa_0ba9_02b7);
        // Unknown flag bits are dropped; the result is a version 00 value.
        assert_eq!(context.traceparent(), HEADER);
    }

    #[test]
    fn the_context_is_compact() {
        assert_eq!(size_of::<TraceContext>(), 32);
        assert_eq!(size_of::<Option<TraceContext>>(), 32);
    }

    #[test]
    fn new_roots_and_children_have_fresh_ids() {
        let first = TraceContext::new_root();
        let second = TraceContext::new_root();
        assert_ne!(first.trace_id(), second.trace_id());
        assert!(first.is_sampled());
        let child = first.new_child();
        assert_eq!(child.trace_id(), first.trace_id());
        assert_ne!(child.span_id(), first.span_id());
        assert_ne!(child.span_id(), 0);
        assert_eq!(
            TraceContext::from_traceparent(&child.traceparent()),
            Some(child)
        );
    }

    #[test]
    fn a_child_shares_the_trace() {
        let parent = TraceContext::from_traceparent(HEADER).unwrap();
        let child = parent.child(7).unwrap();
        assert_eq!(child.trace_id(), parent.trace_id());
        assert_eq!(child.span_id(), 7);
        assert!(child.is_sampled());
        assert_eq!(parent.child(0), None);
    }

    #[test]
    fn scopes_set_the_current_context_while_polled() {
        let outer = TraceContext::new(1, 1, true).unwrap();
        let inner = TraceContext::new(2, 2, true).unwrap();
        let future = outer.scope(async move {
            assert_eq!(current(), Some(outer));
            inner.scope(async move { current() }).await
        });
        let mut future = std::pin::pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Some(inner)));
        assert_eq!(current(), None, "restored after the poll");
    }

    #[test]
    fn with_current_restores_after_a_panic() {
        let context = TraceContext::new(3, 3, false).unwrap();
        let result = std::panic::catch_unwind(|| with_current(context, || panic!("boom")));
        assert!(result.is_err());
        assert_eq!(current(), None);
    }
}
