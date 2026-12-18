//! The default request priority of a task: [`Priority::scope`] and
//! [`Priority::current`].
//!
//! The priority lives in a thread-local slot that only holds a value while
//! a [`PriorityScope`] polls the future it wraps; between polls the slot
//! holds whatever the surrounding code set, so the value follows the task
//! across threads and executors without any runtime support.

use std::cell::Cell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use super::Priority;

std::thread_local! {
    /// The priority of the innermost scope being polled on this thread.
    static CURRENT: Cell<Option<Priority>> = const { Cell::new(None) };
}

/// Puts `priority` in the slot for as long as it lives and restores the
/// previous value when dropped, also when the wrapped poll panics.
struct Restore(Option<Priority>);

impl Restore {
    fn set(priority: Priority) -> Self {
        Self(CURRENT.with(|current| current.replace(Some(priority))))
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.0));
    }
}

impl Priority {
    /// Runs `future` with `self` as the default priority of every request
    /// it sends: a request without its own
    /// [`priority`](crate::request::Request::priority) goes with this one
    /// instead of [`Realtime`](Self::Realtime).
    ///
    /// Use it to mark a whole piece of work at once, such as a background
    /// sync or an import, rather than setting the priority on each request.
    /// Scopes nest; the innermost one wins. The scope covers only the
    /// future itself: a task it spawns does not inherit it unless the
    /// spawner carries it over (the contexts of the `rda` crate do, with
    /// their `spawn`), so wrap such a task in its own scope.
    ///
    /// Requests on interaction-token routes keep
    /// [`Interaction`](Self::Interaction) inside any scope: a user is
    /// waiting on their deadline. An explicit
    /// [`Request::priority`](crate::request::Request::priority) always
    /// wins over the scope.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::client::Priority;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let inside = Priority::Background
    ///     .scope(async { Priority::current() })
    ///     .await;
    /// assert_eq!(inside, Some(Priority::Background));
    /// assert_eq!(Priority::current(), None);
    /// # }
    /// ```
    pub fn scope<F: Future>(self, future: F) -> PriorityScope<F> {
        PriorityScope {
            priority: self,
            future: Box::pin(future),
        }
    }

    /// The default priority set by the innermost [`scope`](Self::scope)
    /// the calling code runs in, or `None` outside of any.
    pub fn current() -> Option<Self> {
        CURRENT.with(Cell::get)
    }
}

/// A future that runs another with a default request priority; see
/// [`Priority::scope`].
#[must_use = "futures do nothing unless polled"]
pub struct PriorityScope<F> {
    priority: Priority,
    // Boxed so the wrapper can poll it without a pin projection.
    future: Pin<Box<F>>,
}

impl<F> PriorityScope<F> {
    /// The priority the wrapped future runs with.
    pub fn priority(&self) -> Priority {
        self.priority
    }
}

impl<F: Future> Future for PriorityScope<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let _restore = Restore::set(self.priority);
        self.future.as_mut().poll(cx)
    }
}

impl<F> fmt::Debug for PriorityScope<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PriorityScope")
            .field("priority", &self.priority)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::task::Waker;

    use super::*;

    fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
        let mut future = std::pin::pin!(future);
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn scopes_nest_and_restore_the_outer_priority() {
        let outer = Priority::Background.scope(async {
            let inner = Priority::Bulk.scope(async { Priority::current() }).await;
            (inner, Priority::current())
        });
        assert_eq!(
            poll_once(outer),
            Poll::Ready((Some(Priority::Bulk), Some(Priority::Background)))
        );
        assert_eq!(Priority::current(), None);
    }

    #[test]
    fn the_priority_is_only_set_while_the_scope_is_polled() {
        let mut yielded = false;
        let scope = Priority::Background.scope(std::future::poll_fn(move |cx| {
            if yielded {
                Poll::Ready(Priority::current())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }));
        let mut scope = std::pin::pin!(scope);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(scope.as_mut().poll(&mut cx).is_pending());
        assert_eq!(Priority::current(), None, "nothing leaks between polls");
        assert_eq!(
            scope.as_mut().poll(&mut cx),
            Poll::Ready(Some(Priority::Background))
        );
    }

    #[test]
    fn a_panicking_poll_restores_the_slot() {
        let result = catch_unwind(AssertUnwindSafe(|| {
            poll_once(Priority::Bulk.scope(async { panic!("a bug in the task") }))
        }));
        assert!(result.is_err());
        assert_eq!(Priority::current(), None);
    }
}
