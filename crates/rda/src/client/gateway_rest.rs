//! The REST calls the gateway makes on its own, over the client's [`Http`].

use rda_base::rt::BoxFuture;
use rda_gateway::rest::{GatewayRest, RestError, RestErrorKind};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::application::PrivateApplication;
use rda_model::gateway::GatewayBot;
use rda_model::user::UserPii;

/// [`GatewayRest`] over the client's REST client: the shards refresh the
/// session start limit through it.
#[derive(Clone, Debug)]
pub(super) struct ClientRest(pub(super) Http);

impl GatewayRest for ClientRest {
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

/// Whether the gateway may retry the call that failed with `error`, and
/// when.
fn classify(error: HttpError) -> RestError {
    let kind = match &error {
        HttpError::Unauthorized => RestErrorKind::Unauthorized,
        HttpError::RateLimited { retry_after, .. }
        | HttpError::CircuitOpen { retry_after, .. }
        | HttpError::CloudflareBan { retry_after, .. } => RestErrorKind::Retryable {
            retry_after: Some(*retry_after),
        },
        HttpError::Transport { .. }
        | HttpError::RateLimiterUnavailable
        | HttpError::InvalidRequestBrake { .. } => RestErrorKind::Retryable { retry_after: None },
        HttpError::Status { status, .. } if *status >= 500 => {
            RestErrorKind::Retryable { retry_after: None }
        }
        _ => RestErrorKind::Other,
    };
    RestError::new(kind, Some(Box::new(error)))
}
