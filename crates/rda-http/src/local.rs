//! Requests with a made-up interaction token, answered by the program
//! itself.
//!
//! An interaction that did not come from Discord, such as a click on the
//! bot's own website, has a token Discord does not know.
//! [`Http::answer_locally`] lets a function answer every request with that
//! token (the callback, follow-ups, edits, deletions) in place of Discord, so
//! the code that answers interactions works unchanged.
//!
//! The `rda` crate's `rda::interaction::local` is built on this; most
//! programs use that instead.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use bytes::Bytes;
use rda_base::rt::{MaybeSend, MaybeSync};
use serde_json::Value;

use crate::builders::upload::{self, Upload};
use crate::client::{Body, Http, WeakHttp};
use crate::route::{Method, Route, RouteKind};

/// A request with a local token (see [`Http::answer_locally`]).
#[derive(Clone)]
#[non_exhaustive]
pub struct LocalRequest {
    /// The HTTP method.
    pub method: Method,
    /// The path template from Discord's OpenAPI document, such as
    /// `/webhooks/{webhook_id}/{webhook_token}`.
    pub template: &'static str,
    /// The JSON body, without the files; `null` for none.
    pub body: Value,
    /// The files sent with it.
    pub files: Vec<Upload>,
    path: String,
}

impl LocalRequest {
    pub(crate) fn new(route: &Route, body: Option<&Body>) -> Self {
        let (body, files) = body.map_or((Value::Null, Vec::new()), upload::read);
        Self {
            method: route.method(),
            template: route.template(),
            body,
            files,
            path: route.path().to_owned(),
        }
    }

    /// The path segment after the token: the message of
    /// `/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}`
    /// (`@original` or an ID); `None` for a path that names none.
    pub fn message(&self) -> Option<&str> {
        let mut rest = self.path.split('/').skip(4);
        (rest.next()? == "messages").then(|| rest.next())?
    }
}

impl fmt::Debug for LocalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the path: it holds the token.
        f.debug_struct("LocalRequest")
            .field("method", &self.method)
            .field("template", &self.template)
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

/// The answer to a [`LocalRequest`]: a status and a JSON body, as Discord
/// would send them.
#[derive(Clone, Debug)]
pub struct LocalResponse {
    pub(crate) status: u16,
    pub(crate) body: Bytes,
}

impl LocalResponse {
    /// An answer with `status` and `body`. A status of 400 or more makes the
    /// request fail with
    /// [`HttpError::Status`](crate::error::HttpError::Status).
    pub fn json(status: u16, body: &Value) -> Self {
        Self {
            status,
            body: body.to_string().into(),
        }
    }

    /// The empty answer of an operation that returns nothing (`204`).
    pub fn no_content() -> Self {
        Self {
            status: 204,
            body: Bytes::new(),
        }
    }
}

/// What answers the requests of a token.
///
/// Implemented for closures from [`LocalRequest`] to [`LocalResponse`]. It
/// runs inside the request, so it must be quick.
pub trait LocalHandler: MaybeSend + MaybeSync + 'static {
    /// Answers `request`.
    fn answer(&self, request: LocalRequest) -> LocalResponse;
}

impl<F> LocalHandler for F
where
    F: Fn(LocalRequest) -> LocalResponse + MaybeSend + MaybeSync + 'static,
{
    fn answer(&self, request: LocalRequest) -> LocalResponse {
        self(request)
    }
}

/// The local tokens of a client.
#[derive(Default)]
pub(crate) struct LocalTokens(RwLock<HashMap<String, Arc<dyn LocalHandler>>>);

impl LocalTokens {
    /// What answers `route`, when its token is a local one.
    pub(crate) fn find(&self, route: &Route) -> Option<Arc<dyn LocalHandler>> {
        if !matches!(route.kind(), RouteKind::Interaction | RouteKind::Webhook) {
            return None;
        }
        let tokens = self.0.read().unwrap_or_else(PoisonError::into_inner);
        if tokens.is_empty() {
            return None;
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Endpoints": `/interactions/{id}/{token}/callback` and
        // `/webhooks/{application}/{token}/...`.
        tokens.get(route.path().split('/').nth(3)?).cloned()
    }
}

/// Keeps a token local; dropping it hands the token's requests to Discord
/// again (which does not know it). From [`Http::answer_locally`].
#[must_use = "the token is local only while this value lives"]
pub struct LocalToken {
    http: WeakHttp,
    token: String,
}

impl fmt::Debug for LocalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalToken(<redacted>)")
    }
}

impl Drop for LocalToken {
    fn drop(&mut self) {
        if let Some(http) = self.http.upgrade() {
            let tokens = http.local_tokens();
            let answers = tokens
                .0
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.token);
            // Dropped after the lock was released: it may hold anything.
            drop(answers);
        }
    }
}

impl Http {
    /// Lets `answers` answer every request with the interaction token `token`
    /// on this client and its clones, for as long as the returned
    /// [`LocalToken`] lives. Such a request never reaches Discord and passes
    /// no rate limit, retry, dry run or metric.
    ///
    /// `token` must be made up by the program and not hold a `/`; a second
    /// call with the same token replaces the first.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::local::{LocalRequest, LocalResponse};
    /// use rda_model::id::{ApplicationId, MessageId};
    ///
    /// # async fn run(http: rda_http::client::Http) -> Result<(), Box<dyn std::error::Error>> {
    /// let token = http.answer_locally("website-1", |request: LocalRequest| {
    ///     println!("{} {:?}", request.method, request.message());
    ///     LocalResponse::no_content()
    /// });
    /// http.api()
    ///     .delete_original_interaction_response(ApplicationId::new(1).unwrap(), "website-1")
    ///     .await?;
    /// drop(token);
    /// # Ok(()) }
    /// ```
    pub fn answer_locally(
        &self,
        token: impl Into<String>,
        answers: impl LocalHandler,
    ) -> LocalToken {
        let token = token.into();
        // On wasm32 the answers need not be `Send`: there is one thread.
        #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
        let answers: Arc<dyn LocalHandler> = Arc::new(answers);
        self.local_tokens()
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(token.clone(), answers);
        LocalToken {
            http: self.downgrade(),
            token,
        }
    }
}
