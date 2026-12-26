//! The user behind a request to an Activity's web server.
//!
//! An Activity is a website that runs inside Discord. With *proxy
//! authentication* (beta; turned on in the Activities settings of the
//! Developer Portal), Discord signs the requests the website sends to your
//! server and names the user who made them, so no OAuth2 login is needed.
//! [`ActivityProxy`] checks the signature.
//!
//! Discord passes on requests without a signature as well, and anyone can
//! open the website outside of Discord. Answer a request that fails the check
//! with status 401.
//!
//! ```no_run
//! use rda::activity::{ActivityProxy, PAYLOAD_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};
//! use rda::prelude::*;
//!
//! # fn run(headers: std::collections::HashMap<String, String>, application: rda::model::id::ApplicationId, now: Timestamp) -> Result {
//! let proxy = ActivityProxy::new(std::env::var("DISCORD_PUBLIC_KEY")?.parse()?, application);
//!
//! // For each request:
//! let header = |name: &str| headers.get(name).map(String::as_str).unwrap_or_default();
//! let user = proxy.verify(
//!     header(SIGNATURE_HEADER),
//!     header(TIMESTAMP_HEADER),
//!     header(PAYLOAD_HEADER),
//!     now,
//! )?;
//! println!("{} is playing in {:?}", user.user_id, user.guild_id);
//! # Ok(()) }
//! ```
// discord: developers/activities/development-guides/multiplayer-experience.mdx,
// "Validating Proxy Request Headers"

use std::fmt;

use rda_model::id::{ApplicationId, ChannelId, GuildId, UserId};
use rda_model::json::FromJson as _;
use rda_model::raw::RawValue;
use rda_model::timestamp::Timestamp;
use rda_rt::crypto::PublicKey;

/// The header with the signature, in base64.
pub const SIGNATURE_HEADER: &str = "x-signature-ed25519";

/// The header with the time the payload was made, a Unix timestamp.
pub const TIMESTAMP_HEADER: &str = "x-signature-timestamp";

/// The header with the payload, JSON in base64.
pub const PAYLOAD_HEADER: &str = "x-discord-proxy-payload";

/// Checks that requests to an Activity's web server come through Discord; see
/// the [module docs](self).
#[derive(Clone, Debug)]
pub struct ActivityProxy {
    key: PublicKey,
    application: ApplicationId,
}

impl ActivityProxy {
    /// A check for the application `application`, whose public key (on the
    /// application's page of the Developer Portal) is `key`.
    pub fn new(key: PublicKey, application: ApplicationId) -> Self {
        Self { key, application }
    }

    /// Checks the three headers of a request at the time `now` and returns
    /// who made it.
    ///
    /// The headers do not depend on the rest of the request: they stay the
    /// same until [`expires_at`](ActivityUser::expires_at), so they say who
    /// asks, not that the request was sent only once.
    ///
    /// # Errors
    ///
    /// [`ActivityProxyError`] when the request must not be trusted. Answer
    /// it with status 401.
    pub fn verify(
        &self,
        signature: &str,
        timestamp: &str,
        payload: &str,
        now: Timestamp,
    ) -> Result<ActivityUser, ActivityProxyError> {
        if signature.is_empty() || payload.is_empty() {
            return Err(ActivityProxyError::Missing);
        }
        let signature: [u8; 64] = decode(signature)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(ActivityProxyError::Signature)?;
        let mut payload = decode(payload).ok_or(ActivityProxyError::Signature)?;
        // Before anything in it is read.
        if !self.key.verify(&payload, &signature) {
            return Err(ActivityProxyError::Signature);
        }
        let payload = RawValue::from_json(&mut payload).map_err(|_| ActivityProxyError::Payload)?;
        let user = ActivityUser::read(&payload).ok_or(ActivityProxyError::Payload)?;
        if timestamp != user.created_at.as_unix_secs().to_string() {
            return Err(ActivityProxyError::Timestamp);
        }
        if user.expires_at <= now {
            return Err(ActivityProxyError::Expired);
        }
        if user.application_id != self.application {
            return Err(ActivityProxyError::Application);
        }
        Ok(user)
    }
}

/// Who made a request to an Activity's web server, from
/// [`ActivityProxy::verify`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActivityUser {
    /// The application the Activity belongs to; always the checked one.
    pub application_id: ApplicationId,
    /// The user who made the request.
    pub user_id: UserId,
    /// The channel the Activity was started in, if it was in one.
    pub channel_id: Option<ChannelId>,
    /// The server it was started in; `None` outside of one.
    pub guild_id: Option<GuildId>,
    /// Whether this is a developer's test of the Activity. Do not give any
    /// rights for it.
    pub is_developer: bool,
    /// When Discord made the payload.
    pub created_at: Timestamp,
    /// When it stops being valid, 12 hours after
    /// [`created_at`](Self::created_at). The website gets a new one with
    /// `requestProxyTicketRefresh` of the Embedded App SDK, so tell it this
    /// time.
    pub expires_at: Timestamp,
}

impl ActivityUser {
    fn read(payload: &RawValue) -> Option<Self> {
        let number = |key: &str| -> Option<u64> { payload.get(key)?.as_str()?.parse().ok() };
        let time = |key: &str| Timestamp::from_unix_secs(payload.get(key)?.as_i64()?);
        Some(Self {
            application_id: ApplicationId::new(number("application_id")?)?,
            user_id: UserId::new(number("user_id")?)?,
            channel_id: number("channel_id").and_then(ChannelId::new),
            guild_id: number("guild_id").and_then(GuildId::new),
            is_developer: matches!(payload.get("is_developer")?, RawValue::Bool(true)),
            created_at: time("created_at")?,
            expires_at: time("expires_at")?,
        })
    }
}

/// Why a request to an Activity's web server must not be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActivityProxyError {
    /// The headers are missing: the request did not come through Discord, or
    /// proxy authentication is off in the Developer Portal.
    Missing,
    /// The signature is wrong or not readable.
    Signature,
    /// The signature is right, but the payload is not what Discord documents.
    Payload,
    /// The timestamp header does not belong to the payload.
    Timestamp,
    /// The payload has expired; the website has to refresh it.
    Expired,
    /// The payload is for another application.
    Application,
}

impl fmt::Display for ActivityProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => {
                "the request has no proxy authentication; is it on in the Activities settings of \
                 the Developer Portal?"
            }
            Self::Signature => {
                "the signature of the request is wrong; is this the application's public key?"
            }
            Self::Payload => "the signed payload of the request cannot be read",
            Self::Timestamp => "the timestamp of the request does not match its payload",
            Self::Expired => "the signed payload of the request has expired",
            Self::Application => "the request belongs to an Activity of another application",
        })
    }
}

impl std::error::Error for ActivityProxyError {}

/// Standard base64, with or without padding.
fn decode(text: &str) -> Option<Vec<u8>> {
    let text: String = text
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|letter| match letter {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    crate::base64url::decode(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
    /// In a server.
    const PAYLOAD: &str = "eyJhcHBsaWNhdGlvbl9pZCI6IjEyMzQ1Njc4OTAiLCJ1c2VyX2lkIjoiOTg3NjU0MzIxMCIsImNo\
     YW5uZWxfaWQiOiI1NTUiLCJndWlsZF9pZCI6Ijc3NyIsImlzX2RldmVsb3BlciI6ZmFsc2UsImNy\
     ZWF0ZWRfYXQiOjE3NTY3NDI0MDAsImV4cGlyZXNfYXQiOjE3NTY3ODU2MDB9";
    const SIGNATURE: &str = "vjuGzj7FaTvUnmOvtD0vEU2ZaakR1+JtRZvjEiH7L3Tdj+zd9yN0KXQyfesAzHMzmqjgUE8oF+/O\
     rng/G1LAAg==";
    /// Outside of one, in a developer's test.
    const ALONE: &str = "eyJhcHBsaWNhdGlvbl9pZCI6IjEyMzQ1Njc4OTAiLCJ1c2VyX2lkIjoiOTg3NjU0MzIxMCIsImlz\
     X2RldmVsb3BlciI6dHJ1ZSwiY3JlYXRlZF9hdCI6MTc1Njc0MjQwMCwiZXhwaXJlc19hdCI6MTc1\
     Njc4NTYwMH0=";
    const ALONE_SIGNATURE: &str = "TXoBv3tDZcOOQ16aMB6mWGtlG390qaJKGvGsMiUkcE5HhzdHsX5GapOjHt5u33PqXj6O6pdMxcsn\
     S3Yh3y2FCA==";
    /// Signed, but only with a user.
    const SHORT: &str = "eyJ1c2VyX2lkIjoiOTg3NjU0MzIxMCJ9";
    const SHORT_SIGNATURE: &str = "EXuAMGKfFWvzylllsfVLflR3MVYR9w+0rCoNdLO9n3L2CNcfdpgdnnop55JRtV3cxAMeHRF7Ltwi\
     ldAhGtbvBw==";
    const CREATED: &str = "1756742400";

    fn proxy(application: u64) -> ActivityProxy {
        ActivityProxy::new(
            KEY.parse().unwrap(),
            ApplicationId::new(application).unwrap(),
        )
    }

    fn verify(
        signature: &str,
        timestamp: &str,
        payload: &str,
    ) -> Result<ActivityUser, ActivityProxyError> {
        let now = Timestamp::from_unix_secs(1_756_742_500).unwrap();
        proxy(1_234_567_890).verify(signature, timestamp, payload, now)
    }

    #[test]
    fn a_signed_request_names_its_user() {
        let user = verify(SIGNATURE, CREATED, PAYLOAD).unwrap();
        assert_eq!(user.user_id.get(), 9_876_543_210);
        assert_eq!(user.channel_id, ChannelId::new(555));
        assert_eq!(user.guild_id, GuildId::new(777));
        assert!(!user.is_developer);
        assert_eq!(user.expires_at.as_unix_secs(), 1_756_785_600);

        let alone = verify(ALONE_SIGNATURE, CREATED, ALONE).unwrap();
        assert_eq!((alone.channel_id, alone.guild_id), (None, None));
        assert!(alone.is_developer);
    }

    #[test]
    fn other_requests_are_refused() {
        use ActivityProxyError as E;

        for (signature, timestamp, payload, expected) in [
            ("", "", "", E::Missing),
            (SIGNATURE, CREATED, "", E::Missing),
            (SIGNATURE, CREATED, ALONE, E::Signature),
            ("AAAA", CREATED, PAYLOAD, E::Signature),
            ("***", CREATED, PAYLOAD, E::Signature),
            (SIGNATURE, CREATED, "***", E::Signature),
            (SIGNATURE, "1756742401", PAYLOAD, E::Timestamp),
            (SHORT_SIGNATURE, CREATED, SHORT, E::Payload),
        ] {
            assert_eq!(verify(signature, timestamp, payload), Err(expected));
        }
        let later = Timestamp::from_unix_secs(1_756_785_600).unwrap();
        let result = proxy(1_234_567_890).verify(SIGNATURE, CREATED, PAYLOAD, later);
        assert_eq!(result, Err(E::Expired));
        let now = Timestamp::from_unix_secs(1_756_742_500).unwrap();
        let result = proxy(1).verify(SIGNATURE, CREATED, PAYLOAD, now);
        assert_eq!(result, Err(E::Application));
    }
}
