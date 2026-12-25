//! Running futures behind a panic boundary.

use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::Pin;
use std::task::{Context, Poll};

use rda_base::rt::BoxFuture;

/// Polls a future inside `catch_unwind`; `Err` if it panicked.
pub(crate) struct CatchUnwind<T = ()>(pub(crate) BoxFuture<'static, T>);

/// The future that `call` returns, or, when `call` panicked, one that
/// panics once it is polled: for a caller that has to get a future, and
/// polls it behind [`CatchUnwind`].
#[cfg_attr(not(feature = "framework"), allow(dead_code))]
pub(crate) fn late_panic<T: 'static>(
    call: impl FnOnce() -> BoxFuture<'static, T>,
) -> BoxFuture<'static, T> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(future) => future,
        // The panic hook has reported it already; this does not run it
        // again.
        Err(panic) => Box::pin(async move { resume_unwind(panic) }),
    }
}

impl<T> Future for CatchUnwind<T> {
    type Output = Result<T, ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_caught(&mut self.0, cx).map_err(drop)
    }
}

/// [`CatchUnwind`] that keeps what the panic said, for the log.
pub(crate) struct CatchPanic<T = ()>(pub(crate) BoxFuture<'static, T>);

impl<T: 'static> CatchPanic<T> {
    /// Polls the future that `call` returns. A panic of `call` itself, so
    /// before there is a future, counts as one of the future.
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn call(call: impl FnOnce() -> BoxFuture<'static, T>) -> Self {
        Self(late_panic(call))
    }
}

impl<T> Future for CatchPanic<T> {
    type Output = Result<T, PanicText>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_caught(&mut self.0, cx).map_err(|payload| PanicText::of(&*payload))
    }
}

fn poll_caught<T>(
    future: &mut BoxFuture<'static, T>,
    cx: &mut Context<'_>,
) -> Poll<Result<T, Box<dyn Any + Send>>> {
    match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
        Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
        Ok(Poll::Pending) => Poll::Pending,
        Err(payload) => Poll::Ready(Err(payload)),
    }
}

/// What a panic said. Displays as `: {message}`, to follow a sentence that
/// says what panicked, or as nothing for a panic without text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanicText(Option<String>);

impl PanicText {
    /// The most characters kept: a panic can print whole values.
    const MAX_CHARS: usize = 500;

    fn of(payload: &(dyn Any + Send)) -> Self {
        let text = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied());
        Self(text.map(|text| text.chars().take(Self::MAX_CHARS).collect()))
    }
}

impl std::fmt::Display for PanicText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(text) => write!(f, ": {text}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_keeps_its_text() {
        let text = |payload: Box<dyn Any + Send>| PanicText::of(&*payload).to_string();
        assert_eq!(text(Box::new("no row")), ": no row");
        assert_eq!(text(Box::new("x".repeat(600))).len(), 2 + 500);
        assert_eq!(text(Box::new(7)), "");
    }
}
