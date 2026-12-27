//! The Discord API data model.
//!
//! `rda-model` holds the types that describe Discord's data: IDs, timestamps,
//! permissions and, as the code generator grows, every object, request body and
//! gateway event payload in Discord's API. It has no async runtime and no HTTP
//! client, so webhook libraries, dashboards and other tools can use it on its own.
//!
//! - [`cdn`]: [`CdnUrl`](cdn::CdnUrl), URLs of avatars, icons, emojis and
//!   other images on Discord's CDN, and [`SignedUrl`](cdn::SignedUrl) for the
//!   expiry of attachment URLs.
//! - [`decode`]: [`DecodeReport`](decode::DecodeReport), counts of what a
//!   parse tolerated (missing fields, dropped list elements, unknown values),
//!   for metrics.
//! - [`id`]: snowflake IDs, typed per resource ([`UserId`](id::UserId),
//!   [`GuildId`](id::GuildId), ...).
//! - [`image_hash`]: [`ImageHash`](image_hash::ImageHash), CDN image hashes.
//! - [`json`]: [`FromJson`](json::FromJson), the parsing entry point, and the
//!   JSON backend selected by the `json-simd` / `json-sonic` features.
//! - [`limits`]: Discord's maximum lengths and counts (message content, embeds,
//!   components, commands).
//! - [`permissions`]: [`Permissions`](permissions::Permissions), the permission
//!   bit field.
//! - [`raw`]: [`RawValue`](raw::RawValue), an owned JSON value for untyped data.
//! - [`secret`]: [`Secret`](secret::Secret) and the bot [`Token`](secret::Token),
//!   which never show up in logs.
//! - [`str`](mod@str): [`Str`](str::Str), the compact immutable string.
//! - [`timestamp`]: [`Timestamp`](timestamp::Timestamp), Discord's ISO 8601 dates.
//!
//! - [`unknown`]: [`UnknownValue`](unknown::UnknownValue), the payload of the
//!   `Unknown` variant every generated enum has.
//! - [`utils`]: runtime-free helpers, such as the argument parser of text
//!   commands ([`utils::args`]).
//!
//! The domain modules ([`channel`], [`guild`], [`message`], [`user`] and the
//! others) hold the types generated from Discord's OpenAPI schema.
//!
//! Bot authors normally reach these types through the `rda` crate.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod de;
mod digits;
mod fill;
#[rustfmt::skip]
mod generated;

pub mod application;
pub mod audit_log;
pub mod automod;
pub mod cdn;
pub mod channel;
pub mod color;
pub mod command;
pub mod command_lock;
pub mod component;
pub mod decode;
mod durations;
pub mod flags;
pub mod format;
pub mod gateway;
pub mod guild;
pub mod id;
pub mod image_hash;
pub mod interaction;
pub mod invite;
pub mod json;
pub mod limits;
pub mod lobby;
pub mod message;
pub mod monetization;
pub mod oauth;
pub mod patch;
pub mod permissions;
pub mod raw;
pub mod scheduled_event;
pub mod secret;
pub mod sku_lock;
#[cfg(feature = "sqlx-09")]
mod sqlx_09;
pub mod str;
pub mod timestamp;
pub mod unknown;
pub mod user;
pub mod utils;
pub mod voice;
pub mod webhook;
mod wire;
