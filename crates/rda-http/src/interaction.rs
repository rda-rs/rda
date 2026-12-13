//! Endpoints authorized by an interaction token: the initial response to an
//! interaction, and the messages sent with its token afterwards (the
//! original response and followups).
//!
//! These requests carry no bot authorization: the token in the path is the
//! credential. They are not counted against the bot's global rate limit and
//! default to [`Priority::Interaction`](crate::client::Priority), which never
//! waits for a rate limit (an interaction has a deadline).
//!
//! An interaction must get its initial response within three seconds of
//! being received, and its token works for fifteen minutes. Responding,
//! deferring and following up in the right order is the job of a higher
//! layer (the `rda` crate's responder); the methods here are the raw
//! requests.

use rda_model::id::{ApplicationId, InteractionId, MessageId};
use rda_model::interaction::InteractionCallback;
use rda_model::message::Message;

use crate::api::{
    ApplicationCommandAutocompleteCallbackRequest, CreateMessageInteractionCallbackRequest,
    IncomingWebhookRequestPartial, IncomingWebhookUpdateRequestPartial,
    LaunchActivityInteractionCallbackRequest, ModalInteractionCallbackRequest,
    PongInteractionCallbackRequest, UpdateMessageInteractionCallbackRequest,
};
use crate::client::{Http, RawResponse};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, join, parse_json, segment};
use crate::route::{Major, Method, Route, RouteKind};

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Response Object": the body is one of these shapes, told apart
// by its `type` (the interaction callback type).
/// The body of an initial interaction response: one of Discord's callback
/// shapes, each carrying its own callback `type`.
///
/// Build one from the matching generated request body with `From`, for
/// example `InteractionResponse::from(CreateMessageInteractionCallbackRequest::new(kind))`.
/// A message response (`CHANNEL_MESSAGE_WITH_SOURCE`) and a deferred one
/// (`DEFERRED_CHANNEL_MESSAGE_WITH_SOURCE`) share the message shape; an
/// update and a deferred update share the update shape.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum InteractionResponse {
    /// `PONG`, the answer to a ping (HTTP interactions only).
    Pong(PongInteractionCallbackRequest),
    /// A new message, or a deferred one.
    Message(CreateMessageInteractionCallbackRequest),
    /// An edit of the message a component is on, or a deferred one.
    Update(UpdateMessageInteractionCallbackRequest),
    /// Autocomplete choices.
    Autocomplete(ApplicationCommandAutocompleteCallbackRequest),
    /// A modal.
    Modal(ModalInteractionCallbackRequest),
    /// Launches the app's activity.
    LaunchActivity(LaunchActivityInteractionCallbackRequest),
}

impl serde_core::Serialize for InteractionResponse {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Pong(body) => body.serialize(serializer),
            Self::Message(body) => body.serialize(serializer),
            Self::Update(body) => body.serialize(serializer),
            Self::Autocomplete(body) => body.serialize(serializer),
            Self::Modal(body) => body.serialize(serializer),
            Self::LaunchActivity(body) => body.serialize(serializer),
        }
    }
}

macro_rules! from_body {
    ($($variant:ident($body:ty)),* $(,)?) => {$(
        impl From<$body> for InteractionResponse {
            fn from(body: $body) -> Self {
                Self::$variant(body)
            }
        }
    )*};
}

from_body!(
    Pong(PongInteractionCallbackRequest),
    Message(CreateMessageInteractionCallbackRequest),
    Update(UpdateMessageInteractionCallbackRequest),
    Autocomplete(ApplicationCommandAutocompleteCallbackRequest),
    Modal(ModalInteractionCallbackRequest),
    LaunchActivity(LaunchActivityInteractionCallbackRequest),
);

impl FromResponse for InteractionCallback {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        parse_json(route, response)
    }
}

/// The route of a request authorized by interaction token `token`.
fn route(
    method: Method,
    template: &'static str,
    application: ApplicationId,
    token: &str,
    path: String,
) -> Route {
    Route::new(
        method,
        template,
        Major::webhook(application.get(), Some(token)),
        RouteKind::Interaction,
        path,
    )
}

/// `/webhooks/{application}/{token}` followed by `rest`.
fn webhook_path(application: ApplicationId, token: &str, rest: &str) -> String {
    join(&[
        &"/webhooks/",
        &application.get(),
        &"/",
        &segment(token),
        &rest,
    ])
}

impl Http {
    fn callback_route(&self, interaction: InteractionId, token: &str) -> Route {
        Route::new(
            Method::Post,
            "/interactions/{interaction_id}/{interaction_token}/callback",
            Major::None,
            RouteKind::Interaction,
            join(&[
                &"/interactions/",
                &interaction.get(),
                &"/",
                &segment(token),
                &"/callback",
            ]),
        )
    }

    /// `POST /interactions/{interaction_id}/{interaction_token}/callback`:
    /// the initial response to an interaction.
    ///
    /// Send it within three seconds of receiving the interaction, and only
    /// once: a second initial response fails with error code 40060
    /// (already acknowledged).
    pub fn create_interaction_response(
        &self,
        interaction: InteractionId,
        token: &str,
        body: &InteractionResponse,
    ) -> Request<'_, ()> {
        Request::new(self, self.callback_route(interaction, token)).json(body)
    }

    /// Like [`create_interaction_response`](Self::create_interaction_response),
    /// with `with_response=true`: Discord answers with the interaction and
    /// the resource the response created, such as the message, so no
    /// separate request is needed to read it.
    pub fn create_interaction_response_with_callback(
        &self,
        interaction: InteractionId,
        token: &str,
        body: &InteractionResponse,
    ) -> Request<'_, InteractionCallback> {
        Request::new(self, self.callback_route(interaction, token))
            .json(body)
            .query("with_response", true)
    }

    /// `GET /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// the message the initial response created.
    pub fn get_original_interaction_response(
        &self,
        application: ApplicationId,
        token: &str,
    ) -> Request<'_, Message> {
        let route = route(
            Method::Get,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self, route)
    }

    /// `PATCH /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// edits the message of the initial response, or fills in the
    /// placeholder of a deferred one.
    pub fn update_original_interaction_response(
        &self,
        application: ApplicationId,
        token: &str,
        body: &IncomingWebhookUpdateRequestPartial,
    ) -> Request<'_, Message> {
        let route = route(
            Method::Patch,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self, route).json(body)
    }

    /// `DELETE /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// deletes the message of the initial response.
    pub fn delete_original_interaction_response(
        &self,
        application: ApplicationId,
        token: &str,
    ) -> Request<'_, ()> {
        let route = route(
            Method::Delete,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self, route)
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Create Followup Message": works like Execute Webhook with `wait`
    // always true; `thread_id`, `avatar_url` and `username` are not
    // supported; right after a deferred message response it edits the
    // placeholder instead.
    /// `POST /webhooks/{application_id}/{interaction_token}`: sends a
    /// followup message.
    ///
    /// Right after a deferred message response, Discord uses the first
    /// followup to fill in the deferred placeholder (keeping the defer's
    /// visibility) instead of sending a new message. `avatar_url` and
    /// `username` in `body` are not supported here. For an app installed
    /// only by the user, Discord allows five followups per interaction.
    pub fn create_followup_message(
        &self,
        application: ApplicationId,
        token: &str,
        body: &IncomingWebhookRequestPartial,
    ) -> Request<'_, Message> {
        let route = route(
            Method::Post,
            "/webhooks/{webhook_id}/{webhook_token}",
            application,
            token,
            webhook_path(application, token, ""),
        );
        Request::new(self, route).json(body)
    }

    /// `GET /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// a message sent with the interaction's token.
    pub fn get_followup_message(
        &self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
    ) -> Request<'_, Message> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Get,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self, route)
    }

    /// `PATCH /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// edits a message sent with the interaction's token.
    pub fn update_followup_message(
        &self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
        body: &IncomingWebhookUpdateRequestPartial,
    ) -> Request<'_, Message> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Patch,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self, route).json(body)
    }

    /// `DELETE /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// deletes a message sent with the interaction's token.
    pub fn delete_followup_message(
        &self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
    ) -> Request<'_, ()> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Delete,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self, route)
    }
}
