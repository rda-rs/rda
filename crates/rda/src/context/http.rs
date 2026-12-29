//! [`ContextHttp`]: the REST client as a context lends it.

use std::fmt;
use std::ops::Deref;

use rda_http::client::{Api, Http};

use crate::ext::AsHttp;
#[cfg(feature = "cache")]
use crate::helpers::preflight::Preflighter;
use crate::interaction::ctx::States;
use crate::middleware::{Chain, point};

/// The REST client of a context, from `ctx.http()`
/// ([`Context::http`](super::Context::http)).
///
/// It has every method of [`Http`] and can be passed where a `&Http` is
/// asked for (`&ctx.http()`). Passed to one of the helpers that take
/// [`AsHttp`], such as `channel.send(..)`, it does what the context itself
/// would: the message passes the client's
/// [outgoing middleware](crate::middleware::point::Outgoing) and gets its
/// `allowed_mentions` default, and the permission preflight runs when it is
/// on. `channel.send(&ctx, ..)` is the shorter way to write the same.
///
/// Requests made with the methods of [`Http`] themselves, such as
/// `ctx.http().api().create_message(..)`, are sent as they are written: they
/// belong to the transport layer, which knows no client.
///
/// # A client to keep
///
/// The value borrows the context. `ctx.http().clone()` is a plain [`Http`]
/// that can be kept or moved into a task, and that no longer knows the
/// client's middleware. To keep those as well, clone the context instead:
/// `let ctx = ctx.clone()`, then `channel.send(&ctx, ..)` in the task.
///
/// A request that is built in several steps borrows the client: start it with
/// `ctx.http().api()`, or from [`client`](Self::client).
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
///
/// /// Tells this channel what the bot is called
/// #[command]
/// async fn whoami(ctx: Ctx) -> Result {
///     let me = ctx.http().api().get_my_user().await?;
///     // Both pass the outgoing middleware.
///     ctx.channel_id().send(&ctx.http(), format!("I am {}.", me.username)).await?;
///     ctx.channel_id().send(&ctx, "Nice to meet you.").await?;
///     Ok(())
/// }
/// # let _ = whoami;
/// ```
// Not `Clone`: `ctx.http().clone()` is the client's `clone` through `Deref`,
// which gives an `Http` that outlives the context.
pub struct ContextHttp<'a> {
    http: &'a Http,
    outgoing: Option<&'a Chain<point::Outgoing>>,
    #[cfg(feature = "cache")]
    states: &'a States,
}

impl<'a> ContextHttp<'a> {
    /// `http` for a context with the middleware `outgoing` and the shared
    /// values `states`.
    pub(crate) fn new(
        http: &'a Http,
        outgoing: Option<&'a Chain<point::Outgoing>>,
        states: &'a States,
    ) -> Self {
        #[cfg(not(feature = "cache"))]
        let _ = states;
        Self {
            http,
            outgoing,
            #[cfg(feature = "cache")]
            states,
        }
    }

    /// The client itself, for as long as the context lives. Helpers called
    /// with it skip the client's outgoing middleware, its
    /// `allowed_mentions` default and the permission preflight: the way to
    /// send one message past them.
    pub fn client(&self) -> &'a Http {
        self.http
    }

    /// Every endpoint of Discord's API as a method; see [`Http::api`].
    pub fn api(&self) -> Api<'a> {
        self.http.api()
    }

    /// The outgoing middleware of the context.
    pub(crate) fn outgoing(&self) -> Option<&'a Chain<point::Outgoing>> {
        self.outgoing
    }
}

impl Deref for ContextHttp<'_> {
    type Target = Http;

    fn deref(&self) -> &Http {
        self.http
    }
}

impl AsHttp for ContextHttp<'_> {
    fn as_http(&self) -> &Http {
        self.http
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.outgoing
    }

    /// The preflighter the client keeps among its shared values, if
    /// preflight is on.
    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<Preflighter> {
        let state = self.states.get::<Preflighter>().ok()?;
        Some(Preflighter::clone(&state.0))
    }
}

impl fmt::Debug for ContextHttp<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextHttp")
            .field("outgoing", &self.outgoing)
            .finish_non_exhaustive()
    }
}
