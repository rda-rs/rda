//! Waiting for whichever of two futures finishes first.
//!
//! Apart from the other primitives of `sync`, because the
//! OAuth2 manager needs it without the framework and without the crates its
//! locks come from.

use std::future::Future;
use std::pin::pin;
use std::task::Poll;

/// Which of two futures finished first; see [`first`].
#[derive(Debug)]
pub(crate) enum Either<A, B> {
    /// The first future.
    Left(A),
    /// The second future.
    Right(B),
}

/// Runs `left` and `right` together until one finishes, then drops the
/// other. `left` is polled first, so it wins when both are ready.
pub(crate) async fn first<A: Future, B: Future>(left: A, right: B) -> Either<A::Output, B::Output> {
    let mut left = pin!(left);
    let mut right = pin!(right);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(value) = left.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(value));
        }
        right.as_mut().poll(cx).map(Either::Right)
    })
    .await
}
