//! The IDs inside a guild template.

use std::fmt;

/// The ID of a role or channel inside a guild template.
///
/// A template holds a copy of its guild, whose roles and channels have small
/// numbers in place of their real IDs. They tie the parts of one template
/// together, such as a channel to its category
/// ([`GuildTemplateChannel::parent_id`](super::GuildTemplateChannel::parent_id))
/// or a permission overwrite to its role, and mean nothing outside of it:
/// no request takes one.
///
/// # Examples
///
/// ```
/// use rda_model::guild::{GuildTemplateChannel, GuildTemplateSnapshot};
///
/// /// The channels in the category `parent` of a template.
/// fn inside<'a>(
///     template: &'a GuildTemplateSnapshot,
///     parent: &'a GuildTemplateChannel,
/// ) -> impl Iterator<Item = &'a GuildTemplateChannel> {
///     let id = parent.id;
///     template
///         .channels
///         .iter()
///         .filter(move |channel| id.is_some() && channel.parent_id == id)
/// }
/// ```
// discord: developers/resources/guild-template.mdx, "Guild Template Object"
// (`serialized_source_guild`: "placeholder IDs are given as integers"; the
// example has the `@everyone` role with the ID 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlaceholderId(u64);

impl PlaceholderId {
    /// The `@everyone` role of the template.
    pub const EVERYONE: Self = Self(0);

    /// The placeholder with this number.
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for PlaceholderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Written as a number, as Discord sends it.
impl serde_core::Serialize for PlaceholderId {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.0)
    }
}

/// Read from a number, or from a number in a string, which is how Discord
/// writes real IDs.
impl<'de> serde_core::Deserialize<'de> for PlaceholderId {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde_core::de::Visitor<'_> for Visitor {
            type Value = PlaceholderId;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a placeholder ID (a non-negative integer)")
            }

            fn visit_u64<E: serde_core::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(PlaceholderId(value))
            }

            fn visit_i64<E: serde_core::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                u64::try_from(value)
                    .map(PlaceholderId)
                    .map_err(|_| E::invalid_value(serde_core::de::Unexpected::Signed(value), &self))
            }

            fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                value
                    .parse()
                    .map(PlaceholderId)
                    .map_err(|_| E::invalid_value(serde_core::de::Unexpected::Str(value), &self))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

crate::de::plain!(PlaceholderId);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guild::GuildTemplateSnapshot;
    use crate::permissions::Permissions;

    // discord: developers/resources/guild-template.mdx, "Example Guild
    // Template Object", with overwrites and what the schema requires.
    const SNAPSHOT: &str = r#"{
        "name": "Friends & Family", "description": null, "region": "us-west",
        "verification_level": 0, "default_message_notifications": 0,
        "explicit_content_filter": 0, "preferred_locale": "en-US", "afk_timeout": 300,
        "roles": [
            {"id": 0, "name": "@everyone", "permissions": "104324689", "color": 0,
             "colors": null, "hoist": false, "mentionable": false, "icon": null,
             "unicode_emoji": null},
            {"id": 1, "name": "Family", "permissions": "0", "color": 0, "colors": null,
             "hoist": false, "mentionable": false, "icon": null, "unicode_emoji": null}
        ],
        "channels": [
            {"name": "Text Channels", "position": 1, "topic": null, "bitrate": 64000,
             "user_limit": 0, "nsfw": false, "rate_limit_per_user": 0, "parent_id": null,
             "permission_overwrites": [], "id": 1, "type": 4},
            {"name": "family", "position": 1, "topic": null, "bitrate": 64000,
             "user_limit": 0, "nsfw": false, "rate_limit_per_user": 0, "parent_id": 1,
             "permission_overwrites": [
                {"id": 0, "type": 0, "allow": "0", "deny": "1024"},
                {"id": "1", "type": 0, "allow": "1024", "deny": "0"}
             ], "id": 2, "type": 0}
        ],
        "afk_channel_id": null, "system_channel_id": 2, "system_channel_flags": 0,
        "icon_hash": "a_1269e74af4df7417b13759eae50c83dc"
    }"#;

    #[test]
    fn a_template_with_an_everyone_overwrite_reads_and_writes_back() {
        let snapshot: GuildTemplateSnapshot = serde_json::from_str(SNAPSHOT).unwrap();
        assert_eq!(snapshot.roles[0].id, PlaceholderId::EVERYONE);
        let channel = &snapshot.channels[1];
        assert_eq!(channel.parent_id, snapshot.channels[0].id);
        assert_eq!(snapshot.system_channel_id, channel.id);
        let hidden = &channel.permission_overwrites[0];
        assert_eq!(hidden.id, PlaceholderId::EVERYONE);
        assert_eq!(hidden.deny, Permissions::VIEW_CHANNEL);
        assert_eq!(channel.permission_overwrites[1].id, snapshot.roles[1].id);
        assert!(snapshot.icon_hash.is_some());

        let written = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(written["channels"][1]["permission_overwrites"][0]["id"], 0);
        assert_eq!(written["system_channel_id"], 2);
    }

    #[test]
    fn negative_and_other_values_are_refused() {
        for wrong in ["-1", "1.5", "\"x\"", "null"] {
            assert!(
                serde_json::from_str::<PlaceholderId>(wrong).is_err(),
                "{wrong}"
            );
        }
        assert_eq!(PlaceholderId::new(3).to_string(), "3");
    }
}
