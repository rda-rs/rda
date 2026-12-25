//! Interactions: the [`InteractionWorker`] that receives them, and the
//! [`Responder`] that answers each one.
//!
//! A [`Responder`] owns the answer to one interaction. It knows what was
//! sent already and turns each call into the request Discord accepts in
//! that state, so handler code can always call `reply` without tracking
//! whether the interaction was deferred.

pub mod autocomplete;
pub(crate) mod background;
pub mod builder;
pub mod checks;
#[cfg(feature = "cache")]
mod clean;
#[cfg(feature = "gateway")]
pub mod collect;
pub mod command;
pub mod commands;
pub mod component;
pub mod concurrency;
pub mod cooldown;
pub mod ctx;
pub(crate) mod extend;
mod extension;
pub(crate) mod guild_state;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod local;
pub mod mention;
pub mod modal;
pub(crate) mod needs;
pub(crate) mod notices;
pub(crate) mod one_use;
#[cfg(feature = "gateway")]
pub(crate) mod outdated;
#[cfg(feature = "gateway")]
pub mod persistent;
pub mod prefix;
#[cfg(feature = "gateway")]
pub mod prompt;
pub mod reply;
pub mod resolved;
pub(crate) mod responder;
pub mod router;
pub mod scope;
pub mod view;
mod view_click;
pub(crate) mod worker;

#[cfg(feature = "cache")]
pub use self::clean::CleanContent;
pub use self::reply::{ReplyBuilder, ReplyHandle};
#[cfg(feature = "http-mode")]
pub(crate) use self::responder::InitialResponse;
pub use self::responder::{
    AUTO_DEFER_AFTER, InteractionKind, InteractionTarget, MIN_AUTO_DEFER_AFTER, Responder,
    ResponseError, ResponseState, auto_defer_after,
};
pub use self::worker::{
    AUTOCOMPLETE_TIMEOUT, DEFAULT_INTERACTION_TIMEOUT, DEFAULT_MAX_CONCURRENT_INTERACTIONS,
    IncomingInteraction, InteractionCore, InteractionHandler, InteractionWorker, WorkerConfig,
    WorkerStats,
};
