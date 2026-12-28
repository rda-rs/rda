//! [`GatewayRest`]: the REST calls the gateway needs, behind a trait so the
//! gateway does not depend on the HTTP client.
//!
//! The gateway calls REST only a few times: `GET /gateway/bot` for the
//! gateway URL, the recommended shard count and the session start limit,
//! and `GET /users/@me` and `GET /applications/@me` at startup to verify the
//! token and see which privileged intents are enabled before an IDENTIFY is
//! spent. The `rda` crate implements the trait over its HTTP client; to use
//! the gateway on its own, turn on the `http` feature and use `HttpRest` (in this module).

use std::fmt;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_model::application::PrivateApplication;
use rda_model::gateway::GatewayBot;
use rda_model::user::UserPii;

/// The REST calls the gateway makes.
///
/// Implementations should apply their usual rate limiting; the gateway calls
/// these rarely and only from one task at a time per call.
pub trait GatewayRest: MaybeSend + MaybeSync + 'static {
    /// `GET /gateway/bot`: the gateway URL, the recommended shard count and
    /// the session start limit.
    fn gateway_bot(&self) -> BoxFuture<'_, Result<GatewayBot, RestError>>;

    /// `GET /users/@me`: the bot's own user, which also verifies the token.
    fn current_user(&self) -> BoxFuture<'_, Result<UserPii, RestError>>;

    /// `GET /applications/@me`: the application, whose flags say which
    /// privileged intents are enabled.
    fn current_application(&self) -> BoxFuture<'_, Result<PrivateApplication, RestError>>;
}

/// How a [`GatewayRest`] call failed, as far as the gateway cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestErrorKind {
    /// Discord rejected the token, and the HTTP client verified that the
    /// rejection was not a fluke. The gateway stops: retrying would only
    /// spend the invalid request budget.
    Unauthorized,
    /// A temporary failure (network, 5xx, rate limit, Cloudflare); retry
    /// after `retry_after` if given, with backoff otherwise.
    #[non_exhaustive]
    Retryable {
        /// How long Discord asked to wait, if it did.
        retry_after: Option<Duration>,
    },
    /// Any other failure (for example a response that could not be parsed).
    /// Retried with backoff, like a temporary failure, but logged as an
    /// error.
    Other,
}

impl RestErrorKind {
    /// A [`Retryable`](Self::Retryable) failure, with how long Discord asked
    /// to wait, if it did.
    pub const fn retryable(retry_after: Option<Duration>) -> Self {
        Self::Retryable { retry_after }
    }
}

/// A failed [`GatewayRest`] call.
#[derive(Debug)]
pub struct RestError {
    kind: RestErrorKind,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl RestError {
    /// An error of `kind`, optionally caused by `source`.
    pub fn new(
        kind: RestErrorKind,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self { kind, source }
    }

    /// What kind of failure this is.
    pub fn kind(&self) -> RestErrorKind {
        self.kind
    }
}

impl fmt::Display for RestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            RestErrorKind::Unauthorized => {
                f.write_str("Discord rejected the bot token; copy the current token from the Developer Portal (Bot page)")
            }
            RestErrorKind::Retryable { .. } => f.write_str("a REST call of the gateway failed temporarily"),
            RestErrorKind::Other => f.write_str("a REST call of the gateway failed"),
        }?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[cfg(feature = "http")]
pub use self::http::HttpRest;

#[cfg(feature = "http")]
mod http {
    use rda_http::client::Http;
    use rda_http::error::HttpError;

    use super::*;

    /// A ready [`GatewayRest`] over the RDA HTTP client, for using the
    /// gateway without the `rda` crate.
    ///
    /// The client should be the one the rest of the bot uses, so that rate
    /// limits and the invalid request budget are shared.
    #[derive(Clone, Debug)]
    pub struct HttpRest(Http);

    impl HttpRest {
        /// Wraps `http`.
        pub fn new(http: Http) -> Self {
            Self(http)
        }

        /// The wrapped client.
        pub fn http(&self) -> &Http {
            &self.0
        }
    }

    impl GatewayRest for HttpRest {
        fn gateway_bot(&self) -> BoxFuture<'_, Result<GatewayBot, RestError>> {
            Box::pin(async move { self.0.api().get_bot_gateway().await.map_err(classify) })
        }

        fn current_user(&self) -> BoxFuture<'_, Result<UserPii, RestError>> {
            Box::pin(async move { self.0.api().get_my_user().await.map_err(classify) })
        }

        fn current_application(&self) -> BoxFuture<'_, Result<PrivateApplication, RestError>> {
            Box::pin(async move { self.0.api().get_my_application().await.map_err(classify) })
        }
    }

    /// Maps an HTTP error to what the gateway does about it.
    fn classify(error: HttpError) -> RestError {
        let kind = match &error {
            HttpError::Unauthorized { .. } => RestErrorKind::Unauthorized,
            HttpError::RateLimited { retry_after, .. }
            | HttpError::CircuitOpen { retry_after, .. }
            | HttpError::CloudflareBan { retry_after, .. } => RestErrorKind::Retryable {
                retry_after: Some(*retry_after),
            },
            HttpError::Transport { .. }
            | HttpError::RateLimiterUnavailable { .. }
            | HttpError::InvalidRequestBrake { .. } => {
                RestErrorKind::Retryable { retry_after: None }
            }
            HttpError::Status { status, .. } if *status >= 500 => {
                RestErrorKind::Retryable { retry_after: None }
            }
            _ => RestErrorKind::Other,
        };
        RestError::new(kind, Some(Box::new(error)))
    }
}
