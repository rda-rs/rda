//! Unknown fields: object keys Discord sent that RDA's models have no field
//! for, listed by where they sit in the payload.
//!
//! The model skips such a key while parsing (unless the `retain-unknown`
//! feature keeps it), so the typed value cannot tell that it was there. The
//! contract bot therefore parses the raw JSON of every REST response a
//! second time, into the same model type, through [`serde_ignored`], which
//! reports the path of each value the model skipped. [`ignored_paths`] does
//! that for one document; [`scan_response`] picks the model type from the
//! route a response answered.
//!
//! The paths carry no values. They are normalized so that repeats collapse
//! and nothing identifying is kept (see [`normalize`]): array indices become
//! `[]`, and object keys that are not plain field names (the snowflake keys
//! of ID-keyed maps, for example) become `{}`.
//!
//! Unknown fields are a warning, not a failure: Discord adds fields all the
//! time and RDA keeps working without them. They are listed in the report
//! but never change whether a run passes.
//!
//! # Limits
//!
//! - With the `retain-unknown` feature the model keeps unknown keys in each
//!   struct's `extra` field instead of skipping them, so this listing stays
//!   empty and the keys are reported as drift instead.
//! - Union types (a type whose variant depends on a field such as `type`,
//!   like `Channel` or `MessageComponent`) keep keys no variant knows for
//!   their `Unknown` variant, and some buffer fields whose type differs
//!   between variants as raw JSON and parse them separately. Neither is
//!   skipped through the wrapped parser, so unknown keys at those places are
//!   not listed. [`UNTRACEABLE_TYPES`] names the union types of the
//!   payloads the contract bot reads.
//! - Gateway dispatches are not listed: the client hands out typed events
//!   only, not the frames they came from.

use std::collections::{BTreeMap, BTreeSet};

use rda_model::application::PrivateApplication;
use rda_model::channel::{Channel, Thread};
use rda_model::gateway::GatewayBot;
use rda_model::guild::GuildWithCounts;
use rda_model::interaction::ApplicationCommand;
use rda_model::message::{Message, PinnedMessages};
use rda_model::user::UserPii;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Model types among the payloads the contract bot reads whose unknown keys
/// [`serde_ignored`] cannot see, because their parser keeps those keys or
/// re-parses buffered raw JSON (see the [module docs](self)).
pub const UNTRACEABLE_TYPES: &[&str] = &[
    "Channel",
    "MessageComponent",
    "ActionRowChild",
    "ContainerChild",
    "SectionAccessory",
    "ApplicationCommandOption",
    "SubcommandOption",
    "InteractionMetadata",
    "Sticker",
];

/// An unknown field seen in one response.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct UnknownField {
    /// The model type the response was parsed into, such as `Message`; a
    /// list response names its element type and its paths start with `[]`.
    #[serde(rename = "type")]
    pub type_name: String,
    /// The normalized path of the unknown key from the top of the
    /// response, such as `embeds[].future_field`.
    pub path: String,
    /// The response it was seen in: the method and route template, such as
    /// `GET /users/@me`.
    pub source: String,
}

/// The paths of the values `T`'s parser skipped in `json`, normalized and
/// de-duplicated, in sorted order.
///
/// # Errors
///
/// The parser's message when `json` does not parse as `T`. It may quote a
/// value from the document, so it must not go into a report unredacted.
pub fn ignored_paths<T: DeserializeOwned>(json: &[u8]) -> Result<Vec<String>, String> {
    let mut paths = BTreeSet::new();
    let mut deserializer = serde_json::Deserializer::from_slice(json);
    serde_ignored::deserialize::<_, _, T>(&mut deserializer, |path| {
        paths.insert(normalize(&path));
    })
    .map_err(|error| error.to_string())?;
    Ok(paths.into_iter().collect())
}

/// A [`serde_ignored`] path as text without values or indices: object keys
/// joined with `.`, every array index written as `[]`, and every object key
/// that is not a plain field name written as `{}`.
///
/// A plain field name is a non-empty run of ASCII letters, digits, `_` and
/// `-` that is not all digits. Discord's field names always are; the
/// snowflake keys of ID-keyed maps (such as `resolved.users`) never are.
/// Option and newtype layers add nothing to the path. The top level is the
/// empty string.
pub fn normalize(path: &serde_ignored::Path<'_>) -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut current = path;
    loop {
        match current {
            serde_ignored::Path::Root => break,
            serde_ignored::Path::Seq { parent, .. } => {
                segments.push("[]".to_owned());
                current = parent;
            }
            serde_ignored::Path::Map { parent, key } => {
                let key = if is_field_name(key) {
                    key.clone()
                } else {
                    "{}".to_owned()
                };
                segments.push(key);
                current = parent;
            }
            serde_ignored::Path::Some { parent }
            | serde_ignored::Path::NewtypeStruct { parent }
            | serde_ignored::Path::NewtypeVariant { parent } => current = parent,
        }
    }
    let mut out = String::new();
    for segment in segments.iter().rev() {
        if segment != "[]" && !out.is_empty() {
            out.push('.');
        }
        out.push_str(segment);
    }
    out
}

/// Whether `key` reads as a field name rather than as data (see
/// [`normalize`]).
fn is_field_name(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        && !key.bytes().all(|byte| byte.is_ascii_digit())
}

/// The model type name and ignored paths of `json` parsed as `T`.
fn scan_as<T: DeserializeOwned>(
    type_name: &'static str,
    json: &[u8],
) -> Result<(&'static str, Vec<String>), String> {
    ignored_paths::<T>(json).map(|paths| (type_name, paths))
}

/// The unknown fields of a REST response body that answered `route` (the
/// method and route template, as the recorder writes it).
///
/// Returns `None` for a route whose response the contract bot does not
/// read as a model (no table entry), and an error message when the body
/// does not parse as the route's model type; the typed call fails then too,
/// so the check reports it.
pub fn scan_response(route: &str, body: &[u8]) -> Option<Result<Vec<UnknownField>, String>> {
    let scanned = match route {
        "GET /users/@me" => scan_as::<UserPii>("UserPii", body),
        "GET /applications/@me" => scan_as::<PrivateApplication>("PrivateApplication", body),
        "GET /guilds/{guild_id}" => scan_as::<GuildWithCounts>("GuildWithCounts", body),
        "GET /guilds/{guild_id}/channels" => scan_as::<Vec<Channel>>("Channel", body),
        "POST /channels/{channel_id}/messages"
        | "PATCH /channels/{channel_id}/messages/{message_id}" => {
            scan_as::<Message>("Message", body)
        }
        "GET /channels/{channel_id}/messages/pins" => {
            scan_as::<PinnedMessages>("PinnedMessages", body)
        }
        "POST /channels/{channel_id}/messages/{message_id}/threads" => {
            scan_as::<Thread>("Thread", body)
        }
        "DELETE /channels/{channel_id}" => scan_as::<Channel>("Channel", body),
        "GET /applications/{application_id}/commands"
        | "GET /applications/{application_id}/guilds/{guild_id}/commands"
        | "PUT /applications/{application_id}/guilds/{guild_id}/commands" => {
            scan_as::<Vec<ApplicationCommand>>("ApplicationCommand", body)
        }
        "GET /gateway/bot" => scan_as::<GatewayBot>("GatewayBot", body),
        _ => return None,
    };
    Some(scanned.map(|(type_name, paths)| {
        paths
            .into_iter()
            .map(|path| UnknownField {
                type_name: type_name.to_owned(),
                path,
                source: route.to_owned(),
            })
            .collect()
    }))
}

/// Unknown fields across walks, counted by type and path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnknownFieldTally {
    /// By (type, path): the first sighting and the count.
    seen: BTreeMap<(String, String), (UnknownField, u64)>,
}

impl UnknownFieldTally {
    /// Counts one sighting of `field`; the source of the first sighting is
    /// kept.
    pub fn add(&mut self, field: &UnknownField) {
        let entry = self
            .seen
            .entry((field.type_name.clone(), field.path.clone()))
            .or_insert_with(|| (field.clone(), 0));
        entry.1 += 1;
    }

    /// Each distinct unknown field (with the source of its first sighting)
    /// and how often it was seen, sorted by type and path.
    pub fn entries(&self) -> impl Iterator<Item = (&UnknownField, u64)> {
        self.seen.values().map(|(field, count)| (field, *count))
    }

    /// The number of distinct unknown fields.
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// Whether nothing was counted.
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path built by hand, for [`normalize`].
    fn render(keys: &[Option<&str>]) -> String {
        fn build(parent: &serde_ignored::Path<'_>, rest: &[Option<&str>]) -> String {
            match rest.split_first() {
                None => normalize(parent),
                Some((Some(key), rest)) => build(
                    &serde_ignored::Path::Map {
                        parent,
                        key: (*key).to_owned(),
                    },
                    rest,
                ),
                Some((None, rest)) => build(
                    &serde_ignored::Path::Some {
                        parent: &serde_ignored::Path::Seq { parent, index: 7 },
                    },
                    rest,
                ),
            }
        }
        build(&serde_ignored::Path::Root, keys)
    }

    #[test]
    fn paths_lose_indices_and_data_keys() {
        assert_eq!(render(&[]), "");
        assert_eq!(render(&[Some("future")]), "future");
        assert_eq!(
            render(&[Some("embeds"), None, Some("author"), Some("new_key")]),
            "embeds[].author.new_key"
        );
        assert_eq!(render(&[None, Some("x")]), "[].x");
        assert_eq!(
            render(&[Some("users"), Some("80351110224678912"), Some("x")]),
            "users.{}.x"
        );
        assert_eq!(render(&[Some("a b"), Some("")]), "{}.{}");
        assert_eq!(
            render(&[Some("en-US"), Some("two_words")]),
            "en-US.two_words"
        );
    }

    // With `retain-unknown` the model keeps unknown keys instead of skipping
    // them, so nothing is listed; the tests below need the default build.

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn a_user_lists_its_unknown_keys_and_nested_ones() {
        let json = br#"{"id": "80351110224678912", "username": "Nelly", "discriminator": "0",
            "avatar": null, "future_flag": true, "future_object": {"inner": 1},
            "primary_guild": {"identity_guild_id": "1", "tag": "ABC", "new_badge": "x"}}"#;
        let paths = ignored_paths::<rda_model::user::User>(json).unwrap();
        assert_eq!(
            paths,
            ["future_flag", "future_object", "primary_guild.new_badge"]
        );
    }

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn a_known_payload_lists_nothing() {
        let json = br#"{"id": "80351110224678912", "username": "Nelly", "discriminator": "0",
            "avatar": null, "global_name": null}"#;
        assert!(
            ignored_paths::<rda_model::user::User>(json)
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn a_message_lists_keys_inside_arrays_once() {
        let json = br#"{"id": "1", "channel_id": "2", "author": {"id": "3", "username": "a",
            "discriminator": "0", "avatar": null, "author_extra": 5}, "content": "hi",
            "timestamp": "2026-01-01T00:00:00Z", "tts": false, "mention_everyone": false,
            "mentions": [], "mention_roles": [], "pinned": false, "type": 0,
            "embeds": [{"type": "rich", "title": "a", "embed_extra": 1,
                        "author": {"name": "n", "deep_extra": []}},
                       {"type": "rich", "embed_extra": 2}],
            "attachments": [], "message_extra": null}"#;
        let paths = ignored_paths::<Message>(json).unwrap();
        assert_eq!(
            paths,
            [
                "author.author_extra",
                "embeds[].author.deep_extra",
                "embeds[].embed_extra",
                "message_extra",
            ]
        );
    }

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn a_guild_lists_keys_of_its_roles() {
        let json = br#"{"id": "197038439483310086", "name": "Contract", "icon": null,
            "splash": null, "discovery_splash": null, "owner_id": "80351110224678912",
            "afk_channel_id": null, "afk_timeout": 60, "verification_level": 0,
            "default_message_notifications": 0, "explicit_content_filter": 0,
            "roles": [{"id": "197038439483310086", "name": "@everyone", "color": 0,
                       "hoist": false, "position": 0, "permissions": "0", "managed": false,
                       "mentionable": false, "flags": 0, "role_extra": "x",
                       "colors": {"primary_color": 0, "secondary_color": null,
                                  "tertiary_color": null},
                       "tags": {"bot_id": "1", "tag_extra": 1}}],
            "emojis": [], "features": [], "mfa_level": 0, "application_id": null,
            "system_channel_id": null, "system_channel_flags": 0, "rules_channel_id": null,
            "vanity_url_code": null, "description": null, "banner": null, "premium_tier": 0,
            "preferred_locale": "en-US", "public_updates_channel_id": null, "nsfw_level": 0,
            "premium_progress_bar_enabled": false, "safety_alerts_channel_id": null,
            "guild_extra": {"a": 1}}"#;
        let paths = ignored_paths::<rda_model::guild::Guild>(json).unwrap();
        assert_eq!(
            paths,
            [
                "guild_extra",
                "roles[].role_extra",
                "roles[].tags.tag_extra"
            ]
        );
    }

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn id_keyed_maps_collapse_their_keys() {
        let json = br#"{"users": {
            "80351110224678912": {"id": "80351110224678912", "username": "a",
                "discriminator": "0", "user_extra": 1},
            "41771983423143937": {"id": "41771983423143937", "username": "b",
                "discriminator": "0", "user_extra": 2}},
            "resolved_extra": true}"#;
        let paths = ignored_paths::<rda_model::interaction::ResolvedObjects>(json).unwrap();
        assert_eq!(paths, ["resolved_extra", "users.{}.user_extra"]);
        assert!(paths.iter().all(|path| !path.contains("8035")));
    }

    #[cfg(not(feature = "retain-unknown"))]
    #[test]
    fn responses_are_scanned_by_route() {
        let body = br#"[{"id": "1", "guild_id": "2", "type": 0, "name": "general",
            "position": 0, "flags": 0, "permission_overwrites": [], "nsfw": false,
            "channel_extra": 1}]"#;
        // `Channel` is a union: its unknown keys are kept for the unknown
        // variant, not skipped, so they are not listed.
        assert_eq!(
            scan_response("GET /guilds/{guild_id}/channels", body),
            Some(Ok(Vec::new()))
        );
        let body = br#"{"id": "3", "username": "bot", "discriminator": "0", "avatar": null,
            "global_name": null, "flags": 0, "public_flags": 0, "mfa_enabled": true,
            "locale": "en-US", "new": 1}"#;
        assert_eq!(
            scan_response("GET /users/@me", body),
            Some(Ok(vec![UnknownField {
                type_name: "UserPii".to_owned(),
                path: "new".to_owned(),
                source: "GET /users/@me".to_owned(),
            }]))
        );
        assert_eq!(
            scan_response("DELETE /channels/{channel_id}/pins", b"{}"),
            None
        );
        assert!(matches!(
            scan_response("GET /users/@me", b"[1]"),
            Some(Err(_))
        ));
    }

    #[test]
    fn the_tally_counts_by_type_and_path() {
        let field = |path: &str, source: &str| UnknownField {
            type_name: "Message".to_owned(),
            path: path.to_owned(),
            source: source.to_owned(),
        };
        let mut tally = UnknownFieldTally::default();
        tally.add(&field("b", "first"));
        tally.add(&field("a", "second"));
        tally.add(&field("b", "third"));
        let entries: Vec<(&str, &str, u64)> = tally
            .entries()
            .map(|(field, count)| (field.path.as_str(), field.source.as_str(), count))
            .collect();
        assert_eq!(entries, [("a", "second", 1), ("b", "first", 2)]);
        assert_eq!(tally.len(), 2);
        assert!(!tally.is_empty());
    }
}
