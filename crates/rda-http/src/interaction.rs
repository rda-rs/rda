//! Endpoints authorized by an interaction token: the initial response to an
//! interaction, and the messages sent with its token afterwards (the
//! original response and followups).
//!
//! These requests carry no bot authorization: the token in the path is the
//! credential. They are not counted against the bot's global rate limit and
//! default to [`Priority::Interaction`](crate::client::Priority). The initial
//! response never waits for a rate limit (it has a deadline); the messages
//! after it do, up to 10 seconds unless
//! [`max_wait`](crate::request::Request::max_wait) says otherwise.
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
    AutocompleteInteractionCallbackRequest, CreateMessageInteractionCallbackRequest,
    CreateWebhookMessageRequest, LaunchActivityInteractionCallbackRequest,
    ModalInteractionCallbackRequest, PongInteractionCallbackRequest,
    UpdateMessageInteractionCallbackRequest, UpdateWebhookMessageRequest,
};
use crate::client::{Api, Body, RawResponse};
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
    Autocomplete(AutocompleteInteractionCallbackRequest),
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
    Autocomplete(AutocompleteInteractionCallbackRequest),
    Modal(ModalInteractionCallbackRequest),
    LaunchActivity(LaunchActivityInteractionCallbackRequest),
);

impl InteractionResponse {
    /// The response encoded as an HTTP body, for an endpoint that receives
    /// interactions over HTTP and answers in its HTTP response instead of
    /// with [`create_interaction_response`](crate::client::Api::create_interaction_response).
    ///
    /// Without files the body is the JSON object with the content type
    /// `application/json`. With files it is a `multipart/form-data` body:
    /// the JSON object in the `payload_json` part, with an `attachments`
    /// list naming each file inside its `data` object (created if
    /// missing), followed by one part per file, exactly as
    /// [`Request::callback_files`] sends them. Encoding the same response
    /// twice gives the same bytes.
    ///
    /// Returns `None` when the response cannot be encoded: it fails to
    /// serialize, or files are given and its `data` is not a JSON object.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::PongInteractionCallbackRequest;
    /// use rda_http::interaction::InteractionResponse;
    ///
    /// let pong = InteractionResponse::from(PongInteractionCallbackRequest::new());
    /// let body = pong.to_body(&[]).unwrap();
    /// assert_eq!(body.content_type, "application/json");
    /// assert_eq!(&body.bytes[..], br#"{"type":1}"#);
    /// ```
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Responding to an Interaction": an HTTP endpoint may answer with the
    // interaction response as its HTTP response body; files use the same
    // multipart encoding as the callback endpoint (reference.mdx,
    // "Uploading Files").
    #[must_use]
    pub fn to_body(&self, files: &[crate::builders::upload::Upload]) -> Option<Body> {
        let json = serde_json::to_vec(self).ok()?;
        if files.is_empty() {
            return Some(Body::json(json));
        }
        crate::builders::upload::multipart(&json, files, Some("data")).ok()
    }
}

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

/// The route of an interaction's initial response.
fn callback_route(interaction: InteractionId, token: &str) -> Route {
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

impl<'a> Api<'a> {
    /// `POST /interactions/{interaction_id}/{interaction_token}/callback`:
    /// the initial response to an interaction. `body` is an
    /// [`InteractionResponse`] or one of the callback bodies it is built
    /// from.
    ///
    /// Send it within three seconds of receiving the interaction, and only
    /// once: a second initial response fails with error code 40060
    /// (already acknowledged).
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the response, for example
    /// because it came too late or was a second one, or cannot be reached.
    pub fn create_interaction_response(
        self,
        interaction: InteractionId,
        token: &str,
        body: impl Into<InteractionResponse>,
    ) -> Request<'a, ()> {
        self.__interaction_callback(interaction, token, &body.into(), false)
    }

    /// Like [`create_interaction_response`](Self::create_interaction_response),
    /// with `with_response=true`: Discord answers with the interaction and
    /// the resource the response created, such as the message, so no
    /// separate request is needed to read it.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the response, for example
    /// because it came too late or was a second one, or cannot be reached.
    pub fn create_interaction_response_with_callback(
        self,
        interaction: InteractionId,
        token: &str,
        body: impl Into<InteractionResponse>,
    ) -> Request<'a, InteractionCallback> {
        self.__interaction_callback(interaction, token, &body.into(), true)
    }

    /// Both forms of the initial response, for a caller that may send the
    /// same body again and so keeps it.
    #[doc(hidden)]
    pub fn __interaction_callback<T>(
        self,
        interaction: InteractionId,
        token: &str,
        body: &InteractionResponse,
        with_response: bool,
    ) -> Request<'a, T> {
        let request = Request::new(self.http, callback_route(interaction, token)).json(body);
        if with_response {
            request.query("with_response", true)
        } else {
            request
        }
    }

    /// `GET /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// the message the initial response created.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn get_original_interaction_response(
        self,
        application: ApplicationId,
        token: &str,
    ) -> Request<'a, Message> {
        let route = route(
            Method::Get,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self.http, route)
    }

    /// `PATCH /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// edits the message of the initial response, or fills in the
    /// placeholder of a deferred one.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn update_original_interaction_response(
        self,
        application: ApplicationId,
        token: &str,
        body: UpdateWebhookMessageRequest,
    ) -> Request<'a, Message> {
        let route = route(
            Method::Patch,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self.http, route).json(&body)
    }

    /// `DELETE /webhooks/{application_id}/{interaction_token}/messages/@original`:
    /// deletes the message of the initial response.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn delete_original_interaction_response(
        self,
        application: ApplicationId,
        token: &str,
    ) -> Request<'a, ()> {
        let route = route(
            Method::Delete,
            "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
            application,
            token,
            webhook_path(application, token, "/messages/@original"),
        );
        Request::new(self.http, route)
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
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn create_followup_message(
        self,
        application: ApplicationId,
        token: &str,
        body: CreateWebhookMessageRequest,
    ) -> Request<'a, Message> {
        let route = route(
            Method::Post,
            "/webhooks/{webhook_id}/{webhook_token}",
            application,
            token,
            webhook_path(application, token, ""),
        );
        Request::new(self.http, route).json(&body)
    }

    /// `GET /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// a message sent with the interaction's token.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn get_followup_message(
        self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
    ) -> Request<'a, Message> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Get,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self.http, route)
    }

    /// `PATCH /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// edits a message sent with the interaction's token.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn update_followup_message(
        self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
        body: UpdateWebhookMessageRequest,
    ) -> Request<'a, Message> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Patch,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self.http, route).json(&body)
    }

    /// `DELETE /webhooks/{application_id}/{interaction_token}/messages/{message_id}`:
    /// deletes a message sent with the interaction's token.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord rejects the request, for example
    /// because the interaction's token ran out after 15 minutes, or cannot
    /// be reached.
    pub fn delete_followup_message(
        self,
        application: ApplicationId,
        token: &str,
        message: MessageId,
    ) -> Request<'a, ()> {
        let rest = join(&[&"/messages/", &message.get()]);
        let route = route(
            Method::Delete,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            application,
            token,
            webhook_path(application, token, &rest),
        );
        Request::new(self.http, route)
    }
}

#[cfg(test)]
mod tests {
    use rda_model::interaction::InteractionCallbackType;

    use super::*;
    use crate::api::CreateMessageInteractionCallbackData;
    use crate::builders::upload::Upload;

    fn message() -> InteractionResponse {
        CreateMessageInteractionCallbackRequest::new(
            InteractionCallbackType::ChannelMessageWithSource,
        )
        .data(CreateMessageInteractionCallbackData::new().content("Hello"))
        .into()
    }

    #[test]
    fn a_response_without_files_is_a_json_body() {
        let body = message().to_body(&[]).unwrap();
        assert_eq!(body.content_type, "application/json");
        assert_eq!(&body.bytes[..], br#"{"data":{"content":"Hello"},"type":4}"#);
    }

    #[test]
    fn a_response_with_files_is_a_multipart_body_with_attachments_in_data() {
        let files = [Upload::bytes("report.txt", &b"line"[..])];
        let body = message().to_body(&files).unwrap();
        assert!(
            body.content_type
                .starts_with("multipart/form-data; boundary=")
        );
        let text = String::from_utf8(body.bytes.to_vec()).unwrap();
        assert!(
            text.contains(r#"{"data":{"attachments":[{"filename":"report.txt","id":0}],"content":"Hello"},"type":4}"#),
            "{text}"
        );
        assert!(
            text.contains("name=\"files[0]\"; filename=\"report.txt\""),
            "{text}"
        );
        assert_eq!(message().to_body(&files).unwrap().bytes, body.bytes);
    }
}
