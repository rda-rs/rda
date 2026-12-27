//! Linked roles: the application's role connection metadata records and the
//! role connection it attaches to each user.
//!
//! A server can require a role connection value for a role ("linked role").
//! The application declares which values it provides with up to five
//! [`RoleConnectionMetadata`] records, registered once with the bot token
//! ([`Api::update_application_role_connections_metadata`](crate::client::Api::update_application_role_connections_metadata)); it then stores
//! each user's values as a [`RoleConnection`] with the user's access token
//! ([`OAuthHttp::update_application_user_role_connection`](super::OAuthHttp::update_application_user_role_connection)).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rda_model::application::{ApplicationRoleConnectionsMetadataItem, MetadataItemType};
use rda_model::id::ApplicationId;
use rda_model::limits::{
    ROLE_CONNECTION_METADATA_DESCRIPTION, ROLE_CONNECTION_METADATA_KEY,
    ROLE_CONNECTION_METADATA_NAME, ROLE_CONNECTION_METADATA_RECORDS,
    ROLE_CONNECTION_METADATA_VALUE, ROLE_CONNECTION_PLATFORM_NAME,
    ROLE_CONNECTION_PLATFORM_USERNAME,
};
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::user::Locale;
use serde_core::ser::{Serialize, SerializeMap, Serializer};

use crate::client::Api;
use crate::request::{Request, join};
use crate::route::{Major, Method, Route, RouteKind};

/// One role connection metadata record: a value the application stores for
/// each user, and how servers compare it with the value a role requires.
///
/// # Examples
///
/// ```
/// use rda_http::oauth::RoleConnectionMetadata;
/// use rda_model::application::MetadataItemType;
/// use rda_model::user::Locale;
///
/// let level = RoleConnectionMetadata::new(
///     MetadataItemType::IntegerGreaterThanEqual,
///     "level",
///     "Level",
///     "Reached at least this level",
/// )
/// .name_localization(Locale::De, "Stufe");
/// assert!(level.validate().is_ok());
/// ```
// discord: developers/resources/application-role-connection-metadata.mdx,
// "Application Role Connection Metadata Structure"
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct RoleConnectionMetadata {
    kind: MetadataItemType,
    key: Str,
    name: Str,
    name_localizations: BTreeMap<Locale, Str>,
    description: Str,
    description_localizations: BTreeMap<Locale, Str>,
}

impl RoleConnectionMetadata {
    /// A record of type `kind` under `key` (1 to 50 characters of `a-z`,
    /// `0-9` and `_`), shown to server admins as `name` (1 to 100
    /// characters) with `description` (1 to 200 characters).
    pub fn new(
        kind: MetadataItemType,
        key: impl Into<Str>,
        name: impl Into<Str>,
        description: impl Into<Str>,
    ) -> Self {
        Self {
            kind,
            key: key.into(),
            name: name.into(),
            name_localizations: BTreeMap::new(),
            description: description.into(),
            description_localizations: BTreeMap::new(),
        }
    }

    /// Adds the name in the language `locale`. Setting a language twice keeps the last value.
    pub fn name_localization(mut self, locale: Locale, name: impl Into<Str>) -> Self {
        self.name_localizations.insert(locale, name.into());
        self
    }

    /// Adds the description in `locale`. Setting a language twice keeps the
    /// last value.
    pub fn description_localization(mut self, locale: Locale, description: impl Into<Str>) -> Self {
        self.description_localizations
            .insert(locale, description.into());
        self
    }

    /// The record's key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Checks the record against Discord's limits.
    ///
    /// # Errors
    ///
    /// Returns a [`LinkedRolesError`] for an invalid key or a name,
    /// description or translation that is empty or too long.
    pub fn validate(&self) -> Result<(), LinkedRolesError> {
        check_key(&self.key)?;
        let key = &self.key;
        let names = std::iter::once(&self.name).chain(self.name_localizations.values());
        for name in names {
            check_length(key, "name", name, ROLE_CONNECTION_METADATA_NAME)?;
        }
        let descriptions =
            std::iter::once(&self.description).chain(self.description_localizations.values());
        for description in descriptions {
            check_length(
                key,
                "description",
                description,
                ROLE_CONNECTION_METADATA_DESCRIPTION,
            )?;
        }
        Ok(())
    }
}

/// A registered record, read back from Discord, as a record to register
/// again (for example to add one record to the existing ones).
impl From<&ApplicationRoleConnectionsMetadataItem> for RoleConnectionMetadata {
    fn from(item: &ApplicationRoleConnectionsMetadataItem) -> Self {
        Self {
            kind: item.kind,
            key: item.key.clone(),
            name: item.name.clone(),
            name_localizations: item.name_localizations.clone().unwrap_or_default(),
            description: item.description.clone(),
            description_localizations: item.description_localizations.clone().unwrap_or_default(),
        }
    }
}

impl Serialize for RoleConnectionMetadata {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("type", &self.kind)?;
        map.serialize_entry("key", &self.key)?;
        map.serialize_entry("name", &self.name)?;
        if !self.name_localizations.is_empty() {
            map.serialize_entry("name_localizations", &self.name_localizations)?;
        }
        map.serialize_entry("description", &self.description)?;
        if !self.description_localizations.is_empty() {
            map.serialize_entry("description_localizations", &self.description_localizations)?;
        }
        map.end()
    }
}

/// The role connection an application attaches to a user: the user's name
/// on the application's platform and the metadata values servers compare.
///
/// Values are strings on the wire; [`integer`](Self::integer),
/// [`boolean`](Self::boolean) and [`datetime`](Self::datetime) write them
/// in the form the matching [`MetadataItemType`] expects. Keys must be ones
/// registered as [`RoleConnectionMetadata`].
///
/// # Examples
///
/// ```
/// use rda_http::oauth::RoleConnection;
///
/// let connection = RoleConnection::new()
///     .platform_name("Example Game")
///     .platform_username("Nelly")
///     .integer("level", 42)
///     .boolean("verified", true);
/// assert!(connection.validate().is_ok());
/// ```
// discord: developers/resources/user.mdx, "Update Current User Application
// Role Connection" (JSON Params)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct RoleConnection {
    platform_name: Option<Str>,
    platform_username: Option<Str>,
    metadata: BTreeMap<Str, Str>,
}

impl RoleConnection {
    /// An empty role connection; set its parts with the other methods.
    /// The values are always sent, as an empty object when none is set.
    pub fn new() -> Self {
        Self::default()
    }

    /// The name of the platform, shown on the user's profile (at most 50
    /// characters).
    pub fn platform_name(mut self, name: impl Into<Str>) -> Self {
        self.platform_name = Some(name.into());
        self
    }

    /// The user's name on the platform (at most 100 characters).
    pub fn platform_username(mut self, username: impl Into<Str>) -> Self {
        self.platform_username = Some(username.into());
        self
    }

    /// Sets the value of the metadata record `key` as written (1 to 100
    /// characters). Setting a key twice keeps the last value.
    pub fn metadata(mut self, key: impl Into<Str>, value: impl Into<Str>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// Sets an integer value, for the `Integer*` metadata types.
    pub fn integer(self, key: impl Into<Str>, value: i64) -> Self {
        self.metadata(key, value.to_string())
    }

    /// Sets a boolean value (`1` or `0`), for the `Boolean*` metadata
    /// types.
    // discord: developers/resources/application-role-connection-metadata.mdx,
    // "Application Role Connection Metadata Type" (BOOLEAN_*: integer, 1)
    pub fn boolean(self, key: impl Into<Str>, value: bool) -> Self {
        self.metadata(key, if value { "1" } else { "0" })
    }

    /// Sets a date and time (an ISO 8601 string), for the `Datetime*`
    /// metadata types.
    pub fn datetime(self, key: impl Into<Str>, value: Timestamp) -> Self {
        self.metadata(key, value.to_string())
    }

    /// Checks the connection against Discord's limits.
    ///
    /// # Errors
    ///
    /// Returns a [`LinkedRolesError`] for a platform name or username that
    /// is too long, more values than an application can have records, an
    /// invalid key, or an empty or too long value.
    pub fn validate(&self) -> Result<(), LinkedRolesError> {
        let too_long = |text: &Option<Str>, limit: usize| {
            text.as_ref()
                .is_some_and(|text| text.chars().count() > limit)
        };
        if too_long(&self.platform_name, ROLE_CONNECTION_PLATFORM_NAME) {
            return Err(LinkedRolesError::PlatformNameTooLong);
        }
        if too_long(&self.platform_username, ROLE_CONNECTION_PLATFORM_USERNAME) {
            return Err(LinkedRolesError::PlatformUsernameTooLong);
        }
        if self.metadata.len() > ROLE_CONNECTION_METADATA_RECORDS {
            return Err(LinkedRolesError::TooManyRecords {
                count: self.metadata.len(),
            });
        }
        for (key, value) in &self.metadata {
            check_key(key)?;
            check_length(key, "value", value, ROLE_CONNECTION_METADATA_VALUE)?;
        }
        Ok(())
    }
}

impl Serialize for RoleConnection {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(name) = &self.platform_name {
            map.serialize_entry("platform_name", name)?;
        }
        if let Some(username) = &self.platform_username {
            map.serialize_entry("platform_username", username)?;
        }
        map.serialize_entry("metadata", &self.metadata)?;
        map.end()
    }
}

/// Checks a metadata key: 1 to 50 characters of `a-z`, `0-9` and `_`.
// discord: developers/resources/application-role-connection-metadata.mdx,
// "Application Role Connection Metadata Structure" (key)
fn check_key(key: &str) -> Result<(), LinkedRolesError> {
    let valid = (1..=ROLE_CONNECTION_METADATA_KEY).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if valid {
        Ok(())
    } else {
        Err(LinkedRolesError::InvalidKey {
            key: key.to_owned(),
        })
    }
}

fn check_length(
    key: &str,
    field: &'static str,
    text: &str,
    max: usize,
) -> Result<(), LinkedRolesError> {
    let length = text.chars().count();
    if (1..=max).contains(&length) {
        Ok(())
    } else {
        Err(LinkedRolesError::Length {
            key: key.to_owned(),
            field,
            length,
            max,
        })
    }
}

/// A role connection or metadata record breaks one of Discord's limits;
/// returned by [`RoleConnectionMetadata::validate`] and
/// [`RoleConnection::validate`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinkedRolesError {
    /// More than five records or values: an application can have at most
    /// five metadata records.
    #[non_exhaustive]
    TooManyRecords {
        /// How many there were.
        count: usize,
    },
    /// A key is empty, longer than 50 characters, or has characters other
    /// than `a-z`, `0-9` and `_`.
    #[non_exhaustive]
    InvalidKey {
        /// The key.
        key: String,
    },
    /// Two records have the same key.
    #[non_exhaustive]
    DuplicateKey {
        /// The key.
        key: String,
    },
    /// A name, description, translation or value is empty or too long.
    #[non_exhaustive]
    Length {
        /// The key of the record or value.
        key: String,
        /// Which text: `"name"`, `"description"` or `"value"`.
        field: &'static str,
        /// Its length in characters.
        length: usize,
        /// The most characters allowed.
        max: usize,
    },
    /// The platform name is longer than 50 characters.
    PlatformNameTooLong,
    /// The platform username is longer than 100 characters.
    PlatformUsernameTooLong,
}

impl fmt::Display for LinkedRolesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyRecords { count } => write!(
                f,
                "{count} role connection metadata entries; an application can have at most \
                 {ROLE_CONNECTION_METADATA_RECORDS}"
            ),
            Self::InvalidKey { key } => write!(
                f,
                "invalid role connection metadata key {key:?}: use 1 to \
                 {ROLE_CONNECTION_METADATA_KEY} characters of a-z, 0-9 and _"
            ),
            Self::DuplicateKey { key } => write!(
                f,
                "two role connection metadata records use the key {key:?}; keys must be unique"
            ),
            Self::Length {
                key,
                field,
                length,
                max,
            } => write!(
                f,
                "the {field} of role connection metadata {key:?} has {length} characters; \
                 use 1 to {max}"
            ),
            Self::PlatformNameTooLong => write!(
                f,
                "the role connection's platform name is longer than \
                 {ROLE_CONNECTION_PLATFORM_NAME} characters; shorten it"
            ),
            Self::PlatformUsernameTooLong => write!(
                f,
                "the role connection's platform username is longer than \
                 {ROLE_CONNECTION_PLATFORM_USERNAME} characters; shorten it"
            ),
        }
    }
}

impl std::error::Error for LinkedRolesError {}

/// Checks a full set of metadata records, as
/// [`Api::update_application_role_connections_metadata`] sends them: at most
/// five, each within Discord's limits, and no key twice.
///
/// # Errors
///
/// The first [`LinkedRolesError`] found.
pub fn validate_records(records: &[RoleConnectionMetadata]) -> Result<(), LinkedRolesError> {
    if records.len() > ROLE_CONNECTION_METADATA_RECORDS {
        return Err(LinkedRolesError::TooManyRecords {
            count: records.len(),
        });
    }
    let mut keys = BTreeSet::new();
    for record in records {
        record.validate()?;
        if !keys.insert(record.key()) {
            return Err(LinkedRolesError::DuplicateKey {
                key: record.key().to_owned(),
            });
        }
    }
    Ok(())
}

impl<'a> Api<'a> {
    /// `PUT /applications/{application_id}/role-connections/metadata`
    /// (`update_application_role_connections_metadata`): replaces the
    /// application's role connection metadata records with `records` and
    /// returns them. Sent with the bot token.
    ///
    /// The records replace all existing ones: records left out are deleted,
    /// and an empty list removes them all. To add one, read the current
    /// records with
    /// [`get_application_role_connections_metadata`](Api::get_application_role_connections_metadata)
    /// and convert them with `RoleConnectionMetadata::from`.
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`](crate::error::HttpError::InvalidBody)
    /// without sending anything when the records break a limit (more than
    /// five, a duplicate or invalid key, a name or description that is empty
    /// or too long); the message is a [`LinkedRolesError`].
    // discord: developers/resources/application-role-connection-metadata.mdx,
    // "Update Application Role Connection Metadata Records"
    pub fn update_application_role_connections_metadata(
        self,
        application_id: ApplicationId,
        records: impl IntoIterator<Item = RoleConnectionMetadata>,
    ) -> Request<'a, Vec<ApplicationRoleConnectionsMetadataItem>> {
        let records: Vec<RoleConnectionMetadata> = records.into_iter().collect();
        let route = Route::new(
            Method::Put,
            "/applications/{application_id}/role-connections/metadata",
            Major::None,
            RouteKind::Standard,
            join(&[
                &"/applications/",
                &application_id.get(),
                &"/role-connections/metadata",
            ]),
        );
        let request = Request::new(self.http, route).json(&records);
        match validate_records(&records) {
            Ok(()) => request,
            Err(error) => request.fail(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(key: &str) -> RoleConnectionMetadata {
        RoleConnectionMetadata::new(MetadataItemType::BooleanEqual, key, "Name", "Description")
    }

    #[test]
    fn records_serialize_like_discord_expects() {
        let json = serde_json::to_string(&record("verified").name_localization(Locale::De, "Name"))
            .unwrap();
        assert_eq!(
            json,
            r#"{"type":7,"key":"verified","name":"Name","name_localizations":{"de":"Name"},"description":"Description"}"#
        );
    }

    #[test]
    fn record_limits_are_checked() {
        assert!(validate_records(&[record("a"), record("b_2")]).is_ok());
        let six: Vec<_> = (0..6).map(|i| record(&format!("k{i}"))).collect();
        assert_eq!(
            validate_records(&six),
            Err(LinkedRolesError::TooManyRecords { count: 6 })
        );
        assert_eq!(
            validate_records(&[record("a"), record("a")]),
            Err(LinkedRolesError::DuplicateKey { key: "a".into() })
        );
        for key in ["", "Level", "with-dash", &"k".repeat(51)] {
            assert!(
                matches!(
                    record(key).validate(),
                    Err(LinkedRolesError::InvalidKey { .. })
                ),
                "{key}"
            );
        }
        let long = RoleConnectionMetadata::new(
            MetadataItemType::IntegerEqual,
            "level",
            "Level",
            "d".repeat(201),
        );
        assert!(matches!(
            long.validate(),
            Err(LinkedRolesError::Length {
                field: "description",
                length: 201,
                max: 200,
                ..
            })
        ));
        let empty_translation = record("level").name_localization(Locale::De, "");
        assert!(matches!(
            empty_translation.validate(),
            Err(LinkedRolesError::Length {
                field: "name",
                length: 0,
                ..
            })
        ));
    }

    #[test]
    fn connections_write_typed_values_and_check_limits() {
        let at = Timestamp::from_unix_millis(1_420_070_400_000).unwrap();
        let connection = RoleConnection::new()
            .platform_name("Example Game")
            .integer("level", -3)
            .boolean("verified", false)
            .datetime("since", at);
        assert_eq!(
            serde_json::to_string(&connection).unwrap(),
            r#"{"platform_name":"Example Game","metadata":{"level":"-3","since":"2015-01-01T00:00:00.000+00:00","verified":"0"}}"#
        );
        assert!(connection.validate().is_ok());
        assert_eq!(
            RoleConnection::new()
                .platform_name("n".repeat(51))
                .validate(),
            Err(LinkedRolesError::PlatformNameTooLong)
        );
        assert_eq!(
            RoleConnection::new()
                .platform_username("n".repeat(101))
                .validate(),
            Err(LinkedRolesError::PlatformUsernameTooLong)
        );
        assert!(matches!(
            RoleConnection::new().metadata("level", "").validate(),
            Err(LinkedRolesError::Length { field: "value", .. })
        ));
        let six = (0..6).fold(RoleConnection::new(), |c, i| c.integer(format!("k{i}"), i));
        assert_eq!(
            six.validate(),
            Err(LinkedRolesError::TooManyRecords { count: 6 })
        );
    }
}
