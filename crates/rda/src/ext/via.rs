//! What a request can go through: a client or a context.

use std::sync::Arc;

use rda_http::builders::Reply;
use rda_http::client::Http;

use crate::error::Result;
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::interaction::router::ErrorCtx;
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
    /// [`ClientBuilder::without_preflight`](crate::client::ClientBuilder::without_preflight)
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

/// Makes a context with an inherent `http` reach Discord as the
/// [`ContextHttp`](crate::context::ContextHttp) it returns does.
macro_rules! through_its_http {
    ($($type:ty),+ $(,)?) => {$(
        impl AsHttp for $type {
            fn as_http(&self) -> &Http {
                <$type>::http(self).client()
            }

            fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
                <$type>::http(self).outgoing()
            }

            #[cfg(feature = "cache")]
            fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
                <$type>::http(self).preflighter()
            }
        }
    )+};
}

through_its_http!(Ctx, ComponentCtx, ModalCtx, AutocompleteCtx, ErrorCtx);
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
through_its_http!(crate::flow::Flow);
#[cfg(feature = "gateway")]
through_its_http!(crate::event::EventCtx);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
through_its_http!(crate::tasks::TaskCtx);
#[cfg(any(
    all(feature = "gateway", not(target_arch = "wasm32")),
    all(feature = "worker-09", target_arch = "wasm32")
))]
through_its_http!(crate::jobs::JobCtx);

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
