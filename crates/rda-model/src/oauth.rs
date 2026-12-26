//! OAuth2: OAuth2 scopes, authorization data and token responses.
//!
//! Most types here are generated from Discord's OpenAPI schema. The token
//! endpoints (`/oauth2/token`, `/oauth2/device/authorize`) are not in the
//! schema, so [`TokenResponse`] and [`DeviceAuthorizationResponse`] are
//! written by hand from Discord's documentation.

use std::fmt;

use crate::raw::RawValue;
use crate::secret::Secret;
use crate::str::Str;

pub use crate::generated::oauth::*;

/// The body of a successful response from Discord's token endpoint
/// (`POST /oauth2/token`): an access token and what comes with it.
///
/// Every grant answers with this shape: the authorization code grant, a
/// refresh and the client credentials grant (which has no refresh token).
/// The tokens are [`Secret`]s: `Debug` hides them and they are wiped from
/// memory on drop. `Debug` also shows only the ID and channel of
/// [`webhook`](Self::webhook): its token and URL let anyone post with it.
// discord: developers/topics/oauth2.mdx, "Access Token Response",
// "Client Credentials Access Token Response", "Extended Bot Authorization
// Access Token Example" and "Webhook Token Response Example"
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct TokenResponse {
    /// The access token, sent as `Authorization: Bearer <token>`.
    pub access_token: Secret<String>,
    /// The token type; always `Bearer` for Discord.
    pub token_type: Str,
    /// Seconds until the access token expires, counted from the response.
    pub expires_in: u64,
    /// The token that gets a new access token once this one expires.
    /// Absent for the client credentials grant.
    pub refresh_token: Option<Secret<String>>,
    /// The granted scopes, separated by spaces. Empty when only `bot` was
    /// requested: `bot` is not an access token scope.
    pub scope: Str,
    /// The webhook created by the `webhook.incoming` scope, kept as raw
    /// JSON: read it with [`RawValue::into_typed`] as a
    /// `rda_model::webhook::Webhook`.
    pub webhook: Option<RawValue>,
    /// The server the bot was added to, when the authorization included the
    /// `bot` scope, kept as raw JSON: read it with [`RawValue::into_typed`]
    /// as a [`Guild`](crate::guild::Guild).
    pub guild: Option<RawValue>,
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &self.access_token)
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("refresh_token", &self.refresh_token)
            .field("scope", &self.scope)
            .field("webhook", &self.webhook.as_ref().map(RedactedWebhook))
            .field("guild", &self.guild)
            .finish()
    }
}

/// Prints the `id` and `channel_id` of a raw webhook object, never its
/// `token` or `url`.
struct RedactedWebhook<'a>(&'a RawValue);

impl fmt::Debug for RedactedWebhook<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let field = |key| self.0.get(key).and_then(RawValue::as_str);
        f.debug_struct("Webhook")
            .field("id", &field("id"))
            .field("channel_id", &field("channel_id"))
            .finish_non_exhaustive()
    }
}

crate::de::from_json!(TokenResponse => "TokenResponse");
crate::de::deserialize_via_decode!(TokenResponse);

impl<'de> crate::de::Decode<'de> for TokenResponse {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut crate::decode::Context,
    ) -> Result<Self, D::Error> {
        deserializer.deserialize_map(TokenResponseVisitor(cx))
    }
}

struct TokenResponseVisitor<'c>(&'c mut crate::decode::Context);

impl<'de> serde_core::de::Visitor<'de> for TokenResponseVisitor<'_> {
    type Value = TokenResponse;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an OAuth2 token response object")
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        use serde_core::de::Error as _;

        let mut access_token = None;
        let mut token_type = None;
        let mut expires_in = None;
        let mut refresh_token = None;
        let mut scope = None;
        let mut webhook = None;
        let mut guild = None;
        while let Some(key) = map.next_key::<Str>()? {
            match &*key {
                "access_token" => access_token = Some(map.next_value()?),
                "token_type" => token_type = Some(map.next_value()?),
                "expires_in" => expires_in = Some(map.next_value()?),
                "refresh_token" => refresh_token = map.next_value()?,
                "scope" => scope = Some(map.next_value()?),
                "webhook" => webhook = map.next_value()?,
                "guild" => guild = map.next_value()?,
                _ => {
                    map.next_value::<serde_core::de::IgnoredAny>()?;
                }
            }
        }
        Ok(TokenResponse {
            access_token: access_token.ok_or_else(|| A::Error::missing_field("access_token"))?,
            token_type: token_type.ok_or_else(|| A::Error::missing_field("token_type"))?,
            expires_in: expires_in.ok_or_else(|| A::Error::missing_field("expires_in"))?,
            refresh_token,
            // Discord documents `scope` on every response; tolerate its
            // absence as "no scopes" rather than failing the exchange, and
            // count it as a missing field.
            scope: crate::de::or_default(scope, self.0, "TokenResponse", "scope"),
            webhook,
            guild,
        })
    }
}

/// The body of a successful response from Discord's device authorization
/// endpoint (`POST /oauth2/device/authorize`): the codes of a login that the
/// user completes on another device.
///
/// `Debug` hides both codes: together they are the login.
// discord: developers/discord-social-sdk/development-guides/
// account-linking-on-consoles.mdx, "Step 1: Request a Device Code from
// Discord" (Example Response)
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceAuthorizationResponse {
    /// The code the program exchanges for a token once the user accepted.
    pub device_code: Secret<String>,
    /// The code the user enters.
    pub user_code: Str,
    /// The page to enter it on.
    pub verification_uri: Str,
    /// The page with the code filled in.
    pub verification_uri_complete: Option<Str>,
    /// Seconds until both codes expire, counted from the response.
    pub expires_in: u64,
    /// Seconds to wait between two token requests; 5 when the response has
    /// none (RFC 8628, section 3.2).
    pub interval: u64,
}

impl fmt::Debug for DeviceAuthorizationResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorizationResponse")
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

crate::de::from_json!(DeviceAuthorizationResponse => "DeviceAuthorizationResponse");
crate::de::deserialize_via_decode!(DeviceAuthorizationResponse);

impl<'de> crate::de::Decode<'de> for DeviceAuthorizationResponse {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        _: &mut crate::decode::Context,
    ) -> Result<Self, D::Error> {
        deserializer.deserialize_map(DeviceAuthorizationVisitor)
    }
}

struct DeviceAuthorizationVisitor;

impl<'de> serde_core::de::Visitor<'de> for DeviceAuthorizationVisitor {
    type Value = DeviceAuthorizationResponse;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an OAuth2 device authorization response object")
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<Self::Value, A::Error> {
        use serde_core::de::Error as _;

        let mut device_code = None;
        let mut user_code = None;
        let mut verification_uri = None;
        let mut verification_uri_complete = None;
        let mut expires_in = None;
        let mut interval = None;
        while let Some(key) = map.next_key::<Str>()? {
            match &*key {
                "device_code" => device_code = Some(map.next_value()?),
                "user_code" => user_code = Some(map.next_value()?),
                "verification_uri" => verification_uri = Some(map.next_value()?),
                "verification_uri_complete" => verification_uri_complete = map.next_value()?,
                "expires_in" => expires_in = Some(map.next_value()?),
                "interval" => interval = map.next_value()?,
                _ => {
                    map.next_value::<serde_core::de::IgnoredAny>()?;
                }
            }
        }
        let missing = A::Error::missing_field;
        Ok(DeviceAuthorizationResponse {
            device_code: device_code.ok_or_else(|| missing("device_code"))?,
            user_code: user_code.ok_or_else(|| missing("user_code"))?,
            verification_uri: verification_uri.ok_or_else(|| missing("verification_uri"))?,
            verification_uri_complete,
            expires_in: expires_in.ok_or_else(|| missing("expires_in"))?,
            interval: interval.unwrap_or(5),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::FromJson as _;

    #[test]
    fn token_responses_parse_and_hide_their_tokens() {
        let mut body = br#"{"access_token": "6qrZcUqja7812RVdnEKjpzOL4CvHBFG",
            "token_type": "Bearer", "expires_in": 604800,
            "refresh_token": "D43f5y0ahjqew82jZ4NViEr2YafMKhue", "scope": "identify",
            "new_field": [1, 2]}"#
            .to_vec();
        let token = TokenResponse::from_json(&mut body).unwrap();
        assert_eq!(
            token.access_token.expose_secret(),
            "6qrZcUqja7812RVdnEKjpzOL4CvHBFG"
        );
        assert_eq!((&*token.token_type, token.expires_in), ("Bearer", 604800));
        assert_eq!(&*token.scope, "identify");
        assert!(token.refresh_token.is_some() && token.webhook.is_none());
        let debug = format!("{token:?}");
        assert!(
            !debug.contains("6qrZ") && !debug.contains("D43f"),
            "{debug}"
        );
    }

    #[test]
    fn client_credentials_have_no_refresh_token_and_bot_grants_a_guild() {
        let mut body = br#"{"access_token": "a", "token_type": "Bearer",
            "expires_in": 604800, "scope": "", "guild": {"id": "290926798626357250"}}"#
            .to_vec();
        let token = TokenResponse::from_json(&mut body).unwrap();
        assert!(token.refresh_token.is_none());
        assert_eq!(
            token
                .guild
                .as_ref()
                .and_then(|g| g.get("id"))
                .and_then(RawValue::as_str),
            Some("290926798626357250")
        );
    }

    #[test]
    fn debug_hides_the_incoming_webhook_credentials() {
        // discord: developers/topics/oauth2.mdx, "Webhook Token Response Example"
        let mut body =
            br#"{"token_type": "Bearer", "access_token": "GNaVzEtATqdh173tNHEXY9ZYAuhiYxvy",
            "scope": "webhook.incoming", "expires_in": 604800,
            "refresh_token": "PvPL7ELyMDc1836457XCDh1Y8jPbRm",
            "webhook": {"application_id": "310954232226357250", "name": "testwebhook",
                "url": "https://discord.com/api/webhooks/347114750880120863/kKDdjXa1g9tKNs0",
                "channel_id": "345626669224982402", "token": "kKDdjXa1g9tKNs0", "type": 1,
                "avatar": null, "guild_id": "290926792226357250", "id": "347114750880120863"}}"#
                .to_vec();
        let token = TokenResponse::from_json(&mut body).unwrap();
        let debug = format!("{token:?}");
        assert!(!debug.contains("kKDdjXa1g9tKNs0"), "{debug}");
        assert!(!debug.contains("discord.com/api/webhooks"), "{debug}");
        assert!(
            !debug.contains("GNaVz") && !debug.contains("PvPL7"),
            "{debug}"
        );
        assert!(debug.contains("347114750880120863"), "{debug}");
        assert!(debug.contains("345626669224982402"), "{debug}");
    }

    #[test]
    fn a_missing_access_token_is_an_error() {
        let mut body = br#"{"token_type": "Bearer", "expires_in": 1}"#.to_vec();
        let error = TokenResponse::from_json(&mut body).unwrap_err();
        assert_eq!(error.target(), "TokenResponse");
        assert!(error.message().contains("access_token"), "{error}");
    }
}
