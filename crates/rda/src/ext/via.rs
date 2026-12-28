//! What a request can go through: a client or a context.

use std::sync::Arc;

use rda_http::builders::Reply;
use rda_http::client::Http;

use crate::error::Result;
#[cfg(feature = "gateway")]
use crate::event::EventCtx;
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::middleware::{Chain, OutgoingKind, point};

/// Something that can reach Discord: a handler context or the [`Http`]
/// client.
///
/// Implement it for a type of your own that wraps a context, forwarding
/// every method to the context, so that messages sent through your type
/// still pass the client's outgoing middleware. A reference to such a value
/// and an [`Arc`] of it can be used in its place.
pub trait AsHttp {
    /// The REST client.
    fn as_http(&self) -> &Http;

    /// The client's [outgoing middleware](crate::middleware::point::Outgoing),
    /// which messages sent or edited through this value pass before they
    /// are sent; `None` when there are none to run.
    ///
    /// The handler contexts, and the task and job contexts of a client,
    /// return their client's. The default, which
    /// [`Http`] keeps, is `None`: the REST client belongs to the transport
    /// layer and knows no client's middleware (see the
    /// [module docs](super)).
    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        None
    }

    /// The client's permission preflight, which the mutating helpers run
    /// before sending a request; `None` when it is off.
    ///
    /// The handler contexts return their client's when
    /// [`ClientBuilder::preflight`](crate::client::ClientBuilder::preflight)
    /// is on. The default, which [`Http`] keeps, is `None`: the REST client
    /// knows no cache. Override it in a wrapper of your own to check
    /// against a cache of your choice.
    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        None
    }
}

impl AsHttp for Http {
    fn as_http(&self) -> &Http {
        self
    }
}

/// A reference reaches Discord as what it refers to does, so a generic
/// helper may be given `&ctx` or `&&ctx`.
impl<T: AsHttp + ?Sized> AsHttp for &T {
    fn as_http(&self) -> &Http {
        T::as_http(self)
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        T::outgoing_middleware(self)
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        T::preflighter(self)
    }
}

/// A shared value reaches Discord as the value itself does, so a struct of
/// your own that several tasks hold in an `Arc` needs no `&*`.
impl<T: AsHttp + ?Sized> AsHttp for Arc<T> {
    fn as_http(&self) -> &Http {
        T::as_http(self)
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        T::outgoing_middleware(self)
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        T::preflighter(self)
    }
}

impl AsHttp for Ctx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(self.states())
    }
}

impl AsHttp for ComponentCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for ModalCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for AutocompleteCtx {
    fn as_http(&self) -> &Http {
        self.interaction().responder.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

impl AsHttp for crate::interaction::router::ErrorCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        self.state::<crate::helpers::preflight::Preflighter>()
            .ok()
            .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
    }
}

#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
impl AsHttp for crate::flow::Flow {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.interaction().responder.outgoing_chain()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(&self.interaction().states)
    }
}

#[cfg(feature = "gateway")]
impl AsHttp for EventCtx {
    fn as_http(&self) -> &Http {
        self.http()
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        preflighter_in(self.states())
    }
}

/// The preflighter the client stored in `states`, if preflight is on.
#[cfg(feature = "cache")]
fn preflighter_in(
    states: &crate::interaction::ctx::States,
) -> Option<crate::helpers::preflight::Preflighter> {
    states
        .get::<crate::helpers::preflight::Preflighter>()
        .ok()
        .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
}

/// The outgoing middleware of `via`, owned, for a helper's future.
pub(crate) fn outgoing_of(via: &impl AsHttp) -> Option<Chain<point::Outgoing>> {
    via.outgoing_middleware()
        .filter(|chain| !chain.is_empty())
        .cloned()
}

/// `reply` as the outgoing middleware in `chain` leave it.
pub(crate) async fn run_outgoing(
    chain: Option<&Chain<point::Outgoing>>,
    kind: OutgoingKind,
    reply: Reply,
) -> Result<Reply> {
    match chain {
        Some(chain) => chain.transform(kind, reply).await,
        None => Ok(reply),
    }
}
