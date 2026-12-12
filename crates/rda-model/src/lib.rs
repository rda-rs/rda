//! The Discord API data model.
//!
//! `rda-model` holds the types that describe Discord's data: IDs, timestamps,
//! permissions and, as the code generator grows, every object, request body and
//! gateway event payload in Discord's API. It has no async runtime and no HTTP
//! client, so webhook libraries, dashboards and other tools can use it on its own.
//!
//! - [`id`]: snowflake IDs, typed per resource ([`UserId`](id::UserId),
//!   [`GuildId`](id::GuildId), ...).
//! - [`image_hash`]: [`ImageHash`](image_hash::ImageHash), CDN image hashes.
//! - [`permissions`]: [`Permissions`](permissions::Permissions), the permission
//!   bit field.
//! - [`secret`]: [`Secret`](secret::Secret) and the bot [`Token`](secret::Token),
//!   which never show up in logs.
//! - [`str`](mod@str): [`Str`](str::Str), the compact immutable string.
//! - [`timestamp`]: [`Timestamp`](timestamp::Timestamp), Discord's ISO 8601 dates.
//!
//! Bot authors normally reach these types through the `rda` crate.

pub mod id;
pub mod image_hash;
pub mod permissions;
pub mod secret;
pub mod str;
pub mod timestamp;
