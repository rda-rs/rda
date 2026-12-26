//! [`RateLimitMetadata`], the request-specific part of a `RATE_LIMITED`
//! event.

use core::time::Duration;

use super::{RateLimited, RequestGuildMembersRateLimit};
use crate::raw::RawValue;
use crate::unknown::UnknownValue;

/// The gateway opcode of Request Guild Members.
// discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
// "Gateway Opcodes" (8: Request Guild Members).
const REQUEST_GUILD_MEMBERS: u32 = 8;

/// What a rate-limited gateway request was about
/// ([`RateLimited::meta`](super::RateLimited::meta)).
///
/// Discord gives each rate-limited opcode its own metadata shape. Only
/// Request Guild Members (opcode 8) is documented so far; metadata of any
/// other shape is kept as [`Unknown`](Self::Unknown), so a new rate limit
/// never makes the event fail to parse.
///
/// The variant is chosen by the shape of the value, because the metadata
/// is read on its own, without the event's
/// [`opcode`](super::RateLimited::opcode). To act only on rate limits of
/// member requests, use [`RateLimited::request_guild_members`], which also
/// checks the opcode.
///
/// Serializing writes the metadata back as it was read; with the
/// `retain-unknown` feature, unknown keys of a known shape are kept too.
///
/// # Examples
///
/// ```
/// use rda_model::gateway::{RateLimitMetadata, RateLimited};
///
/// let event: RateLimited = serde_json::from_str(
///     r#"{"opcode": 8, "retry_after": 12.5,
///         "meta": {"guild_id": "613425648685547541", "nonce": "a1"}}"#,
/// )
/// .unwrap();
/// let RateLimitMetadata::RequestGuildMembers(meta) = &event.meta else {
///     panic!("expected member request metadata");
/// };
/// assert_eq!(meta.guild_id.get(), 613425648685547541);
/// assert!(event.request_guild_members().is_some());
/// ```
// discord: discord-api-docs developers/events/gateway-events.mdx, "Rate
// Limited" ("Rate Limit Metadata for Opcode Structure"); discord-api-types
// gateway/v10.ts (`GatewayOpcodeRateLimitMetadataMap`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RateLimitMetadata {
    /// A Request Guild Members (opcode 8) was refused: the guild it asked
    /// for and the nonce it was sent with.
    RequestGuildMembers(RequestGuildMembersRateLimit),
    /// Metadata of a shape this version of RDA does not know, kept as
    /// Discord sent it.
    Unknown(UnknownValue<RawValue>),
}

impl RateLimitMetadata {
    /// Reads metadata from any JSON value; never fails.
    fn from_raw(raw: RawValue) -> Self {
        if raw.get("guild_id").is_some()
            && let Ok(meta) = raw.clone().into_typed::<RequestGuildMembersRateLimit>()
        {
            return Self::RequestGuildMembers(meta);
        }
        Self::Unknown(UnknownValue::new(raw))
    }
}

impl RateLimited {
    /// How long to wait before sending the same request again:
    /// [`retry_after`](Self::retry_after) as a `Duration`.
    pub fn wait(&self) -> Duration {
        Duration::try_from_secs_f64(self.retry_after).unwrap_or_default()
    }

    /// The metadata of a refused Request Guild Members: `Some` only when the
    /// event is for opcode 8 and its metadata has that shape.
    ///
    /// Compare its `nonce` with the nonce of a member request to tell
    /// which request was refused.
    pub fn request_guild_members(&self) -> Option<&RequestGuildMembersRateLimit> {
        match &self.meta {
            RateLimitMetadata::RequestGuildMembers(meta)
                if self.opcode == REQUEST_GUILD_MEMBERS =>
            {
                Some(meta)
            }
            _ => None,
        }
    }
}

impl serde_core::Serialize for RateLimitMetadata {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::RequestGuildMembers(meta) => meta.serialize(serializer),
            Self::Unknown(raw) => raw.get().serialize(serializer),
        }
    }
}

/// Never fails on a well-formed JSON value: metadata of an unknown shape
/// becomes [`RateLimitMetadata::Unknown`].
impl<'de> serde_core::Deserialize<'de> for RateLimitMetadata {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        RawValue::deserialize(deserializer).map(Self::from_raw)
    }
}

// Parsed by its `Deserialize` impl inside generated types; an `Unknown`
// value is counted as an unknown shape.
crate::de::plain_or_unknown!(RateLimitMetadata => UnknownVariant);

#[cfg(test)]
mod tests {
    use super::*;

    fn event(json: &str) -> RateLimited {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn reads_member_request_metadata() {
        let limited =
            event(r#"{"opcode":8,"retry_after":3.25,"meta":{"guild_id":"1","nonce":"n1"}}"#);
        let meta = limited.request_guild_members().unwrap();
        assert_eq!(meta.guild_id.get(), 1);
        assert_eq!(
            meta.nonce.as_ref().map(ToString::to_string).as_deref(),
            Some("n1")
        );
        assert_eq!(
            serde_json::to_string(&limited).unwrap(),
            r#"{"meta":{"guild_id":"1","nonce":"n1"},"opcode":8,"retry_after":3.25}"#
        );

        let limited = event(r#"{"opcode":8,"retry_after":1.0,"meta":{"guild_id":"1"}}"#);
        assert_eq!(limited.request_guild_members().unwrap().nonce, None);
    }

    #[test]
    fn keeps_unknown_metadata_and_checks_the_opcode() {
        for meta in [
            r#"{"channel_id":"5"}"#,
            r#"{"guild_id":"not an id"}"#,
            "null",
            "[]",
        ] {
            let json = format!(r#"{{"meta":{meta},"opcode":99,"retry_after":1.0}}"#);
            let limited = event(&json);
            assert!(
                matches!(limited.meta, RateLimitMetadata::Unknown(_)),
                "{meta}"
            );
            assert_eq!(limited.request_guild_members(), None);
            assert_eq!(serde_json::to_string(&limited).unwrap(), json);
        }
        // Member request metadata under another opcode is not a refused
        // member request.
        let limited = event(r#"{"opcode":43,"retry_after":1.0,"meta":{"guild_id":"1"}}"#);
        assert!(matches!(
            limited.meta,
            RateLimitMetadata::RequestGuildMembers(_)
        ));
        assert_eq!(limited.request_guild_members(), None);
    }
}
