//! Interactions: answering them through a [`Responder`].
//!
//! A [`Responder`] owns the answer to one interaction. It knows what was
//! sent already and turns each call into the request Discord accepts in
//! that state, so handler code can always call `reply` without tracking
//! whether the interaction was deferred.

mod responder;

pub use self::responder::{
    AUTO_DEFER_AFTER, InteractionKind, InteractionTarget, Responder, ResponseError, ResponseState,
};
