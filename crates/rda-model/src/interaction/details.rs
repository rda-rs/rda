//! The top-level fields of an incoming interaction besides its `data`:
//! languages, the app's permissions, the context and the installations
//! that authorized it.

use super::read::{Field, Reader, enum_value};
use crate::application::ApplicationIntegrationType;
use crate::decode::DecodeReport;
use crate::generated::interaction::InteractionContextType;
use crate::id::{GuildId, UserId};
use crate::permissions::Permissions;
use crate::raw::RawValue;
use crate::user::Locale;

/// The top-level fields of an incoming interaction that describe where it
/// came from and what the app may do there, read in the second stage like
/// [`InteractionData`](super::InteractionData).
///
/// Read with [`parse`](Self::parse), which never fails: a field that is
/// absent or `null` is `None`, and a field that does not have the shape
/// RDA expects is `None` as well and counted in
/// [`unparsed_fields`](Self::unparsed_fields), so one odd field never
/// stops a command. The interaction's `entitlements` are read by the
/// `rda` crate, which knows the monetization types.
///
/// # Examples
///
/// ```
/// use rda_model::interaction::{InteractionContextType, InteractionDetails};
/// use rda_model::permissions::Permissions;
/// use rda_model::user::Locale;
///
/// let payload = serde_json::from_str(
///     r#"{"locale": "de", "guild_locale": "en-US", "app_permissions": "2048",
///         "context": 0, "authorizing_integration_owners": {"0": "81"},
///         "attachment_size_limit": 10485760}"#,
/// )
/// .unwrap();
/// let details = InteractionDetails::parse(&payload);
/// assert_eq!(details.locale, Some(Locale::De));
/// assert_eq!(details.app_permissions, Some(Permissions::SEND_MESSAGES));
/// assert_eq!(details.context, Some(InteractionContextType::Guild));
/// assert_eq!(details.authorizing_integration_owners.guild_id.unwrap().get(), 81);
/// assert_eq!(details.unparsed_fields(), 0);
/// ```
// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Structure"
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct InteractionDetails {
    /// The language the user has Discord set to. Discord sends it with
    /// every interaction but a PING; a tag RDA does not know is kept in
    /// [`Locale::Unknown`].
    pub locale: Option<Locale>,
    /// The server's preferred language, when the interaction came from a
    /// server.
    pub guild_locale: Option<Locale>,
    /// The permissions the app has where the interaction came from: in the
    /// channel of a server, or the fixed set Discord grants in DMs and
    /// group DMs (`ATTACH_FILES`, `EMBED_LINKS` and `MENTION_EVERYONE`,
    /// plus `USE_EXTERNAL_EMOJIS` in a DM with the bot).
    pub app_permissions: Option<Permissions>,
    /// Where the interaction was triggered: a server, a DM with the bot,
    /// or another DM or group DM.
    pub context: Option<InteractionContextType>,
    /// The installations of the app that authorized the interaction.
    pub authorizing_integration_owners: AuthorizingIntegrationOwners,
    /// The largest attachment, in bytes, a response may carry.
    pub attachment_size_limit: Option<u64>,
    unparsed: usize,
}

impl InteractionDetails {
    /// Reads the fields from `payload`, a whole interaction.
    ///
    /// Never fails: see the [type docs](Self). Use
    /// [`parse_reported`](Self::parse_reported) to count what was
    /// tolerated.
    pub fn parse(payload: &RawValue) -> Self {
        Self::parse_reported(payload, &mut DecodeReport::new())
    }

    /// Reads the fields like [`parse`](Self::parse) and adds what the read
    /// tolerated to `report` (see [`decode`](crate::decode)): a field that
    /// has a shape RDA cannot read counts as a
    /// [`MissingField`](crate::decode::Degradation::MissingField) of
    /// `InteractionDetails`, such as `InteractionDetails`/`app_permissions`,
    /// and locales, contexts and installation types this version does not
    /// know as an
    /// [`UnknownValue`](crate::decode::Degradation::UnknownValue). The
    /// value is the same as [`parse`](Self::parse) gives.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::decode::{DecodeReport, Degradation};
    /// use rda_model::interaction::InteractionDetails;
    ///
    /// let payload = serde_json::from_str(r#"{"locale": "de", "app_permissions": 2048}"#).unwrap();
    /// let mut report = DecodeReport::new();
    /// let details = InteractionDetails::parse_reported(&payload, &mut report);
    /// assert_eq!(details.app_permissions, None);
    /// let odd = Degradation::MissingField {
    ///     type_name: "InteractionDetails",
    ///     field: "app_permissions",
    /// };
    /// assert_eq!(report.count(odd), 1);
    /// ```
    pub fn parse_reported(payload: &RawValue, report: &mut DecodeReport) -> Self {
        let field = |key| Field::new("InteractionDetails", key, payload.get(key));
        let mut reader = Reader::default();
        let r = &mut reader;
        let size_limit = Field::new("InteractionDetails", "attachment_size_limit", None);
        let attachment_size_limit = r.int(field("attachment_size_limit"));
        let mut details = Self {
            locale: r.typed(field("locale")),
            guild_locale: r.typed(field("guild_locale")),
            app_permissions: r.permissions(field("app_permissions")),
            context: r.typed(field("context")),
            authorizing_integration_owners: AuthorizingIntegrationOwners::read(
                r,
                field("authorizing_integration_owners"),
            ),
            attachment_size_limit: attachment_size_limit.and_then(|limit| {
                let limit = u64::try_from(limit).ok();
                if limit.is_none() {
                    r.skip(&size_limit);
                }
                limit
            }),
            unparsed: 0,
        };
        details.unparsed = reader.finish(report);
        details
    }

    /// The number of fields (and owner entries) that could not be read:
    /// `0` when everything Discord sent was read.
    pub fn unparsed_fields(&self) -> usize {
        self.unparsed
    }
}

/// The installations of the app that authorized an interaction, from its
/// `authorizing_integration_owners`.
///
/// An installation is listed only when the app is installed that way, the
/// interaction's context supports it and, for a command, the command is
/// available for that installation type. With a user installation, the
/// [`user_install`](Self::user_install) is the user who installed the app,
/// who may differ from the user who clicked a button.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Authorizing Integration Owners Object"
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuthorizingIntegrationOwners {
    /// Whether the app's server installation authorized the interaction.
    pub guild_install: bool,
    /// The server of that installation. `None` when the interaction came
    /// from a DM with the bot (Discord sends `"0"` then) or the server
    /// installation did not authorize it.
    pub guild_id: Option<GuildId>,
    /// The user whose installation of the app authorized the interaction.
    pub user_install: Option<UserId>,
    /// Entries kept as Discord sent them so that writing the object back
    /// loses nothing: installation types RDA does not know, and IDs that
    /// could not be read.
    other: Vec<(String, String)>,
}

impl AuthorizingIntegrationOwners {
    /// Whether the installation of type `kind` authorized the interaction.
    pub fn includes(&self, kind: ApplicationIntegrationType) -> bool {
        match kind {
            ApplicationIntegrationType::GuildInstall => self.guild_install,
            ApplicationIntegrationType::UserInstall => self.user_install.is_some(),
            _ => false,
        }
    }

    /// Whether only the user installed the app, not the server the
    /// interaction is from. The bot is then no member there: it can answer
    /// the interaction, but not send to the channel by its ID, and Discord
    /// allows it [few followups](crate::limits::USER_INSTALL_FOLLOWUPS) for
    /// one interaction.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::interaction::InteractionDetails;
    /// use rda_model::limits::USER_INSTALL_FOLLOWUPS;
    ///
    /// /// How many pages of a list to send.
    /// fn pages(details: &InteractionDetails, wanted: usize) -> usize {
    ///     if details.authorizing_integration_owners.is_user_install_only() {
    ///         wanted.min(USER_INSTALL_FOLLOWUPS)
    ///     } else {
    ///         wanted
    ///     }
    /// }
    /// ```
    // discord: developers/interactions/receiving-and-responding.mdx, "Create
    // Followup Message".
    pub fn is_user_install_only(&self) -> bool {
        self.user_install.is_some() && !self.guild_install
    }

    /// Reads the map of installation types (`"0"`, `"1"`) to IDs. Keys of
    /// installation types RDA does not know are left out; entries that
    /// cannot be read are counted.
    fn read(r: &mut Reader, field: Field<'_>) -> Self {
        let mut owners = Self::default();
        let entries = match field.value() {
            None => return owners,
            Some(RawValue::Object(entries)) => entries,
            Some(_) => {
                r.skip(&field);
                return owners;
            }
        };
        for (key, value) in entries {
            let kind = key
                .parse::<i64>()
                .map(|kind| enum_value!(r, ApplicationIntegrationType, kind));
            match kind {
                Ok(ApplicationIntegrationType::GuildInstall) => {
                    owners.guild_install = true;
                    // `"0"` means a DM with the bot, not a malformed ID.
                    if value.as_str() != Some("0") {
                        owners.guild_id = r.id(field.with(Some(value)));
                    }
                }
                Ok(ApplicationIntegrationType::UserInstall) => {
                    owners.user_install = r.id(field.with(Some(value)));
                }
                Ok(_) => {}
                Err(_) => r.skip(&field),
            }
        }
        owners
    }
}

/// Written as Discord sends it: a map from installation type (`"0"`,
/// `"1"`) to ID, with `"0"` for a server installation used in a DM with the
/// bot.
impl serde_core::Serialize for AuthorizingIntegrationOwners {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap;
        let kept = |key: &str| self.other.iter().any(|(other, _)| other == key);
        let mut map = serializer.serialize_map(None)?;
        if self.guild_install && !kept("0") {
            match self.guild_id {
                Some(id) => map.serialize_entry("0", &id.to_string())?,
                None => map.serialize_entry("0", "0")?,
            }
        }
        if let Some(id) = self.user_install.filter(|_| !kept("1")) {
            map.serialize_entry("1", &id.to_string())?;
        }
        for (key, value) in &self.other {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// Read leniently, like the rest of the interaction: `"0"` for the server
/// installation means a DM with the bot, and an ID that cannot be read is
/// `None` instead of failing the whole object. Keys of installation types
/// RDA does not know, and unreadable IDs, are kept and written back
/// unchanged.
// discord: developers/interactions/receiving-and-responding.mdx
// (Authorizing Integration Owners Object)
impl<'de> serde_core::Deserialize<'de> for AuthorizingIntegrationOwners {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde_core::de::Visitor<'de> for Visitor {
            type Value = AuthorizingIntegrationOwners;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a map of installation types to IDs")
            }

            fn visit_map<A: serde_core::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut owners = AuthorizingIntegrationOwners::default();
                while let Some(key) = map.next_key::<IdText>()? {
                    let value = map.next_value::<IdText>()?;
                    let kind = key
                        .0
                        .parse::<i64>()
                        .map(ApplicationIntegrationType::from_value);
                    let read = match kind {
                        Ok(ApplicationIntegrationType::GuildInstall) => {
                            owners.guild_install = true;
                            owners.guild_id = value.0.parse().ok();
                            owners.guild_id.is_some() || value.0 == "0"
                        }
                        Ok(ApplicationIntegrationType::UserInstall) => {
                            owners.user_install = value.0.parse().ok();
                            owners.user_install.is_some()
                        }
                        _ => false,
                    };
                    if !read {
                        owners.other.push((key.0, value.0));
                    }
                }
                Ok(owners)
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// A key or ID value of the owners map: a string, or a number from
/// payloads that write IDs as numbers.
struct IdText(String);

impl<'de> serde_core::Deserialize<'de> for IdText {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde_core::de::Visitor<'_> for Visitor {
            type Value = IdText;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("an ID as a string or a number")
            }

            fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<IdText, E> {
                Ok(IdText(value.to_owned()))
            }

            fn visit_u64<E: serde_core::de::Error>(self, value: u64) -> Result<IdText, E> {
                Ok(IdText(value.to_string()))
            }

            fn visit_i64<E: serde_core::de::Error>(self, value: i64) -> Result<IdText, E> {
                Ok(IdText(value.to_string()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

// Parsed by its `Deserialize` impl inside generated types.
crate::de::plain!(AuthorizingIntegrationOwners);

#[cfg(test)]
mod tests {
    #[test]
    fn owners_deserialize_a_server_install_used_in_a_bot_dm() {
        let owners: AuthorizingIntegrationOwners =
            serde_json::from_str(r#"{"0": "0", "1": "42", "7": "9"}"#).unwrap();
        assert!(owners.guild_install);
        assert_eq!(owners.guild_id, None);
        assert_eq!(owners.user_install, Some(UserId::new(42).unwrap()));
        let json = serde_json::to_string(&owners).unwrap();
        assert_eq!(json, r#"{"0":"0","1":"42","7":"9"}"#);
        let back: AuthorizingIntegrationOwners = serde_json::from_str(&json).unwrap();
        assert_eq!(back, owners);
    }

    #[test]
    fn owners_deserialize_a_server_install_in_a_server() {
        let owners: AuthorizingIntegrationOwners = serde_json::from_str(r#"{"0": "81"}"#).unwrap();
        assert_eq!(owners.guild_id, Some(GuildId::new(81).unwrap()));
        assert_eq!(owners.user_install, None);
    }

    use super::*;

    fn parse(json: &str) -> InteractionDetails {
        InteractionDetails::parse(&serde_json::from_str(json).unwrap())
    }

    #[test]
    fn a_user_installed_command_in_a_dm() {
        // A user-installed app used in a group DM: no guild, the fixed
        // DM permissions, and the user who installed it.
        let details = parse(
            r#"{"id": "1", "application_id": "2", "type": 2, "token": "t", "version": 1,
                "locale": "en-GB", "app_permissions": "180224", "context": 2,
                "authorizing_integration_owners": {"1": "42"},
                "attachment_size_limit": 10485760, "entitlements": []}"#,
        );
        assert_eq!(details.locale, Some(Locale::EnGb));
        assert_eq!(details.guild_locale, None);
        assert_eq!(
            details.app_permissions,
            Some(
                Permissions::ATTACH_FILES
                    | Permissions::EMBED_LINKS
                    | Permissions::MENTION_EVERYONE
            )
        );
        assert_eq!(
            details.context,
            Some(InteractionContextType::PrivateChannel)
        );
        let owners = &details.authorizing_integration_owners;
        assert_eq!(owners.user_install.map(UserId::get), Some(42));
        assert!(owners.includes(ApplicationIntegrationType::UserInstall));
        assert!(!owners.includes(ApplicationIntegrationType::GuildInstall));
        assert!(owners.is_user_install_only());
        assert_eq!(details.attachment_size_limit, Some(10_485_760));
        assert_eq!(details.unparsed_fields(), 0);
    }

    #[test]
    fn a_guild_install_used_in_a_dm_with_the_bot_has_no_guild() {
        let details =
            parse(r#"{"context": 1, "authorizing_integration_owners": {"0": "0", "7": "5"}}"#);
        let owners = &details.authorizing_integration_owners;
        assert!(owners.guild_install && owners.guild_id.is_none());
        assert!(!owners.is_user_install_only());
        // An installation type RDA does not know is not an error.
        assert_eq!(details.unparsed_fields(), 0);
        assert_eq!(details.context, Some(InteractionContextType::BotDm));
    }

    #[test]
    fn malformed_fields_are_none_and_counted() {
        let details = parse(
            r#"{"locale": 5, "guild_locale": "xx-NEW", "app_permissions": "lots",
                "context": "guild", "authorizing_integration_owners": {"0": 81, "x": "1"},
                "attachment_size_limit": -1}"#,
        );
        assert_eq!(details.locale, None);
        // A tag RDA does not know is kept, not counted.
        assert_eq!(
            details.guild_locale.as_ref().map(Locale::value),
            Some("xx-NEW")
        );
        assert_eq!(details.app_permissions, None);
        assert_eq!(details.context, None);
        assert!(details.authorizing_integration_owners.guild_install);
        assert_eq!(details.authorizing_integration_owners.guild_id, None);
        assert_eq!(details.attachment_size_limit, None);
        assert_eq!(details.unparsed_fields(), 6);
        // Absent and null fields are simply `None`.
        let empty = parse(r#"{"locale": null}"#);
        assert_eq!(empty, InteractionDetails::default());
    }
}
