//! The Discord REST client: rate limiter, retries and circuit breakers, generated
//! endpoints, message builders, OAuth2 protocol support and pagination.
//!
//! Most bots use it through the `rda` crate; it also works on its own,
//! for programs that only call the REST API. Its modules:
//!
//! - [`circuit`]: the circuit breakers that stop sending requests that
//!   keep failing on Discord's side.
//! - [`api`]: the request builders and body types of the endpoint methods
//!   on [`Api`](client::Api), one per Discord REST operation
//!   (`http.api().create_message(..)`).
//! - [`client`]: [`Http`](client::Http), the bot's REST client, and
//!   [`Api`](client::Api), its endpoint methods.
//! - [`error`](mod@error): the [`HttpError`](error::HttpError) type.
//! - [`monetization`]: SKUs and test entitlements
//!   ([`Api::list_skus`](client::Api::list_skus),
//!   [`Http::create_test_entitlement`](client::Http::create_test_entitlement)).
//! - [`oauth`]: OAuth2: [`AuthorizationUrl`](oauth::AuthorizationUrl) for
//!   bot invite links and the authorization code grant, PKCE, redirect
//!   checks, the token endpoints ([`OAuth`](oauth::OAuth)), requests made
//!   with a user's access token ([`OAuthHttp`](oauth::OAuthHttp)) and linked
//!   roles.
//! - `otlp` (feature `otel-033`, native targets): OpenTelemetry export of
//!   metrics, spans and log records over OTLP/HTTP through this crate's
//!   transport, used by `rda::telemetry` and the `rda-proxy` binaries.
//! - [`paginate`]: lazy pagers over lists Discord returns a page at a time,
//!   such as [`AnswerVoters`](paginate::AnswerVoters) for poll voters.
//! - [`positions`]: reordering a guild's roles and channels in bulk
//!   ([`Api::bulk_update_guild_roles`](client::Api::bulk_update_guild_roles),
//!   [`Api::bulk_update_guild_channels`](client::Api::bulk_update_guild_channels)).
//! - [`proxy`]: sending requests through a REST proxy
//!   ([`RestProxy`](proxy::RestProxy)) and the protocol between the two.
//! - [`route`]: [`Route`](route::Route), the method, template, major parameter
//!   and secret path of one request.
//! - [`ratelimit`]: the [`RateLimiter`](ratelimit::RateLimiter), rate limit
//!   headers and 429 classification.
//! - [`transport`]: [`Transport`](transport::Transport), the layer that sends
//!   one request, and the default `ReqwestTransport`.
//! - [`uploads`]: the endpoints that take a file in a form
//!   ([`Api::create_guild_sticker`](client::Api::create_guild_sticker)).
//! - [`webhook`]: [`WebhookHttp`](webhook::WebhookHttp), sending messages
//!   through a webhook with its URL, without a bot token.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

/// The request bodies of the endpoint methods, and the request builders that
/// endpoint methods with optional query parameters return, such as
/// [`ListMessages`](api::ListMessages) from
/// [`Api::list_messages`](client::Api::list_messages).
///
/// The endpoint methods themselves are on [`Api`](client::Api), the view
/// [`Http::api`](client::Http::api) returns. Both are generated from
/// Discord's OpenAPI description: one method per operation that accepts a bot
/// token, named after the operation (`get_channel`, `list_messages`). Each
/// returns a request that is sent when awaited; optional query parameters are
/// builder methods.
// The generated file is formatted by the code generator, not rustfmt.
#[rustfmt::skip]
#[path = "generated/api/mod.rs"]
pub mod api;
pub mod builders;
pub mod circuit;
pub mod client;
mod coalesce;
pub mod commands;
// Only the generated code of deprecated endpoints and fields reports to it,
// so it is unused while Discord has announced no removals.
#[allow(dead_code)]
mod deprecation;
pub mod dm;
pub mod dry_run;
pub mod error;
#[cfg(not(target_arch = "wasm32"))]
pub mod fetch;
pub mod interaction;
pub mod local;
pub mod monetization;
pub mod oauth;
mod observe;
#[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
pub mod otlp;
mod own_changes;
pub mod paginate;
pub mod positions;
pub mod proxy;
pub mod ratelimit;
pub mod request;
mod retry_budget;
pub mod route;
mod sync;
#[cfg(all(test, feature = "otel-033", not(target_arch = "wasm32")))]
mod test_logs;
pub mod transport;
pub mod uploads;
pub mod webhook;

// Not named by the library code yet; the tests use its test runtime.
use rda_rt as _;

/// Shared with the other RDA crates; not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use crate::own_changes::OwnChange;

    /// The SHA-256 hash of `message`.
    pub fn sha256(message: &[u8]) -> [u8; 32] {
        crate::oauth::sha256(message)
    }

    /// The content type of an image file, from its first bytes.
    pub fn image_type(file: &[u8]) -> Option<&'static str> {
        crate::builders::image_type(file)
    }
}
