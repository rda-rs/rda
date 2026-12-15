//! The Discord REST client: rate limiter, retries and circuit breakers, generated
//! endpoints, message builders, OAuth2 protocol support and pagination.
//!
//! This crate is in early development. Available so far:
//!
//! - [`circuit`]: the circuit breakers that stop sending requests that
//!   keep failing on Discord's side.
//! - [`client`]: [`Http`](client::Http), the bot's REST client.
//! - [`error`](mod@error): the [`HttpError`](error::HttpError) type.
//! - [`monetization`]: SKUs and test entitlements
//!   ([`Http::list_skus`](client::Http::list_skus),
//!   [`Http::create_test_entitlement`](client::Http::create_test_entitlement)).
//! - [`oauth`]: OAuth2: [`AuthorizationUrl`](oauth::AuthorizationUrl) for
//!   bot invite links and the authorization code grant, PKCE, redirect
//!   checks, the token endpoints ([`OAuth`](oauth::OAuth)), requests made
//!   with a user's access token ([`OAuthHttp`](oauth::OAuthHttp)) and linked
//!   roles.
//! - [`paginate`]: lazy pagers over lists Discord returns a page at a time,
//!   such as [`AnswerVoters`](paginate::AnswerVoters) for poll voters.
//! - [`positions`]: reordering a guild's roles and channels in bulk
//!   ([`Http::bulk_update_guild_roles`](client::Http::bulk_update_guild_roles),
//!   [`Http::bulk_update_guild_channels`](client::Http::bulk_update_guild_channels)).
//! - [`proxy`]: sending requests through a REST proxy
//!   ([`RestProxy`](proxy::RestProxy)) and the protocol between the two.
//! - [`route`]: [`Route`](route::Route), the method, template, major parameter
//!   and secret path of one request.
//! - [`ratelimit`]: the [`RateLimiter`](ratelimit::RateLimiter), rate limit
//!   headers and 429 classification.
//! - [`transport`]: [`Transport`](transport::Transport), the layer that sends
//!   one request, and the default `ReqwestTransport`.
//! - [`webhook`]: [`WebhookHttp`](webhook::WebhookHttp), sending messages
//!   through a webhook with its URL, without a bot token.
#![cfg_attr(docsrs, feature(doc_cfg))]

/// The request builders that endpoint methods with optional query parameters
/// return, such as [`ListMessages`](api::ListMessages) from
/// [`Http::list_messages`](client::Http::list_messages).
///
/// The endpoint methods themselves are on [`Http`](client::Http). Both are
/// generated from Discord's OpenAPI description: one method per operation that
/// accepts a bot token, named after the operation (`get_channel`,
/// `list_messages`). Each returns a request that is sent when awaited; optional
/// query parameters are builder methods.
// The generated file is formatted by the code generator, not rustfmt.
#[rustfmt::skip]
#[path = "generated/api/mod.rs"]
pub mod api;
pub mod builders;
pub mod circuit;
pub mod client;
mod coalesce;
pub mod commands;
pub mod dry_run;
pub mod error;
pub mod interaction;
pub mod monetization;
pub mod oauth;
mod observe;
pub mod paginate;
pub mod positions;
pub mod proxy;
pub mod ratelimit;
pub mod request;
mod retry_budget;
pub mod route;
mod sync;
pub mod transport;
pub mod webhook;

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_rt as _;
